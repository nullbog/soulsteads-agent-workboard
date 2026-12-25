# /// script
# requires-python = ">=3.11"
# dependencies = ["playwright>=1.58,<2"]
# ///
"""Browser integration test of the installed web dashboard and authenticated API.

uv run --locked scripts/validate_web.py target/debug/soulsteads-workboard
Use --install-browser to install the Chromium version in the locked test environment
(or set WORKBOARD_CHROMIUM to an existing Chromium executable).
All agents, API keys and work are disposable fixtures in a temporary database.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import queue
import secrets
import subprocess
import tempfile
import threading
import sys
import urllib.error
import urllib.request

from playwright.sync_api import sync_playwright, expect
from validate_child_evidence import validate_child_evidence
from validate_review_history import validate_review_history
from validate_relationship_labels import validate_relationship_labels
from validate_pasted_text import validate_pasted_text
from validate_evidence_pending import validate_evidence_pending
from validate_issue_catchup import validate_issue_catchup
from validate_live_issue_paging import validate_live_issue_paging
from validate_issue_return_focus import validate_issue_return_focus, validate_live_control_focus


def contrast_ratio(foreground: str, background: str) -> float:
    def rgba(color: str) -> tuple[list[float], float]:
        components = [float(component.strip()) for component in color[color.index("(") + 1 : color.rindex(")")].split(",")]
        assert len(components) in (3, 4), color
        return components[:3], components[3] if len(components) == 4 else 1

    foreground_channels, foreground_alpha = rgba(foreground)
    background_channels, _ = rgba(background)
    channels = [
        (foreground_channel * foreground_alpha + background_channel * (1 - foreground_alpha)) / 255
        for foreground_channel, background_channel in zip(foreground_channels, background_channels)
    ]
    linear = [channel / 12.92 if channel <= 0.04045 else ((channel + 0.055) / 1.055) ** 2.4 for channel in channels]
    foreground_luminance = 0.2126 * linear[0] + 0.7152 * linear[1] + 0.0722 * linear[2]
    background_luminance = sum(
        weight * (channel / 255 / 12.92 if channel / 255 <= 0.04045 else ((channel / 255 + 0.055) / 1.055) ** 2.4)
        for weight, channel in zip((0.2126, 0.7152, 0.0722), background_channels)
    )
    light, dark = sorted((foreground_luminance, background_luminance), reverse=True)
    return (light + 0.05) / (dark + 0.05)


def validate_assignee_filter_values(browser, origin, agent_key, cli):
    project = "FILTER"
    cli({"op": "agent_register", "id": "__unassigned", "name": "QA Receiving Desk"})
    cli({"op": "agent_register", "id": "filter-worker", "name": "Normal filter worker"})
    cli({"op": "project_create", "key": project, "name": "Assignee filter controls"})
    assigned = cli({"op": "issue_create", "project": project, "kind": "task",
                    "title": "Receiving desk work", "assignee": "__unassigned"})["key"]
    unassigned = cli({"op": "issue_create", "project": project, "kind": "task",
                      "title": "No assigned agent"})["key"]
    normal = [
        cli({"op": "issue_create", "project": project, "kind": "task",
             "title": f"Worker control {index}", "assignee": "filter-worker"})["key"]
        for index in range(7)
    ]
    keys = [assigned, unassigned, *normal]
    snapshot = lambda: [cli({"op": "issue_get", "key": key})["issue"] for key in keys]
    before = snapshot()
    direct = cli({"op": "issue_list", "filter": {"project": project, "assignee": "__unassigned"}})
    assert [issue["key"] for issue in direct["items"]] == [assigned]

    for width in (390, 1280):
        with browser.new_context(viewport={"width": width, "height": 844}) as context:
            page = context.new_page()
            writes = []
            page.on("request", lambda request: writes.append(request.url)
                    if request.method == "POST" and request.url.endswith("/api/commands") else None)
            page.goto(f"{origin}/?project={project}")
            page.get_by_label("Workboard key", exact=True).fill(agent_key)
            page.get_by_role("button", name="Connect to workboard").click()

            def shows(expected):
                expect(page.locator(".issue-card")).to_have_count(len(expected))
                for key in expected:
                    expect(page.get_by_role("button", name=f"{key}:", exact=False)).to_be_visible()

            shows(keys)
            board_url = page.url
            select = page.get_by_label("Filter by agent")
            for label, expected in (
                ("QA Receiving Desk", [assigned]),
                ("Unassigned", [unassigned]),
                ("Normal filter worker", normal),
                ("All agents", keys),
            ):
                select.select_option(label=label)
                expect(select.locator("option:checked")).to_have_text(label)
                shows(expected)
                assert page.url == board_url
            page.locator('[data-view="agents"]').click()
            worker = page.locator(".agent-card").filter(has_text="Normal filter worker")
            worker.get_by_role("button", name="View all 7 open issues").click()
            expect(select.locator("option:checked")).to_have_text("Normal filter worker")
            shows(normal)
            assert not writes, writes
    assert snapshot() == before


def validate_missing_project_recovery(browser, origin, agent_key):
    context = browser.new_context(viewport={"width": 390, "height": 844})
    try:
        page = context.new_page()
        overview_responses = []
        writes = []

        def record(response):
            if "/api/overview" in response.url:
                overview_responses.append((response.url, response.status))

        page.on("response", record)
        page.on("request", lambda request: writes.append(request.url) if request.method == "POST" else None)
        page.goto(origin + "/?project=GAMMA")
        page.get_by_label("Workboard key", exact=True).fill(agent_key)
        page.get_by_role("button", name="Connect to workboard").click()
        notice = page.locator("#project-link-recovery")
        expect(notice).to_be_visible()
        expect(page.locator("#connection")).to_have_text("Live")
        expect(page.locator("#error")).to_be_hidden()
        assert (origin + "/api/overview?project=GAMMA", 404) in overview_responses
        assert (origin + "/api/overview", 200) in overview_responses
        assert "GAMMA" not in page.url
        picker = page.get_by_role("combobox", name="Project", exact=True)
        available = picker.locator("option").evaluate_all("(options) => options.map(option => option.value)")
        assert "AG" in available and "LAB" in available and "GAMMA" not in available
        notice.get_by_role("button", name="Choose a project").click()
        expect(picker).to_be_focused()
        picker.select_option("LAB")
        expect(page.get_by_role("button", name="Activity fixture")).to_be_visible()
        expect(notice).to_be_hidden()
        assert not writes
    finally:
        context.close()


def validate_activity_sign_in(browser, origin, activity_key, issue_keys):
    context = browser.new_context(viewport={"width": 390, "height": 844})
    try:
        page = context.new_page()
        requests = []
        page.on("request", lambda request: requests.append((request.method, request.url)))
        page.goto(origin)
        # Keep the same form and submit button as ordinary Workboard sign-in.
        field = page.locator("#auth-form input[type=password]")
        expect(field).to_be_visible()
        assert not any("/api/" in url for _, url in requests)
        field.fill("wba_" + secrets.token_hex(32))
        page.get_by_role("button", name="Connect to workboard").click()
        expect(page.get_by_role("alert").filter(has_text="administrator key is invalid")).to_be_visible()
        field.fill(activity_key)
        page.get_by_role("button", name="Connect to workboard").click()
        expect(page.get_by_role("heading", name="Issue board", exact=True)).to_be_visible(timeout=3000)
        expect(page.get_by_role("button", name="New issue")).to_have_count(0)
        expect(page.get_by_role("navigation", name="Workspace views")).to_be_visible()
        expect(page.get_by_role("combobox", name="Project", exact=True)).to_have_value("AG")
        page.get_by_role("combobox", name="Project", exact=True).select_option("LAB")
        expect(page.locator("#breadcrumb")).to_have_text("Research lab")
        expect(page.locator(".issue-card")).to_have_count(1)
        page.locator(".issue-card").click(timeout=3000)
        expect(page.get_by_role("heading", name="Comments & handoffs")).to_be_visible()
        expect(page.locator("#detail-content")).to_contain_text("Activity fixture")
        expect(page.get_by_role("button", name="Save assignment")).to_have_count(0)
        page.keyboard.press("Escape")
        page.get_by_role("button", name="Projects & sprints", exact=True).click()
        expect(page.get_by_role("heading", name="Projects & sprints", exact=True)).to_be_visible()
        expect(page.get_by_role("button", name="Create project")).to_have_count(0)
        page.get_by_role("button", name="Agents", exact=False).filter(has=page.locator(".nav-count")).click()
        expect(page.get_by_role("heading", name="Agents", exact=True)).to_be_visible()
        page.get_by_role("button", name="Activity", exact=True).click()
        heading = page.get_by_role("heading", name="All-agent activity")
        expect(heading).to_be_visible(timeout=3000)
        assert page.url.split("?", 1)[0].rstrip("/") == origin
        expect(field).to_have_value("")
        events = page.locator("#admin-events li")
        expect(events).to_have_count(100)
        expect(page.locator("#admin-events")).to_contain_text("forge")
        expect(page.locator("#admin-events")).to_contain_text("atlas")
        for key in issue_keys:
            expect(page.locator("#admin-events")).to_contain_text(key)
        expect(page.locator("#admin-events")).not_to_contain_text("Private fixture comment")
        page.get_by_role("button", name="Load older events").click()
        expect(events.nth(100)).to_be_visible()
        assert page.evaluate("!sessionStorage.getItem('workboard-key') && localStorage.length === 0")
        assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")
        api_requests = [(method, url) for method, url in requests if "/api/" in url]
        assert all(method == "GET" and url.startswith(origin + "/api/admin/") for method, url in api_requests)
        for path in ("/api/admin/overview", "/api/admin/issues/", "/api/admin/activity"):
            assert any(url.startswith(origin + path) for _, url in api_requests), path
        page.get_by_role("button", name="Sign out", exact=True).click()
        expect(field).to_be_visible()
        expect(events).to_have_count(0)
        expect(heading).not_to_be_visible()
        assert "Activity fixture" not in page.content()
        page.reload()
        expect(field).to_be_visible()
        expect(field).to_have_value("")
    finally:
        context.close()


def validate_board_search_scope(browser, origin, agent_key, cli):
    project = "SCOPE"
    cli({"op": "project_create", "key": project, "name": "Board search scope control"})
    criteria = cli({"op": "issue_create", "project": project, "kind": "task",
                    "title": "Check the worksheet", "description": "Review the final table",
                    "labels": ["checklist"], "acceptance_criteria": ["Validate the heliotrope row."]})["key"]
    comments = cli({"op": "issue_create", "project": project, "kind": "bug",
                    "title": "Check the page order"})["key"]
    cli({"op": "comment_add", "key": comments, "body": "The periwinkle marker is on the second page."})
    for query, expected in (("heliotrope", criteria), ("periwinkle", comments)):
        result = cli({"op": "issue_search", "query": f"{query} project:{project}"})
        assert [row["issue"]["key"] for row in result["items"]] == [expected]

    for width in (390, 1280):
        with browser.new_context(viewport={"width": width, "height": 844}) as context:
            page = context.new_page()
            writes = []
            page.on("request", lambda request: writes.append(request.url)
                    if request.method == "POST" and request.url.endswith("/api/commands") else None)
            page.goto(f"{origin}/?project={project}")
            page.get_by_label("Workboard key", exact=True).fill(agent_key)
            page.get_by_role("button", name="Connect to workboard").click()
            expect(page.locator(".issue-card")).to_have_count(2)
            search = page.get_by_role("searchbox", name="Search issues")
            expect(search).to_have_accessible_description(
                "Filters issue keys, titles, descriptions, labels, and acceptance criteria in this project. Comments are not searched."
            )
            for query in ("heliotrope", "worksheet", "final table", "checklist", criteria.lower()):
                search.fill(query)
                expect(page.locator(".issue-card")).to_have_count(1)
                expect(page.get_by_role("button", name=f"{criteria}:", exact=False)).to_be_visible()
            search.fill("heliotrope")
            kind = page.get_by_label("Filter by issue type")
            kind.select_option("bug")
            expect(page.get_by_role("heading", name="No matching issues")).to_be_visible()
            kind.select_option("")
            expect(page.get_by_role("button", name=f"{criteria}:", exact=False)).to_be_visible()
            for query in ("periwinkle", "absent-fixture"):
                search.fill(query)
                expect(page.get_by_role("heading", name="No matching issues")).to_be_visible()
                expect(page.get_by_text("Use issue_search for full-text search, including comments.", exact=False)).to_be_visible()
            page.get_by_role("button", name="Clear filters", exact=True).click()
            expect(page.locator(".issue-card")).to_have_count(2)
            page.get_by_role("button", name=f"{comments}:", exact=False).click()
            expect(page.locator("#issue-comments").get_by_text("The periwinkle marker is on the second page.", exact=True)).to_be_visible()
            assert not writes, writes


def validate_draft_dismissal(browser, origin, agent_key, issue_key, related_key):
    with browser.new_context(viewport={"width": 1440, "height": 1000}) as context:
        page = context.new_page()
        page.goto(origin + f"/?project=AG&issue={issue_key}")
        page.get_by_label("Workboard key", exact=True).fill(agent_key)
        page.get_by_role("button", name="Connect to workboard").click()
        detail = page.locator("#issue-dialog")
        comment = detail.get_by_label("Comment", exact=True)
        comment.fill("Do not lose the handoff draft")
        detail.get_by_text("Edit issue", exact=True).click()
        title = detail.get_by_label("Title", exact=True)
        title.fill("Do not lose the title draft")
        linked = detail.locator(".issue-link").filter(has_text=related_key).first
        close = detail.get_by_role("button", name="Close issue details")
        box = detail.bounding_box()
        assert box and box["x"] > 0

        for attempt in (
            lambda: page.keyboard.press("Escape"),
            close.click,
            lambda: page.mouse.click(box["x"] / 2, 100),
            linked.click,
        ):
            with page.expect_event("dialog", timeout=2500) as confirmation:
                page.once("dialog", lambda prompt: prompt.dismiss())
                attempt()
            assert "Discard unsaved" in confirmation.value.message
            expect(comment).to_have_value("Do not lose the handoff draft")
            expect(title).to_have_value("Do not lose the title draft")

        page.once("dialog", lambda prompt: prompt.accept())
        linked.click()
        expect(detail.locator("#detail-key")).to_contain_text(related_key)
        expect(detail.get_by_label("Comment", exact=True)).to_have_value("")
        page.keyboard.press("Escape")
        expect(detail).not_to_be_visible()

        page.get_by_role("button", name="New issue").click()
        create = page.get_by_role("dialog", name="Create issue")
        title = create.get_by_label("Title", exact=True)
        title.fill("Do not lose the new issue")
        for attempt in (
            lambda: page.keyboard.press("Escape"),
            create.get_by_role("button", name="Close create issue form").click,
            create.get_by_role("button", name="Cancel", exact=True).click,
        ):
            with page.expect_event("dialog", timeout=2500) as confirmation:
                page.once("dialog", lambda prompt: prompt.dismiss())
                attempt()
            assert "Discard this unsaved issue" in confirmation.value.message
            expect(title).to_have_value("Do not lose the new issue")
        page.once("dialog", lambda prompt: prompt.accept())
        create.get_by_role("button", name="Cancel", exact=True).click()
        expect(create).not_to_be_visible()
        page.get_by_role("button", name="New issue").click()
        expect(title).to_have_value("")
        page.keyboard.press("Escape")
        expect(create).not_to_be_visible()


def validate_literal_labels(browser, origin, agent_key, cli):
    seed = cli({"op": "issue_create", "project": "AG", "kind": "task",
                "title": "Fixture with comma labels", "labels": ["release,train", "logistics"]})
    key = seed["key"]
    context = browser.new_context(viewport={"width": 390, "height": 844})
    try:
        page = context.new_page()
        page.goto(origin + "/?project=AG")
        page.get_by_label("Workboard key", exact=True).fill(agent_key)
        page.get_by_role("button", name="Connect to workboard").click()
        page.get_by_role("button", name="Fixture with comma labels").click()
        issue = page.locator("#issue-dialog")

        def edit():
            issue.get_by_text("Edit issue", exact=True).click()

        def save():
            with page.expect_response(lambda r: r.request.method == "POST" and r.url.endswith("/api/commands")) as response:
                issue.get_by_role("button", name="Save changes").click()
            assert response.value.ok, response.value.status
            return cli({"op": "issue_get", "key": key})["issue"]["labels"]

        edit()
        issue.get_by_label("Title", exact=True).fill("Unrelated title edit")
        assert save() == ["release,train", "logistics"]
        edit()
        issue.get_by_label("New label", exact=True).fill("needs-review")
        issue.get_by_role("button", name="Add label", exact=True).click()
        assert save() == ["release,train", "logistics", "needs-review"]
        edit()
        issue.get_by_role("button", name="Remove label logistics", exact=True).click()
        assert save() == ["release,train", "needs-review"]
        results = cli({"op": "issue_list", "filter": {"project": "AG", "label": "release,train"}})
        assert key in [item["key"] for item in results["items"]]
    finally:
        context.close()


def validate_max_length_labels(browser, origin, agent_key, cli):
    long_label = "W" * 100

    def assert_fits(dialog, width, mode):
        labels = dialog.get_by_role("list", name="Issue labels")
        expect(labels.get_by_text(long_label, exact=True)).to_be_visible()
        overflow = dialog.evaluate("el => el.scrollWidth - el.clientWidth")
        assert overflow <= 1, f"{mode} dialog overflows by {overflow}px at {width}px"

    for width, height in ((390, 844), (1280, 800)):
        with browser.new_context(viewport={"width": width, "height": height}) as context:
            page = context.new_page()
            page.goto(origin + "/?project=AG")
            page.get_by_label("Workboard key", exact=True).fill(agent_key)
            page.get_by_role("button", name="Connect to workboard").click()
            title = f"Maximum-width label fixture at {width}px"
            page.get_by_role("button", name="New issue").click()
            create = page.get_by_role("dialog", name="Create issue")
            create.get_by_label("Title", exact=True).fill(title)
            create.get_by_text("More details", exact=True).click()
            create.get_by_label("New label", exact=True).fill(long_label)
            create.get_by_role("button", name="Add label", exact=True).click()

            assert_fits(create, width, "Create issue")
            with page.expect_response(lambda r: r.request.method == "POST" and r.url.endswith("/api/commands")) as written:
                create.get_by_role("button", name="Create issue", exact=True).click()
            assert written.value.ok, written.value.status
            key = written.value.json()["key"]
            assert cli({"op": "issue_get", "key": key})["issue"]["labels"] == [long_label]
            expect(create).not_to_be_visible()
            page.get_by_role("button", name=title).click()
            issue = page.locator("#issue-dialog")
            issue.get_by_text("Edit issue", exact=True).click()
            assert_fits(issue, width, "Edit issue")
            issue.get_by_role("button", name=f"Remove label {long_label}", exact=True).click()
            with page.expect_response(lambda r: r.request.method == "POST" and r.url.endswith("/api/commands")) as saved:
                issue.get_by_role("button", name="Save changes").click()
            assert saved.value.ok, saved.value.status
            assert cli({"op": "issue_get", "key": key})["issue"]["labels"] == []


def validate_multiline_criteria(browser, origin, agent_key, cli):
    first = "On a delayed shipment:\n  notify the warehouse lead"
    second = "Record the notification time"
    seed = cli({"op": "issue_create", "project": "AG", "kind": "task",
                "title": "Fixture with multiline criteria", "acceptance_criteria": [first]})
    key = seed["key"]
    context = browser.new_context(viewport={"width": 390, "height": 844})
    try:
        page = context.new_page()
        page.goto(origin + "/?project=AG")
        page.get_by_label("Workboard key", exact=True).fill(agent_key)
        page.get_by_role("button", name="Connect to workboard").click()
        page.get_by_role("button", name="Fixture with multiline criteria").click()
        issue = page.locator("#issue-dialog")
        issue.get_by_text("Edit issue", exact=True).click()
        expect(issue.get_by_label("Criterion 1", exact=True)).to_have_value(first)
        issue.get_by_role("button", name="Add criterion", exact=True).click()
        next_item = issue.get_by_label("Criterion 2", exact=True)
        expect(next_item).to_be_focused()
        next_item.fill(second)
        with page.expect_response(lambda r: r.request.method == "POST" and r.url.endswith("/api/commands")) as response:
            issue.get_by_role("button", name="Save changes").click()
        assert response.value.ok, response.value.status
        assert cli({"op": "issue_get", "key": key})["issue"]["acceptance_criteria"] == [first, second]
    finally:
        context.close()


def validate_requeue_unchanged_assignment(browser, origin, agent_key, cli):
    for width, project in ((390, "REQUEUEMOBILE"), (1280, "REQUEUEDESKTOP")):
        cli({"op": "project_create", "key": project, "name": "Assignment requeue fixture"})
        work = {}
        for variant in ("leased", "review", "ready"):
            issue = cli({"op": "issue_create", "project": project, "kind": "task",
                         "title": f"Requeue {variant} fixture", "assignee": "atlas"})
            key = issue["key"]
            issue = cli({"op": "issue_transition", "key": key,
                         "expected_revision": issue["revision"], "state": "ready"})
            if variant == "leased":
                assert cli({"op": "issue_claim", "project": project, "key": key}, "atlas")["claimed"]["key"] == key
            elif variant == "review":
                issue = cli({"op": "issue_transition", "key": key,
                             "expected_revision": issue["revision"], "state": "in_progress"}, "atlas")
                issue = cli({"op": "issue_submit", "key": key, "expected_revision": issue["revision"],
                             "summary": "Fixture submission", "evidence": [{"reference": "fixture:handoff", "summary": "Work notes"}]}, "atlas")
                cli({"op": "issue_review", "key": key, "expected_revision": issue["revision"],
                     "submission_id": issue["submission"]["id"], "approved": False,
                     "note": "Keep this verification in history"})
            work[variant] = cli({"op": "issue_get", "key": key})["issue"]
        with browser.new_context(viewport={"width": width, "height": 844}) as context:
            page = context.new_page()
            writes = []
            page.on("request", lambda request: writes.append(request.post_data_json)
                    if request.method == "POST" and request.url.endswith("/api/commands") else None)
            page.goto(origin + "/?project=" + project)
            page.get_by_label("Workboard key", exact=True).fill(agent_key)
            page.get_by_role("button", name="Connect to workboard").click()
            for variant, before in work.items():
                key = before["key"]
                page.get_by_role("button", name=f"{key}: {before['title']}", exact=True).click()
                dialog = page.locator("#issue-dialog")
                save = dialog.get_by_role("button", name="Save assignment")
                expect(dialog.get_by_label("Assignee", exact=True)).to_have_value("atlas")
                if variant == "ready":
                    save.click()
                    expect(dialog.get_by_text("Choose a different assignee to change the assignment.")).to_be_visible()
                    assert not any(command["key"] == key for command in writes)
                else:
                    messages = []
                    def confirm_requeue(prompt, accepted):
                        messages.append(prompt.message)
                        prompt.accept() if accepted else prompt.dismiss()
                    page.once("dialog", lambda prompt: confirm_requeue(prompt, False))
                    save.click()
                    assert len(messages) == 1 and "without changing its assignee" in messages[0]
                    assert ("revokes the current claim" if variant == "leased" else "clears the current submission and review") in messages[0]
                    assert cli({"op": "issue_get", "key": key})["issue"] == before
                    assert not any(command["key"] == key for command in writes)
                    page.once("dialog", lambda prompt: confirm_requeue(prompt, True))
                    with page.expect_response(lambda r: r.request.method == "POST" and r.url.endswith("/api/commands")) as changed:
                        save.click()
                    assert changed.value.ok
                    stored = cli({"op": "issue_get", "key": key})["issue"]
                    assert stored["state"] == "ready" and stored["assignee"] == "atlas"
                    assert stored["revision"] == before["revision"] + 1
                    assert stored["lease"] is None and stored["submission"] is None and stored["review"] is None
                    assert [c for c in writes if c["key"] == key] == [{
                        "op": "issue_assign", "key": key, "expected_revision": before["revision"], "assignee": "atlas",
                    }]
                    claim = cli({"op": "issue_claim", "project": project, "key": key}, "atlas")
                    assert claim["claimed"]["key"] == key
                dialog.get_by_role("button", name="Close issue details").click()
                expect(dialog).not_to_be_visible()


def validate_issue_management(browser, origin, agent_key, worker_key, related_key, cli):
    context = browser.new_context(viewport={"width": 390, "height": 844})
    try:
        page = context.new_page()
        page.goto(origin + "/?project=AG")
        page.get_by_label("Workboard key", exact=True).fill(agent_key)
        page.get_by_role("button", name="Connect to workboard").click()
        expect(page.locator("#connection")).to_have_text("Live")
        create = page.get_by_role("button", name="New issue")
        expect(create).to_be_visible()
        create.focus()
        create.press("Enter")
        dialog = page.get_by_role("dialog", name="Create issue")
        title = dialog.get_by_label("Title", exact=True)
        expect(title).to_be_focused()
        expect(dialog.locator("#create-issue-project-context")).to_contain_text("Project: AG")
        expect(dialog.get_by_role("combobox", name="Project", exact=True)).to_have_count(0)
        expect(dialog.get_by_label("Description", exact=True)).to_be_visible()
        summary = dialog.get_by_text("More details", exact=True)
        estimate = dialog.get_by_label("Estimate", exact=True)
        expect(estimate).not_to_be_visible()
        title.fill("Browser-managed fixture")
        summary.focus()
        summary.press("Enter")
        expect(dialog.get_by_role("combobox", name="Assignee", exact=True)).to_have_value("")
        estimate.fill("-1")
        summary.press("Enter")
        expect(estimate).not_to_be_visible()
        dialog.get_by_role("button", name="Create issue", exact=True).click()
        expect(estimate).to_be_visible()
        expect(estimate).to_be_focused()
        estimate.fill("0.3")
        summary.click()
        expect(estimate).not_to_be_visible()
        with page.expect_response(lambda r: r.request.method == "POST" and r.url.endswith("/api/commands")) as written:
            dialog.get_by_role("button", name="Create issue", exact=True).click()
        assert written.value.ok, written.value.status
        key = written.value.json()["key"]
        expect(dialog).not_to_be_visible()
        stored = cli({"op": "issue_get", "key": key})["issue"]
        assert stored["title"] == "Browser-managed fixture"
        assert stored["estimate"] == 0.3
        page.get_by_role("button", name="Browser-managed fixture").click()
        issue = page.locator("#issue-dialog")
        issue.get_by_text("Edit issue", exact=True).click()
        issue.get_by_label("Title", exact=True).fill("Edited browser fixture")
        before = cli({"op": "issue_get", "key": key})["issue"]
        cli({"op": "issue_update", "key": key, "expected_revision": before["revision"], "description": "Updated by a second actor"}, "atlas")
        with page.expect_response(lambda r: r.request.method == "POST" and r.url.endswith("/api/commands")) as stale:
            issue.get_by_role("button", name="Save changes").click()
        assert stale.value.status == 409
        assert cli({"op": "issue_get", "key": key})["issue"]["title"] == "Browser-managed fixture"
        expect(issue.get_by_label("Title", exact=True)).to_have_value("Edited browser fixture")
        expect(issue.get_by_role("button", name="Reload issue")).to_be_visible()
        page.once("dialog", lambda prompt: prompt.accept())
        issue.get_by_role("button", name="Reload issue").click()
        expect(issue.locator(".prose").get_by_text("Updated by a second actor", exact=True)).to_be_visible()
        expect(issue.locator("#detail-state")).to_be_focused()
        expect(page.locator("#error")).not_to_be_visible()
        issue.get_by_text("Edit issue", exact=True).click()
        issue.get_by_label("Title", exact=True).fill("Edited browser fixture")
        issue.get_by_role("button", name="Save changes").click()
        expect(issue.get_by_role("heading", name="Edited browser fixture")).to_be_visible()
        stored = cli({"op": "issue_get", "key": key})["issue"]
        assert stored["title"] == "Edited browser fixture"
        assert stored["estimate"] == 0.3
        issue.get_by_label("Assignee", exact=True).select_option("atlas")
        issue.get_by_role("button", name="Save assignment").click()
        expect(issue.get_by_text("Assignment saved.")).to_be_visible()
        assert cli({"op": "issue_get", "key": key})["issue"]["assignee"] == "atlas"
        issue.get_by_label("Move to", exact=True).select_option("ready")
        issue.get_by_role("button", name="Update status").click()
        expect(issue.get_by_text("Issue status updated.")).to_be_visible()
        assert cli({"op": "issue_get", "key": key})["issue"]["state"] == "ready"
        expect(issue.get_by_role("combobox", name="Move to").get_by_role("option", name="Ready", exact=True)).to_have_count(0)
        issue.get_by_label("Comment", exact=True).fill("Browser fixture handoff")
        cli({"op": "comment_add", "key": key, "body": "Remote fixture handoff"}, "atlas")
        with page.expect_response(lambda r: r.request.method == "GET" and r.url.endswith(f"/api/issues/{key}")):
            page.locator("#refresh").evaluate("button => button.click()")
        expect(issue.get_by_text("New activity is available. Finish your edit or reload the issue.")).to_be_visible()
        expect(issue.get_by_label("Comment", exact=True)).to_have_value("Browser fixture handoff")
        issue.get_by_role("button", name="Add comment").click()
        expect(issue.locator(".comment .prose").filter(has_text="Browser fixture handoff")).to_have_text("Browser fixture handoff")
        comments = cli({"op": "comment_list", "key": key})
        assert [comment["body"] for comment in comments] == ["Remote fixture handoff", "Browser fixture handoff"]
        issue.get_by_label("Other issue key").fill(related_key)
        issue.get_by_label("Relationship", exact=True).select_option("relates_to")
        issue.get_by_role("button", name="Add relationship").click()
        remove = issue.get_by_role("button", name=f"Remove relationship with {related_key}")
        expect(remove).to_be_visible()
        assert cli({"op": "issue_get", "key": key})["links"] == [
            {"source": min(key, related_key), "target": max(key, related_key), "kind": "relates_to"}
        ]
        page.once("dialog", lambda prompt: prompt.accept())
        remove.click()
        expect(remove).to_have_count(0)
        assert cli({"op": "issue_get", "key": key})["links"] == []
        issue.get_by_label("Move to", exact=True).select_option("in_progress")
        issue.get_by_role("button", name="Update status").click()
        expect(issue.get_by_text("Issue status updated.")).to_be_visible()
        assert cli({"op": "issue_get", "key": key})["issue"]["state"] == "in_progress"

        with browser.new_context() as worker:
            worker_page = worker.new_page()
            worker_page.goto(origin + f"/?project=AG&issue={key}")
            worker_page.get_by_label("Workboard key", exact=True).fill(worker_key)
            worker_page.get_by_role("button", name="Connect to workboard").click()
            worker_issue = worker_page.locator("#issue-dialog")
            worker_issue.get_by_label("Submission summary").fill("Completed browser fixture work")
            worker_issue.get_by_label("Evidence reference").fill("test://browser/final")
            worker_issue.get_by_label("Evidence summary").fill("Verified fixture result")
            worker_issue.get_by_role("button", name="Submit for review").click()
            expect(worker_issue.get_by_role("heading", name="Submitted evidence")).to_be_visible()
            expect(worker_issue.get_by_role("button", name="Approve", exact=True)).to_have_count(0)
        submission = cli({"op": "issue_get", "key": key})["issue"]["submission"]
        assert submission["actor"] == "atlas"
        assert submission["evidence"][0]["reference"] == "test://browser/final"
        expect(issue.get_by_role("heading", name="Submitted evidence")).to_be_visible()
        issue.get_by_text("Edit issue", exact=True).click()
        issue.get_by_role("button", name="Save changes").click()
        expect(issue.get_by_text("No changes to save.", exact=True)).to_be_visible(timeout=2500)
        issue.get_by_label("Title", exact=True).fill("Proposed edit after submission")
        with page.expect_event("dialog", timeout=2500) as confirmation:
            page.once("dialog", lambda prompt: prompt.dismiss())
            issue.get_by_role("button", name="Save changes").click()
        assert "clear the current submission" in confirmation.value.message
        assert cli({"op": "issue_get", "key": key})["issue"]["submission"]["id"] == submission["id"]
        page.once("dialog", lambda prompt: prompt.accept())
        issue.locator("#reload-issue").evaluate("button => button.click()")
        expect(issue.get_by_role("button", name="Save changes")).not_to_be_visible()
        issue.get_by_label("Review note").fill("Independent browser fixture review")
        issue.get_by_role("button", name="Approve", exact=True).click()
        expect(issue.get_by_role("heading", name="Independent review")).to_be_visible()
        result = cli({"op": "issue_get", "key": key})["issue"]
        assert result["review"]["submission_id"] == submission["id"]
        assert result["review"]["actor"] == "coordinator" and result["review"]["approved"]
        issue.get_by_role("button", name="Mark done", exact=True).click()
        expect(issue.get_by_label("Move to", exact=True)).to_have_value("backlog")
        assert cli({"op": "issue_get", "key": key})["issue"]["state"] == "done"
        # Reassignment is a coordinator override that can stop leased work.
        page.keyboard.press("Escape")
        claimed = page.get_by_role("button", name="Coordinate work with atomic issue claims")
        claimed.click()
        expect(issue.get_by_label("Assignee", exact=True)).to_have_value("forge")
        issue.get_by_label("Assignee", exact=True).select_option("atlas")
        claimed_key = issue.locator("#detail-key").inner_text().split(" / ")[-1]
        with page.expect_event("dialog", timeout=2500) as confirmation:
            page.once("dialog", lambda prompt: prompt.dismiss())
            issue.get_by_role("button", name="Save assignment").click()
        assert "revoke a claim" in confirmation.value.message
        claimed_issue = cli({"op": "issue_get", "key": claimed_key})["issue"]
        assert claimed_issue["assignee"] == "forge" and claimed_issue["lease"] is not None
        assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")
    finally:
        context.close()


def validate_historical_review(browser, origin, agent_key, cli):
    issue = cli({"op": "issue_create", "project": "LAB", "kind": "task",
                 "title": "Compare exact submission decisions", "assignee": "atlas"})
    key = issue["key"]
    for state in ("ready", "in_progress"):
        issue = cli({"op": "issue_transition", "key": key,
                     "expected_revision": issue["revision"], "state": state})

    def submit(revision, digest):
        return cli({"op": "issue_submit", "key": key, "expected_revision": revision,
                    "summary": "Fixture submission",
                    "evidence": [{"reference": "fixture:digest", "summary": "Recorded digest"}],
                    "artifact": {"version": 1, "files": [{"path": "report.txt", "sha256": digest}]}}, "atlas")

    def review(submitted, approved, note):
        return cli({"op": "issue_review", "key": key,
                    "expected_revision": submitted["revision"], "submission_id": submitted["submission"]["id"],
                    "approved": approved, "note": note})

    original = submit(issue["revision"], "a" * 64)
    rejected = review(original, False, "Original digest failed")
    reopened = cli({"op": "issue_update", "key": key, "expected_revision": rejected["revision"],
                    "acceptance_criteria": ["Recheck the digest"]})
    replacement = submit(reopened["revision"], "b" * 64)
    approved = review(replacement, True, "Replacement digest passed")
    with browser.new_context() as context:
        page = context.new_page()
        page.goto(origin + f"/?project=LAB&view=attention&issue={key}&submission={original['submission']['id']}")
        page.get_by_label("Workboard key", exact=True).fill(agent_key)
        page.get_by_role("button", name="Connect to workboard").click()
        dialog = page.locator("#issue-dialog")
        earlier = dialog.locator("#linked-submission")
        expect(earlier.get_by_role("heading", name="Earlier submission")).to_be_visible()
        expect(earlier.get_by_text("a" * 64, exact=True)).to_be_visible()
        expect(earlier.get_by_role("heading", name=f"Independent review of submission revision {original['revision']}")).to_be_visible()
        expect(earlier).to_contain_text("Changes requested. Original digest failed")
        expect(dialog).not_to_contain_text("Replacement digest passed")
        expect(dialog.locator("form")).to_have_count(0)
        earlier.get_by_role("button", name="View current submission").click()
        expect(dialog.get_by_text("b" * 64, exact=True)).to_be_visible()
        expect(dialog).to_contain_text("Approved. Replacement digest passed")
        expect(dialog.locator("option[value=done]")).to_have_count(1)
        page.go_back()
        expect(earlier.get_by_role("heading", name="Earlier submission")).to_be_visible()
        expect(dialog.locator("form")).to_have_count(0)
    assert cli({"op": "issue_get", "key": key})["issue"] == approved


def validate_management_readback(browser, origin, agent_key, cli):
    issue = cli({"op": "issue_create", "project": "AG", "kind": "task", "title": "Browser readback fixture"})
    key = issue["key"]
    for i in range(102):
        cli({"op": "comment_add", "key": key, "body": f"Fixture comment {i}"})
    with browser.new_context() as context:
        page = context.new_page()
        page.goto(origin + f"/?project=AG&issue={key}")
        page.get_by_label("Workboard key", exact=True).fill(agent_key)
        page.get_by_role("button", name="Connect to workboard").click()
        dialog = page.locator("#issue-dialog")
        comment = dialog.get_by_label("Comment", exact=True)
        comment.fill("Pending comment draft")
        dialog.get_by_role("button", name="Load earlier comments").click()
        expect(dialog.locator(".comment .prose").get_by_text("Fixture comment 0", exact=True)).to_be_visible()
        expect(comment).to_have_value("Pending comment draft", timeout=2500)

        commands = "**/api/commands"
        attempted = []

        def drop_ack(route):
            attempted.append(route.request.headers["idempotency-key"])
            assert route.fetch().ok  # The real server already stored the comment.
            route.abort()

        page.route(commands, drop_ack, times=1)
        dialog.get_by_role("button", name="Add comment").click()
        expect(dialog.get_by_text("The result is unknown.", exact=False).first).to_be_visible()
        page.once("dialog", lambda prompt: prompt.accept())
        page.keyboard.press("Escape")
        page.get_by_role("button", name="Browser readback fixture").click()
        comment.fill("Pending comment draft")

        def record_retry(route):
            attempted.append(route.request.headers["idempotency-key"])
            route.continue_()

        page.route(commands, record_retry, times=1)
        with page.expect_response(lambda r: r.request.method == "POST" and r.url.endswith("/api/commands")) as retry:
            dialog.get_by_role("button", name="Add comment").click()
        assert retry.value.headers.get("idempotent-replayed") == "true"
        assert len(attempted) == 2 and attempted[0] == attempted[1]
        expect(comment).to_have_value("")
        def persisted_count(body):
            return sum(c["body"] == body for c in cli({"op": "comment_list", "key": key, "limit": 200}))

        assert persisted_count("Pending comment draft") == 1

        # A new edit made after confirming a reload must survive that reload's response.
        # Intercept only the browser's request; the actual response is from Workboard.
        issue_url = f"**/api/issues/{key}"
        comment.fill("Draft to discard")
        cli({"op": "comment_add", "key": key, "body": "Updated during reload"})
        with page.expect_response(lambda r: r.request.method == "GET" and r.url.endswith(f"/api/issues/{key}")):
            page.locator("#refresh").evaluate("button => button.click()")
        reload_issue = dialog.get_by_role("button", name="Reload issue")
        expect(reload_issue).to_be_visible()

        def finish_reload_after_edit(route):
            response = route.fetch()
            comment.fill("New draft during reload")
            route.fulfill(response=response)

        page.route(issue_url, finish_reload_after_edit, times=1)
        page.once("dialog", lambda prompt: prompt.accept())
        with page.expect_response(lambda r: r.request.method == "GET" and r.url.endswith(f"/api/issues/{key}")):
            reload_issue.click()
        expect(comment).to_have_value("New draft during reload")
        expect(reload_issue).to_be_visible()

        page.route(issue_url, lambda route: route.fulfill(status=503, json={}), times=1)
        comment.fill("Acknowledged comment")
        dialog.get_by_role("button", name="Add comment").click()
        expect(dialog.get_by_text("Comment added.", exact=True).first).to_be_visible()
        expect(comment).to_have_value("")
        assert persisted_count("Acknowledged comment") == 1

    with browser.new_context() as context:
        page = context.new_page()
        script_errors = []
        page.on("pageerror", lambda error: script_errors.append(str(error)))
        page.add_init_script(f"sessionStorage.setItem('workboard-key', {json.dumps(agent_key)})")
        page.route("**/api/session", lambda route: route.fulfill(status=503, json={}), times=1)
        with page.expect_response(lambda response: response.url.endswith("/api/session")) as lookup:
            page.goto(origin + "/?project=AG")
        assert lookup.value.status == 503
        try:
            expect(page.locator("#connection")).to_have_text("Live")
        except AssertionError as error:
            raise AssertionError(f"Initial read failed: {script_errors}; {page.locator('#error').text_content()}") from error
        page.get_by_role("button", name="Refresh workspace", exact=True).click()
        expect(page.get_by_role("button", name="New issue")).to_be_visible(timeout=2500)


def validate_unrelated_multiline_title_edit(browser, origin, agent_key, cli):
    for width, separator in [(390, "\n"), (1280, "\r\n")]:
        original = f"Warehouse handoff{separator}Review stock"
        seed = cli({"op": "issue_create", "project": "AG", "kind": "task",
                    "title": original, "description": "Original inventory note"})
        key = seed["key"]
        context = browser.new_context(viewport={"width": width, "height": 844})
        try:
            page = context.new_page()
            page.goto(origin + "/?project=AG")
            page.get_by_label("Workboard key", exact=True).fill(agent_key)
            page.get_by_role("button", name="Connect to workboard").click()
            page.get_by_role("button", name="Warehouse handoff", exact=False).filter(
                has=page.get_by_text(key, exact=True)
            ).click()
            issue = page.locator("#issue-dialog")
            issue.get_by_text("Edit issue", exact=True).click()
            expect(issue.get_by_label("Title", exact=True)).to_have_value("Warehouse handoffReview stock")
            if width == 390:
                issue.locator('textarea[name="description"]').fill("Updated inventory note")
            else:
                issue.get_by_label("Priority", exact=True).select_option("high")
            with page.expect_response(lambda r: r.request.method == "POST" and r.url.endswith("/api/commands")) as response:
                issue.get_by_role("button", name="Save changes").click()
            assert response.value.ok, response.value.status
            assert "title" not in response.value.request.post_data_json
            stored = cli({"op": "issue_get", "key": key})["issue"]
            assert stored["title"] == original
            assert stored["revision"] == 2
            if width == 390:
                assert stored["description"] == "Updated inventory note"
            else:
                assert stored["priority"] == "high"
        finally:
            context.close()


def validate_viewer_is_read_only(browser, origin, viewer_key):
    context = browser.new_context(viewport={"width": 1440, "height": 1000})
    try:
        page = context.new_page()
        page.goto(origin)
        field = page.locator("#auth-form input[type=password]")
        expect(field).to_be_visible()
        field.fill(viewer_key)
        page.get_by_role("button", name="Connect to workboard").click()
        expect(page.locator("#auth-dialog")).not_to_be_visible()
        expect(page.locator("#connection")).to_have_text("Live")
        expect(page.get_by_role("button", name="New issue")).to_have_count(0)
        page.get_by_role("button", name="Projects & sprints", exact=True).click()
        expect(page.get_by_role("heading", name="Projects & sprints", exact=True)).to_be_visible()
        expect(page.get_by_role("button", name="Create project")).to_have_count(0)
        assert page.evaluate("sessionStorage.getItem('workboard-key')") is None
        role = page.evaluate("""async (key) => {
          const response = await fetch('/api/session', {
            headers: { Authorization: `Bearer ${key}` }
          });
          return (await response.json()).role;
        }""", viewer_key)
        assert role == "board_viewer", role
        status = page.evaluate("""async (key) => {
          const response = await fetch('/api/commands', {
            method: 'POST',
            headers: {
              Authorization: `Bearer ${key}`,
              'Content-Type': 'application/json',
              'Idempotency-Key': 'viewer-read-only-validation'
            },
            body: JSON.stringify({ op: 'issue_create', project: 'AG', kind: 'task', title: 'must not be created' })
          });
          return response.status;
        }""", viewer_key)
        assert status in (401, 403), f"read-only viewer command status: {status}"
    finally:
        context.close()


def validate_live_comments_preserve_editor(browser, origin, agent_key, cli):
    seed = cli({"op": "issue_create", "project": "AG", "kind": "task", "title": "Focused editor fixture"})
    for width in (390, 1280):
        context = browser.new_context(viewport={"width": width, "height": 844})
        try:
            page = context.new_page()
            writes = []
            page.on("request", lambda request: writes.append(request.url) if request.method == "POST" else None)
            page.goto(origin + "/?project=AG")
            page.get_by_label("Workboard key", exact=True).fill(agent_key)
            page.get_by_role("button", name="Connect to workboard").click()
            page.get_by_role("button", name="Focused editor fixture").click()
            issue = page.locator("#issue-dialog")
            title = issue.get_by_label("Title", exact=True)
            issue.get_by_text("Edit issue", exact=True).click()
            title.focus()
            original = title.element_handle()
            comment = f"Comment while focused at {width}px"
            cli({"op": "comment_add", "key": seed["key"], "body": comment}, "atlas")
            expect(page.locator("#detail-stale")).to_be_visible()
            expect(title).to_be_focused()
            assert original.evaluate("(input) => input.isConnected && input === document.activeElement")
            expect(title).to_have_value("Focused editor fixture")
            close = issue.get_by_role("button", name="Close issue details", exact=True)
            close.focus()
            expect(issue.locator("#issue-comments").get_by_text(comment, exact=True)).to_be_visible()
            expect(close).to_be_focused()

            issue.get_by_text("Edit issue", exact=True).click()
            title.fill("Unsubmitted editor text")
            cli({"op": "comment_add", "key": seed["key"], "body": f"Comment while dirty at {width}px"}, "atlas")
            expect(page.locator("#detail-stale")).to_be_visible()
            expect(title).to_be_focused()
            close.focus()
            expect(title).to_have_value("Unsubmitted editor text")
            expect(page.locator("#detail-stale")).to_be_visible()
            assert cli({"op": "issue_get", "key": seed["key"]})["issue"]["title"] == "Focused editor fixture"
            assert not writes
        finally:
            context.close()


def validate_project_activity_page_overlap(browser, origin, agent_key, cli):
    project = "ACTIVITYPAGE"
    cli({"op": "project_create", "key": project, "name": "Activity boundary fixture"})
    issue = cli({"op": "issue_create", "project": project, "kind": "task", "title": "Activity pagination fixture"})
    for index in range(110):
        cli({"op": "comment_add", "key": issue["key"], "body": f"Activity boundary comment {index}"}, "atlas")
    with browser.new_context(viewport={"width": 390, "height": 844}) as context:
        page = context.new_page()
        headers = {"Authorization": "Bearer " + agent_key}
        endpoint = origin + f"/api/activity?project={project}"
        head = context.request.get(endpoint, headers=headers).json()
        assert len(head["items"]) == 100 and head["next_before"] is not None
        boundary = head["items"][-1]["id"]
        held = []
        writes = []

        def hold_older(route):
            response = route.fetch()
            assert response.ok
            held.append((route, response))

        page.route(f"**/api/activity?project={project}&before=*", hold_older)
        page.on("request", lambda request: writes.append(request.url)
                if request.method == "POST" and request.url.endswith("/api/commands") else None)
        page.goto(origin + f"/?project={project}&view=activity")
        page.get_by_label("Workboard key", exact=True).fill(agent_key)
        page.get_by_role("button", name="Connect to workboard").click()
        expect(page.get_by_text(f"Event #{boundary}", exact=True)).to_be_visible()
        older = page.get_by_role("button", name="Load earlier activity")
        with page.expect_request(lambda request: "/api/activity?" in request.url and "&before=" in request.url):
            older.click()
        cli({"op": "comment_add", "key": issue["key"], "body": "Concurrent project marker"}, "atlas")
        expect(page.get_by_text("Concurrent project marker", exact=True)).to_be_visible()
        expect(older).to_be_disabled()
        assert len(held) == 1
        route, response = held[0]
        route.fulfill(response=response)
        expect(older).to_have_count(0)
        head = context.request.get(endpoint, headers=headers).json()
        tail = context.request.get(endpoint + f"&before={head['next_before']}", headers=headers).json()
        assert tail["next_before"] is None
        expected = [event["id"] for event in head["items"] + tail["items"]]
        visible = page.locator(".activity-list .event-meta span").all_text_contents()
        assert [int(text[7:]) for text in visible if text.startswith("Event #")] == expected
        assert not writes


def validate_live_create_sprint_choices(browser, origin, agent_key, cli):
    for width, project in ((390, "DRAFTMOBILE"), (1280, "DRAFTDESKTOP")):
        cli({"op": "project_create", "key": project, "name": "Live create issue sprint choices"})
        old = cli({"op": "sprint_create", "project": project, "name": "First sprint"})["id"]
        cli({"op": "sprint_transition", "id": old, "state": "active"})
        with browser.new_context(viewport={"width": width, "height": 844}) as context:
            page = context.new_page()
            writes = []
            page.on("request", lambda request: writes.append(request.post_data_json)
                    if request.method == "POST" and request.url.endswith("/api/commands") else None)
            page.goto(origin + "/?project=" + project)
            page.get_by_label("Workboard key", exact=True).fill(agent_key)
            page.get_by_role("button", name="Connect to workboard").click()
            page.get_by_role("button", name="Create issue", exact=True).click()
            dialog = page.get_by_role("dialog", name="Create issue")
            title = dialog.get_by_label("Title", exact=True)
            description = dialog.get_by_label("Description", exact=True)
            title.fill("Preserve the create issue draft")
            description.fill("Keep this description across sprint changes")
            dialog.get_by_text("More details", exact=True).click()
            sprint = dialog.get_by_label("Sprint", exact=True)
            sprint.select_option(old)
            sprint.focus()
            cli({"op": "sprint_transition", "id": old, "state": "completed"})
            upcoming = cli({"op": "sprint_create", "project": project, "name": "Next sprint"})["id"]
            cli({"op": "sprint_transition", "id": upcoming, "state": "active"})
            expect(sprint.locator(f'option[value="{upcoming}"]')).to_have_text("Next sprint · active")
            expect(sprint.locator(f'option[value="{old}"]')).to_have_text("First sprint · unavailable")
            expect(sprint).to_have_value(old)
            expect(sprint).to_be_focused()
            expect(title).to_have_value("Preserve the create issue draft")
            expect(description).to_have_value("Keep this description across sprint changes")
            expect(page.locator("#create-sprint-notice")).to_be_visible()
            submit = dialog.get_by_role("button", name="Create issue", exact=True)
            submit.click()
            assert not writes
            selected = upcoming if width == 390 else ""
            sprint.select_option(selected)
            expect(page.locator("#create-sprint-notice")).not_to_be_visible()
            with page.expect_response(lambda r: r.request.method == "POST" and r.url.endswith("/api/commands")) as sent:
                submit.click()
            assert sent.value.ok
            created = cli({"op": "issue_get", "key": sent.value.json()["key"]})["issue"]
            assert created["sprint"] == (selected or None)
            assert created["description"] == "Keep this description across sprint changes"
            assert len(writes) == 1


def validate_agent_open_workload(browser, origin, agent_key, cli):
    project = "OPEN"
    cli({"op": "project_create", "key": project, "name": "Agent workload fixture"})
    sprint = cli({"op": "sprint_create", "project": project, "name": "One open issue"})["id"]
    keys = []
    for index in range(7):
        command = {"op": "issue_create", "project": project, "kind": "task",
                   "title": f"Assigned work {index}", "assignee": "atlas"}
        if index == 0:
            command["sprint"] = sprint
        keys.append(cli(command)["key"])
    canceled = cli({"op": "issue_create", "project": project, "kind": "task",
                    "title": "Canceled control", "assignee": "atlas"})
    cli({"op": "issue_transition", "key": canceled["key"],
         "expected_revision": canceled["revision"], "state": "canceled"})
    other = cli({"op": "issue_create", "project": project, "kind": "bug",
                 "title": "Unassigned control"})
    tracked = keys + [canceled["key"], other["key"]]
    before = [cli({"op": "issue_get", "key": key})["issue"] for key in tracked]
    for width in (390, 1280):
        with browser.new_context(viewport={"width": width, "height": 844}) as context:
            page = context.new_page()
            writes = []
            page.on("request", lambda request: writes.append(request.url)
                    if request.method == "POST" and request.url.endswith("/api/commands") else None)
            page.goto(origin + "/?project=" + project)
            page.get_by_label("Workboard key", exact=True).fill(agent_key)
            page.get_by_role("button", name="Connect to workboard").click()
            expect(page.locator(".issue-card")).to_have_count(9)
            page.get_by_label("Search issues").fill("No matching text")
            page.get_by_label("Filter by issue type").select_option("bug")
            page.get_by_label("Filter by sprint").select_option(sprint)
            page.locator("[data-view=agents]").click()
            shortcut = page.get_by_role("button", name="View all 7 open issues")
            if width == 390:
                shortcut.press("Enter")
            else:
                shortcut.click()
            expect(page.get_by_label("Open issues only")).to_be_checked()
            expect(page.get_by_label("Search issues")).to_have_value("")
            expect(page.get_by_label("Filter by issue type")).to_have_value("")
            expect(page.get_by_label("Filter by sprint")).to_have_value("")
            expect(page.get_by_label("Filter by agent")).to_have_value("atlas")
            expect(page.locator(".issue-card")).to_have_count(7)
            for index, key in enumerate(keys):
                expect(page.get_by_role("button", name=f"{key}: Assigned work {index}", exact=True)).to_have_count(1)
            expect(page.get_by_text("Canceled control", exact=True)).to_have_count(0)
            page.get_by_label("Open issues only").uncheck()
            expect(page.locator(".issue-card")).to_have_count(8)
            expect(page.get_by_text("Canceled control", exact=True)).to_have_count(1)
            page.get_by_role("button", name="Clear filters", exact=True).click()
            expect(page.locator(".issue-card")).to_have_count(9)
            assert not writes, writes
    assert [cli({"op": "issue_get", "key": key})["issue"] for key in tracked] == before


def validate_project_planning(browser, origin, agent_key, cli):
    context = browser.new_context(viewport={"width": 390, "height": 844})
    try:
        page = context.new_page()
        page.goto(origin)
        page.get_by_label("Workboard key", exact=True).fill(agent_key)
        page.get_by_role("button", name="Connect to workboard").click()
        page.get_by_role("button", name="Projects & sprints", exact=True).click(timeout=5000)
        project = page.get_by_role("form", name="New project")
        project.get_by_label("Project key").fill("PLAN")
        project.get_by_label("Project name").fill("Browser planning fixture")
        project.get_by_role("button", name="Create project").click()
        expect(page.get_by_role("combobox", name="Project", exact=True)).to_have_value("PLAN")
        assert any(p["name"] == "Browser planning fixture" for p in cli({"op": "project_list"}))
        sprint = page.get_by_role("form", name="New sprint")
        sprint_name = sprint.get_by_label("Sprint name")
        sprint_goal = sprint.get_by_label("Goal")
        project_picker = page.get_by_role("combobox", name="Project", exact=True)
        sprint_name.fill("Draft sprint")
        sprint_goal.fill("Draft goal")
        project_picker.select_option("LAB")
        expect(sprint_name).to_have_value("")
        expect(sprint_goal).to_have_value("")
        sprint_name.fill("Separate lab draft")
        project_picker.select_option("PLAN")
        expect(sprint_name).to_have_value("Draft sprint")
        expect(sprint_goal).to_have_value("Draft goal")
        project_picker.select_option("LAB")
        expect(sprint_name).to_have_value("Separate lab draft")
        project_picker.select_option("PLAN")
        expect(sprint_name).to_have_value("Draft sprint")
        assert cli({"op": "sprint_list", "project": "PLAN"}) == []
        assert cli({"op": "sprint_list", "project": "LAB"}) == []
        sprint_name.fill("Browser sprint")
        sprint.get_by_role("button", name="Create sprint").click()
        expect(page.get_by_role("heading", name="Browser sprint", exact=True)).to_be_visible()
        row = page.get_by_role("article", name="Browser sprint")
        row.get_by_role("button", name="Start sprint").click()
        expect(row.get_by_text("Active", exact=True)).to_be_visible()
        row.get_by_role("button", name="View issues in sprint").click()
        selected_sprint = page.get_by_label("Filter by sprint").input_value()
        assert selected_sprint
        page.get_by_role("button", name="Create issue", exact=True).click()
        issue_form = page.get_by_role("dialog", name="Create issue")
        issue_form.get_by_label("Title", exact=True).fill("Planned browser work")
        issue_form.get_by_text("More details", exact=True).click()
        expect(issue_form.get_by_role("combobox", name="Sprint", exact=True)).to_have_value(selected_sprint)
        with page.expect_response(lambda r: r.request.method == "POST" and r.url.endswith("/api/commands")) as planned:
            issue_form.get_by_role("button", name="Create issue", exact=True).click()
        assert planned.value.ok
        planned_key = planned.value.json()["key"]
        assigned_sprint = cli({"op": "issue_get", "key": planned_key})["issue"]["sprint"]
        assert assigned_sprint == selected_sprint
        expect(page.get_by_role("button", name=f"{planned_key}: Planned browser work", exact=True)).to_be_visible()
        page.get_by_role("button", name="New issue").click()
        issue_form.get_by_label("Title", exact=True).fill("Created outside the sprint")
        issue_form.get_by_text("More details", exact=True).click()
        issue_form.get_by_role("combobox", name="Sprint", exact=True).select_option("")
        with page.expect_response(lambda r: r.request.method == "POST" and r.url.endswith("/api/commands")) as outside:
            issue_form.get_by_role("button", name="Create issue", exact=True).click()
        assert outside.value.ok
        outside_key = outside.value.json()["key"]
        assert cli({"op": "issue_get", "key": outside_key})["issue"]["sprint"] is None
        notice = page.locator("#issue-create-notice")
        expect(notice).to_contain_text("created outside your current sprint filter")
        outside_card = page.get_by_role("button", name=f"{outside_key}: Created outside the sprint", exact=True)
        expect(outside_card).to_have_count(0)
        notice.get_by_role("button", name="Show on board").click()
        expect(outside_card).to_be_focused()
        expect(page.get_by_label("Filter by sprint")).to_have_value("")
        # A project overview can lag the independently fetched issue detail.
        # Model only that read skew; save via the real server and verify the DB.
        with browser.new_context() as stale_overview:
            edit_page = stale_overview.new_page()

            def without_sprint(route):
                response = route.fetch()
                data = response.json()
                data["sprints"] = [s for s in data["sprints"] if s["id"] != assigned_sprint]
                route.fulfill(response=response, json=data)

            edit_page.route("**/api/overview?project=PLAN", without_sprint)
            edit_page.goto(origin + f"/?project=PLAN&issue={planned_key}")
            edit_page.get_by_label("Workboard key", exact=True).fill(agent_key)
            edit_page.get_by_role("button", name="Connect to workboard").click()
            stale_issue = edit_page.locator("#issue-dialog")
            stale_issue.get_by_text("Edit issue", exact=True).click()
            stale_issue.get_by_label("Description", exact=True).fill("Edited with a lagging overview")
            with edit_page.expect_response(lambda r: r.request.method == "POST" and r.url.endswith("/api/commands")) as saved:
                stale_issue.get_by_role("button", name="Save changes").click()
            assert saved.value.ok
            stored = cli({"op": "issue_get", "key": planned_key})["issue"]
            assert stored["description"] == "Edited with a lagging overview"
            assert stored["sprint"] == assigned_sprint
            # A live overview can still be fetching while the save response arrives.
            # Drain its handler before closing the context disposes the response.
            edit_page.unroute_all(behavior="wait")
        page.get_by_role("button", name="Projects & sprints", exact=True).click()
        expect(row.get_by_role("button", name="Complete sprint")).to_be_disabled()
        row.get_by_role("button", name="View issues in sprint").click()
        sprint_link = page.url
        sprint_filtered = page.get_by_label("Filter by sprint")
        expect(sprint_filtered).to_have_value(assigned_sprint)
        assert f"sprint={assigned_sprint}" in sprint_link
        page.reload()
        expect(sprint_filtered).to_have_value(assigned_sprint)
        expect(page.get_by_role("button", name="Planned browser work")).to_be_visible()
        with browser.new_context() as linked_context:
            linked = linked_context.new_page()
            linked.goto(sprint_link)
            linked.get_by_label("Workboard key", exact=True).fill(agent_key)
            linked.get_by_role("button", name="Connect to workboard").click()
            expect(linked.get_by_label("Filter by sprint")).to_have_value(assigned_sprint)
            expect(linked.get_by_role("button", name="Planned browser work")).to_be_visible()
            linked.goto(origin + "/?project=PLAN&sprint=unavailable-browser-sprint")
            expect(linked.get_by_role("heading", name="Sprint unavailable")).to_be_visible()
            expect(linked.locator(".issue-card")).to_have_count(0)
            linked.get_by_role("button", name="Clear filters", exact=True).click()
            expect(linked.get_by_label("Filter by sprint")).to_have_value("")
            expect(linked.get_by_role("button", name="Planned browser work")).to_be_visible()
            assert "sprint=" not in linked.url
        page.get_by_role("button", name="Planned browser work").click()
        issue = page.locator("#issue-dialog")
        issue.get_by_text("Edit issue", exact=True).click()
        issue.get_by_role("combobox", name="Sprint", exact=True).select_option("")
        issue.get_by_role("button", name="Save changes").click()
        expect(issue.get_by_text("Issue details saved.")).to_be_visible()
        assert cli({"op": "issue_get", "key": planned_key})["issue"]["sprint"] is None
        page.keyboard.press("Escape")
        page.get_by_role("button", name="Projects & sprints", exact=True).click()
        row.get_by_role("button", name="Complete sprint").click()
        expect(row.get_by_text("Completed", exact=True)).to_be_visible()
        assert cli({"op": "sprint_list", "project": "PLAN"})[0]["state"] == "completed"
        row.get_by_role("button", name="View issues in sprint").click()
        page.get_by_role("button", name="New issue").click()
        issue_form.get_by_text("More details", exact=True).click()
        expect(issue_form.get_by_role("combobox", name="Sprint", exact=True)).to_have_value("")
        expect(issue_form.get_by_role("option", name="Browser sprint · completed")).to_have_count(0)
        page.keyboard.press("Escape")
        assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")
    finally:
        context.close()


def validate_live_sprint_rejection(browser, origin, agent_key, cli):
    sprint = cli({"op": "sprint_create", "project": "AG", "name": "Concurrent completion fixture"})
    cli({"op": "sprint_transition", "id": sprint["id"], "state": "active"})
    context = browser.new_context(viewport={"width": 390, "height": 844})
    try:
        page = context.new_page()
        page.goto(origin + "/?project=AG")
        page.get_by_label("Workboard key", exact=True).fill(agent_key)
        page.get_by_role("button", name="Connect to workboard").click()
        page.get_by_role("button", name="Projects & sprints", exact=True).click()
        card = page.get_by_role("article", name="Concurrent completion fixture")
        complete = card.get_by_role("button", name="Complete sprint")
        expect(complete).to_be_enabled()
        original_form = card.locator("form").element_handle()
        pending = []
        posts = []

        def hold_once(route):
            assert route.request.post_data_json == {
                "op": "sprint_transition", "id": sprint["id"], "state": "completed",
            }
            pending.append(route)

        def record(request):
            if request.method == "POST" and request.url.endswith("/api/commands"):
                posts.append(request.post_data_json)

        page.on("request", record)
        page.route("**/api/commands", hold_once, times=1)
        with page.expect_request(lambda req: req.method == "POST" and req.url.endswith("/api/commands")):
            complete.click()
        created = cli({"op": "issue_create", "project": "AG", "kind": "task",
                       "title": "Concurrent issue blocks completion", "sprint": sprint["id"]}, "atlas")
        expect(card.get_by_text("1 open issue", exact=True)).to_be_visible()
        expect(complete).to_be_disabled()
        assert not original_form.evaluate("(form) => form.isConnected")
        assert len(pending) == 1
        upstream = pending[0].fetch(max_redirects=0)
        assert upstream.status == 409
        error = "finish work or move open issues out of sprint before completing"
        assert upstream.json()["error"]["message"] == error
        pending[0].fulfill(response=upstream)
        notice = page.locator("#planning-status")
        expect(notice).to_have_text(f"Concurrent completion fixture: {error}")
        expect(notice).to_have_attribute("data-error", "true")
        assert len(posts) == 1
        assert cli({"op": "issue_get", "key": created["key"]})["issue"]["sprint"] == sprint["id"]

        cli({"op": "issue_update", "key": created["key"], "expected_revision": 1, "clear_sprint": True})
        expect(card.get_by_text("0 open issues", exact=True)).to_be_visible()
        complete.click()
        expect(card.get_by_text("Completed", exact=True)).to_be_visible()
        expect(notice).to_have_text("Concurrent completion fixture: Completed.")
        assert len(posts) == 2
        page.get_by_role("combobox", name="Project", exact=True).select_option("LAB")
        expect(notice).to_be_empty()
    finally:
        context.close()


def validate(binary, screenshots, chromium):
    with tempfile.TemporaryDirectory(prefix="workboard-web-") as temp:
        database = Path(temp) / "web.sqlite3"

        def cli(command, actor="coordinator"):
            response = subprocess.run([str(binary), "--db", str(database), "--actor", actor, "run"],
                                      input=json.dumps(command), capture_output=True, text=True, check=True)
            return json.loads(response.stdout)["result"]

        def create(kind, title, **extra):
            return cli({"op": "issue_create", "project": "AG", "kind": kind, "title": title, **extra})

        def transition(issue, state, evidence=None):
            if state in ("in_review", "done") and issue["state"] != "in_review":
                evidence = evidence or [{"reference": "test://browser/receipt", "summary": "Inspect fixture receipt"}]
                issue = cli({"op":"issue_submit", "key":issue["key"], "expected_revision":issue["revision"], "summary":"Browser fixture result", "evidence":evidence}, issue["assignee"])
            if state == "in_review": return issue
            if state == "done":
                issue = cli({"op":"issue_review", "key":issue["key"], "expected_revision":issue["revision"], "submission_id":issue["submission"]["id"], "approved":True, "note":"Separate reviewer checked browser fixture"})
            return cli({"op": "issue_transition", "key": issue["key"], "expected_revision": issue["revision"], "state": state})

        cli({"op": "agent_register", "id": "coordinator", "name": "Coordinator", "capabilities": ["planning", "triage"]})
        for actor, name, capabilities in [("forge", "Forge", ["rust", "infrastructure"]), ("atlas", "Atlas", ["research", "planning"]), ("sentinel", "Sentinel", ["testing", "validation"])]:
            cli({"op": "agent_register", "id": actor, "name": name, "capabilities": capabilities})
        cli({"op": "project_create", "key": "AG", "name": "Agent platform", "description": "Building the infrastructure for independent agents."})
        cli({"op": "project_create", "key": "LAB", "name": "Research lab"})
        key = cli({"op": "api_key_create", "agent": "coordinator", "label": "Disposable browser validation"})
        forge_key = cli({"op": "api_key_create", "agent": "forge", "label": "Disposable HTTP validation"})
        epic = create("epic", "A shared workspace for autonomous agents", priority="high", labels=["platform"])
        story = create("story", "Coordinate work with atomic issue claims", parent=epic["key"], priority="high", labels=["coordination", "rust"], description="Agents need a reliable way to pick up work without duplicate execution.", acceptance_criteria=["Only one agent can claim an issue", "Expired claims can be recovered"], metadata={"repository": "soulsteads-agent-workboard"})
        story = transition(story, "ready")
        claim = cli({"op": "issue_claim", "project": "AG", "key": story["key"]}, "forge")["claimed"]
        cli({"op": "comment_add", "key": story["key"], "body": "Atomic selection is implemented. Validating the cross-process race test now."}, "forge")
        bug = create("bug", "Recover work after a worker disconnects", parent=epic["key"], priority="critical", assignee="sentinel", labels=["reliability"])
        bug = transition(bug, "ready")
        bug = transition(bug, "blocked")
        ready = create("task", "Document the agent handoff protocol", assignee="atlas", labels=["docs"])
        ready = transition(ready, "ready")
        review = create("story", "Capture validation evidence on issues", assignee="sentinel", labels=["observability"])
        for state in ["ready", "in_progress", "in_review"]:
            review = transition(review, state)
        done = create("task", "Persist board state across restarts", assignee="forge", labels=["storage"])
        artifact_url = "https://example.invalid/receipts/" + "a" * 140 + ".txt"
        artifact_evidence = [
            {"reference": artifact_url, "summary": "Open the test receipt"},
            {"reference": "receipt/first-task.txt", "summary": "Inspect the local receipt"},
            {"reference": "https://reviewer@example.invalid/receipt", "summary": "Reference with user information"},
            {"reference": "test://browser/receipt", "summary": "Inspect the opaque receipt"},
        ]
        for state in ["ready", "in_progress", "done"]:
            done = transition(done, state, artifact_evidence)
        create("spike", "Explore agent capability-based routing", assignee="atlas", labels=["research"])
        injection = create("bug", "<img src=x onerror=alert('xss')>", description="<script>alert('unsafe')</script>")
        cli({"op": "link_add", "source": ready["key"], "target": bug["key"], "kind": "blocks"})
        activity_key = "wba_" + secrets.token_hex(32)
        viewer_key = "wbv_" + secrets.token_hex(32)
        env = {
            **os.environ,
            "WORKBOARD_ACTIVITY_ADMIN_KEY_SHA256": hashlib.sha256(activity_key.encode()).hexdigest(),
            "WORKBOARD_DASHBOARD_VIEWER_KEY_SHA256": hashlib.sha256(viewer_key.encode()).hexdigest(),
        }
        process = subprocess.Popen([str(binary), "--db", str(database), "web", "--listen", os.environ.get("WORKBOARD_TEST_LISTEN", "127.0.0.1:0")], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, env=env)
        lines = queue.Queue()
        def read_lines():
            for line in process.stderr:
                lines.put(line)
        threading.Thread(target=read_lines, daemon=True).start()
        try:
            line = lines.get(timeout=15)
            assert "http://" in line, line
            url = line.split("http://", 1)[1].split()[0]
            origin = "http://" + url
            request = urllib.request.Request(origin + "/api/commands",
                data=json.dumps({"op": "issue_heartbeat", "key": story["key"], "lease_token": claim["lease"]["token"]}).encode(),
                headers={"Authorization": "Bearer " + forge_key["api_key"], "Content-Type": "application/json"})
            with urllib.request.urlopen(request, timeout=10) as response:
                assert json.load(response)["assignee"] == "forge"
            with sync_playwright() as p:
                browser = p.chromium.launch(**({"executable_path": chromium} if chromium else {}))

                context = browser.new_context(viewport={"width": 1440, "height": 1000})
                page = context.new_page()
                errors = []
                page.on("pageerror", lambda error: errors.append(str(error)))
                page.goto(origin)
                expect(page.get_by_role("heading", name="Your agents, in view.")).to_be_visible()
                expect(page.get_by_text("Which key do I use?", exact=True)).to_be_visible()
                page.get_by_label("Workboard key", exact=True).fill("invalid")
                page.get_by_role("button", name="Connect to workboard").click()
                expect(page.locator("#auth-error")).to_contain_text("invalid")
                page.get_by_label("Workboard key", exact=True).fill(key["api_key"])
                page.get_by_role("button", name="Connect to workboard").click()
                expect(page.locator("#auth-dialog")).not_to_be_visible()
                expect(page.locator(".issue-card")).to_have_count(8)
                expect(page.locator("#connection")).to_have_text("Live")
                # Keep the sidebar and header on the same navy palette, with a light workspace.
                # The board canvas uses the Gateway palette; keep checking the rendered color.
                expect(page.locator("body")).to_have_css("background-color", "rgb(243, 245, 247)")
                chrome_background = "rgb(19, 33, 49)"
                sidebar = page.locator(".sidebar")
                expect(sidebar).to_have_css("background-color", chrome_background)
                topbar = page.locator(".topbar")
                expect(topbar).to_have_css("background-color", chrome_background)
                expect(page.locator("#page-title")).to_have_css("color", chrome_background)
                expect(page.locator(".nav-item.selected")).to_have_css("background-color", "rgb(36, 71, 64)")
                assert page.locator(".sidebar").bounding_box()["width"] >= 220
                assert page.evaluate("document.documentElement.scrollWidth <= innerWidth"), "desktop page overflows"
                colors = page.evaluate("""() => {
                    const selected = document.querySelector('.nav-item.selected');
                    const connect = document.querySelector('#connect');
                    return {
                      selectedForeground: getComputedStyle(selected).color,
                      selectedBackground: getComputedStyle(selected).backgroundColor,
                      actionForeground: getComputedStyle(connect).color,
                      actionBackground: getComputedStyle(connect).backgroundColor,
                    };
                }""")
                assert contrast_ratio(colors["selectedForeground"], colors["selectedBackground"]) >= 4.5
                assert contrast_ratio(colors["actionForeground"], colors["actionBackground"]) >= 4.5
                for surface, selectors in (
                    (sidebar, (
                        ".brand", ".brand-caption", ".workspace-label",
                        ".nav-item:not(.selected)", ".sidebar-bottom small", ".read-only",
                    )),
                    (topbar, (".breadcrumb", ".breadcrumb strong", "#connection", "#sign-out", "#refresh")),
                ):
                    for selector in selectors:
                        foreground = surface.locator(selector).first.evaluate("el => getComputedStyle(el).color")
                        assert contrast_ratio(foreground, chrome_background) >= 4.5, selector
                # A keyboard user must see a focus outline against the dark topbar, not
                # merely the indigo outline used on the light workspace.
                sign_out = page.locator("#sign-out")
                refresh = page.locator("#refresh")
                sign_out.focus()
                page.keyboard.press("Tab")
                assert page.evaluate("document.activeElement === document.querySelector('#refresh')")
                refresh_focus = page.evaluate("""() => {
                    const control = document.activeElement;
                    const topbar = control.closest('.topbar');
                    const style = getComputedStyle(control);
                    return { color: style.outlineColor, width: style.outlineWidth, background: getComputedStyle(topbar).backgroundColor };
                }""")
                assert refresh_focus["width"] == "3px", refresh_focus
                assert contrast_ratio(refresh_focus["color"], refresh_focus["background"]) >= 3, refresh_focus
                page.keyboard.press("Shift+Tab")
                assert page.evaluate("document.activeElement === document.querySelector('#sign-out')")
                sign_out_focus = page.evaluate("""() => {
                    const control = document.activeElement;
                    const topbar = control.closest('.topbar');
                    const style = getComputedStyle(control);
                    return { color: style.outlineColor, width: style.outlineWidth, background: getComputedStyle(topbar).backgroundColor };
                }""")
                assert sign_out_focus["width"] == "3px", sign_out_focus
                assert contrast_ratio(sign_out_focus["color"], sign_out_focus["background"]) >= 3, sign_out_focus
                # System forced-colors must keep a visible focus indicator rather than
                # preserving the authored light topbar outline.
                page.emulate_media(forced_colors="active")
                # Hold a real background refresh to test focus during a slow response.
                pending = []
                def is_overview(url):
                    return url.split("?", 1)[0] == origin + "/api/overview"

                def hold_overview(route):
                    if route.request.headers.get("x-workboard-focus-fixture") == "yes":
                        pending.append(route)
                    else:
                        route.continue_()

                sign_out.focus()
                page.keyboard.press("Tab")
                expect(refresh).to_be_focused()
                page.route(is_overview, hold_overview)
                page.evaluate("""() => {
                    const originalFetch = window.fetch;
                    window.focusFixture = { overviewRequests: 0, restore: () => { window.fetch = originalFetch; } };
                    window.fetch = (resource, options) => {
                        const url = new URL(resource, location.href);
                        if (url.origin !== location.origin || url.pathname !== '/api/overview') {
                            return originalFetch(resource, options);
                        }
                        window.focusFixture.overviewRequests++;
                        // The fixture holds this request beyond normal network timing.
                        const headers = new Headers(options?.headers);
                        headers.set('x-workboard-focus-fixture', 'yes');
                        return originalFetch(resource, { ...options, headers, signal: AbortSignal.timeout(120000) });
                    };
                }""")
                try:
                    page.wait_for_function("""() => {
                        if (window.focusFixture.overviewRequests) return true;
                        if (document.querySelector('#refresh').getAttribute('aria-disabled') !== 'true') {
                            document.dispatchEvent(new Event('visibilitychange'));
                        }
                        return false;
                    }""")
                    expect(refresh).to_have_attribute("aria-disabled", "true")
                    expect(refresh).to_be_focused()
                    page.keyboard.press("Shift+Tab")
                    expect(sign_out).to_be_focused()
                    page.keyboard.press("Tab")
                    expect(refresh).to_be_focused()
                    forced_focus = refresh.evaluate("""control => {
                        const style = getComputedStyle(control);
                        return { color: style.outlineColor, width: style.outlineWidth, background: getComputedStyle(control.closest('.topbar')).backgroundColor };
                    }""")
                    assert forced_focus["width"] == "3px", forced_focus
                    assert contrast_ratio(forced_focus["color"], forced_focus["background"]) >= 3, forced_focus
                    expect(refresh).to_have_attribute("aria-disabled", "true")
                    request_count = page.evaluate("window.focusFixture.overviewRequests")
                    assert request_count == 1 and len(pending) == 1, (request_count, len(pending))
                    page.keyboard.press("Enter")
                    expect(refresh).to_be_focused()
                    expect(refresh).to_have_attribute("aria-disabled", "true")
                    assert page.evaluate("window.focusFixture.overviewRequests") == request_count, (
                        "Activation while busy started another overview request"
                    )
                    pending.pop().fulfill(status=503, json={"error": {"message": "Fixture refresh interruption"}})
                    expect(page.locator("#connection")).to_have_text("Disconnected")
                    expect(page.locator("#error")).to_contain_text("Fixture refresh interruption")
                finally:
                    for route in pending:
                        route.continue_()
                    page.unroute(is_overview, hold_overview)
                    page.evaluate("window.focusFixture.restore()")
                expect(refresh).not_to_have_attribute("aria-disabled", "true")
                expect(refresh).to_be_focused()
                page.emulate_media(forced_colors="none")
                with page.expect_response(lambda response: is_overview(response.url) and response.ok):
                    page.keyboard.press("Enter")
                expect(page.locator("#connection")).to_have_text("Live")
                expect(page.locator("#error")).not_to_be_visible()
                expect(refresh).not_to_have_attribute("aria-disabled", "true")
                expect(refresh).to_be_focused()
                # Keyboard activation is the same functional path as pointer navigation,
                # and has a visible outline against the dark sidebar.
                board_nav = page.get_by_role("button", name="Issue board", exact=False)
                board_nav.focus()
                page.keyboard.press("Tab")
                expect(page.get_by_role("button", name="Needs attention", exact=True)).to_be_focused()
                focus = page.evaluate("""() => {
                    const style = getComputedStyle(document.activeElement);
                    return { color: style.outlineColor, width: style.outlineWidth, offset: style.outlineOffset };
                }""")
                assert focus["width"] == "3px" and focus["offset"] == "3px", focus
                assert contrast_ratio(focus["color"], chrome_background) >= 3, focus
                page.keyboard.press("Enter")
                expect(page.get_by_role("heading", name="Needs attention", exact=True)).to_be_visible()
                page.keyboard.press("Tab")
                assert page.evaluate("document.activeElement === document.querySelector('[data-view=agents]')")
                page.keyboard.press("Enter")
                expect(page.get_by_role("heading", name="Agents", exact=True)).to_be_visible()
                board_nav.focus()
                page.keyboard.press("Space")
                expect(page.get_by_role("heading", name="Issue board")).to_be_visible()
                expect(page.locator(".issue-card")).to_have_count(8)
                if screenshots:
                    Path(screenshots).mkdir(parents=True, exist_ok=True)
                    page.screenshot(path=str(Path(screenshots) / "board-desktop.png"), full_page=True)
                page.get_by_role("searchbox", name="Search issues").fill("atomic")
                expect(page.locator(".issue-card")).to_have_count(1)
                page.get_by_role("button", name=f"{story['key']}: {story['title']}", exact=True).click()
                expect(page.locator("#detail-title")).to_have_text(story["title"])
                expect(page.locator("#detail-content")).to_contain_text("Atomic selection is implemented")
                expect(page.locator("#detail-content")).to_contain_text("Only one agent can claim an issue")
                assert claim["lease"]["token"] not in page.content()
                if screenshots:
                    page.screenshot(path=str(Path(screenshots) / "issue-detail.png"), full_page=True)
                page.get_by_role("button", name="Close issue details").click()
                page.get_by_role("button", name="Clear filters").click()
                page.get_by_role("button", name=f"{done['key']}: {done['title']}", exact=True).click()
                expect(page.locator("#detail-content")).to_contain_text("Submitted evidence")
                expect(page.locator("#detail-content")).to_contain_text("Independent review")
                expect(page.locator("#detail-content")).to_contain_text("does not verify external outcomes")
                evidence = page.locator("section").filter(has=page.get_by_role("heading", name="Submitted evidence", exact=True))
                expect(evidence.get_by_role("listitem")).to_have_count(4)
                expect(evidence.get_by_role("link")).to_have_count(1)
                open_artifact = evidence.get_by_role("link", name="Open artifact: Open the test receipt (opens in new tab)")
                expect(open_artifact).to_have_attribute("href", artifact_url)
                expect(open_artifact).to_have_attribute("target", "_blank")
                expect(open_artifact).to_have_attribute("rel", "noopener noreferrer")
                for item in artifact_evidence:
                    expect(evidence.get_by_text(item["reference"], exact=True)).to_be_visible()
                page.set_viewport_size({"width": 390, "height": 844})
                assert evidence.locator("ul").evaluate("el => el.scrollWidth <= el.clientWidth"), "long evidence URL overflows"
                page.set_viewport_size({"width": 1440, "height": 1000})
                page.get_by_text("Submitted issue snapshot", exact=True).click()
                expect(page.locator("#detail-content")).to_contain_text(done["title"])
                if screenshots:
                    page.screenshot(path=str(Path(screenshots) / "evidence-review.png"), full_page=True)
                page.keyboard.press("Escape")
                page.get_by_label("Filter by agent").select_option("atlas")
                expect(page.locator(".issue-card")).to_have_count(2)
                page.get_by_role("button", name="Clear filters").click()
                page.get_by_label("Filter by issue type").select_option("spike")
                expect(page.locator(".issue-card")).to_have_count(1)
                page.get_by_role("button", name="Clear filters").click()
                page.get_by_role("button", name="Agents", exact=False).filter(has=page.locator(".nav-count")).click()
                expect(page.locator(".agent-card")).to_have_count(4)
                if screenshots:
                    page.screenshot(path=str(Path(screenshots) / "agents-desktop.png"), full_page=True)
                page.get_by_role("button", name="Projects & sprints", exact=True).click()
                expect(page.get_by_role("heading", name="Projects & sprints", exact=True, level=1)).to_be_visible()
                page.get_by_role("button", name="Activity", exact=False).click()
                expect(page.locator(".activity-list")).to_contain_text("claimed work")
                page.go_back()
                expect(page.get_by_role("heading", name="Projects & sprints", exact=True, level=1)).to_be_visible()
                assert "view=planning" in page.url
                page.go_forward()
                expect(page.get_by_role("heading", name="Activity", exact=True, level=1)).to_be_visible()
                assert "view=activity" in page.url
                page.get_by_role("button", name="Issue board", exact=False).click()
                # A real CLI mutation must become visible without pressing Refresh.
                board = page.locator(".board")
                board.focus()
                board.evaluate("board => board.scrollLeft = 90")
                old_scroll = board.evaluate("board => board.scrollLeft")
                assert old_scroll > 0
                live = create("task", "Live refresh integration evidence", labels=["browser-test"])
                expect(page.get_by_role("button", name=f"{live['key']}: {live['title']}", exact=True)).to_be_visible(timeout=10000)
                expect(board).to_be_focused()
                assert board.evaluate("board => board.scrollLeft") == old_scroll
                search = page.get_by_role("searchbox", name="Search issues")
                search.fill("nothing-matches-10487")
                expect(page.get_by_role("heading", name="No matching issues")).to_be_visible()
                clear_filters = page.get_by_role("button", name="Clear filters")
                clear_filters.focus()
                page.keyboard.press("Enter")
                expect(search).to_be_focused()
                expect(search).to_have_value("")
                expect(page.locator(".issue-card").first).to_be_visible()
                page.keyboard.press("Tab")
                expect(page.get_by_label("Filter by agent")).to_be_focused()
                # Delay the real selected-project response, not the Rust data.
                switching_search = page.get_by_role("searchbox", name="Search issues")
                def finish_project_switch_after_typing(route):
                    response = route.fetch()
                    assert response.ok and response.json()["project"] == "LAB"
                    switching_search.fill("Live refresh")
                    expect(page.get_by_role("heading", name="Switching projects")).to_be_visible()
                    expect(page.locator("#breadcrumb")).to_have_text("Research lab")
                    expect(page.locator(".issue-card")).to_have_count(0)
                    expect(page.locator("#metrics")).to_be_hidden()
                    route.fulfill(response=response)

                page.route("**/api/overview?project=LAB", finish_project_switch_after_typing, times=1)
                page.get_by_role("combobox", name="Project", exact=True).select_option("LAB")
                expect(page.get_by_role("heading", name="No issues yet")).to_be_visible()
                expect(switching_search).to_have_value("Live refresh")
                page.get_by_role("combobox", name="Project", exact=True).select_option("AG")
                expect(page.locator(".issue-card")).to_have_count(9)

                # Returning to the cached project should show its board if the refresh fails.
                project_picker = page.get_by_role("combobox", name="Project", exact=True)
                cached_overview = "**/api/overview?project=AG"

                def fail_cached_project_refresh(route):
                    route.fulfill(status=503, json={"error": "Fixture refresh failure"})

                def return_to_cached_project(route):
                    page.route(cached_overview, fail_cached_project_refresh)
                    project_picker.select_option("AG")
                    route.fulfill(status=503, json={"error": "Stale fixture request"})

                page.route("**/api/overview?project=LAB", return_to_cached_project, times=1)
                project_picker.select_option("LAB")
                expect(page.locator("#error")).to_contain_text("Showing the last received data")
                expect(page.locator("#content")).to_have_attribute("aria-busy", "false")
                expect(page.locator(".issue-card:visible")).to_have_count(9)
                expect(page.locator("#metrics")).to_be_visible()
                expect(page.locator("#updated")).to_have_text("Showing last received data")
                page.unroute(cached_overview, fail_cached_project_refresh)
                page.locator("#refresh").click()
                expect(page.locator("#connection")).to_have_text("Live", timeout=10000)

                # Rendering hostile issue text must not interpret markup or script.
                assert page.locator("img[src=x]").count() == 0
                page.get_by_role("searchbox", name="Search issues").fill("<img")
                page.locator(".issue-card").click()
                expect(page.locator("#detail-title")).to_have_text(injection["title"])
                assert page.locator("#detail-content script").count() == 0
                page.keyboard.press("Escape")
                page.get_by_role("button", name="Clear filters").click()
                # On phones the sidebar becomes a compact header while the wide board
                # retains its own horizontal scroll region. Neither 320px nor 390px
                # screens may widen the document.
                page.set_viewport_size({"width": 320, "height": 844})
                expect(page.locator(".sidebar")).to_be_visible()
                expect(page.locator(".sidebar")).to_have_css("position", "static")
                expect(sidebar).to_have_css("background-color", chrome_background)
                expect(topbar).to_have_css("background-color", chrome_background)
                expect(page.locator(".sidebar nav")).to_have_css("display", "flex")
                assert page.evaluate("document.documentElement.scrollWidth <= innerWidth"), "320px page overflows"
                assert page.locator(".board").evaluate("board => board.scrollWidth > board.clientWidth"), "board lost its local horizontal scroll"
                page.set_viewport_size({"width": 390, "height": 844})
                expect(page.locator(".sidebar")).to_be_visible()
                if screenshots:
                    page.screenshot(path=str(Path(screenshots) / "board-mobile.png"), full_page=True)
                assert page.evaluate("document.documentElement.scrollWidth <= innerWidth"), "390px page overflows"
                page.evaluate("window.scrollTo(0, 0)")
                first_card = page.locator(".board .issue-card").first
                bounds = first_card.bounding_box()
                assert bounds and bounds["y"] + 40 < 844, "The first issue is not readable on the initial mobile screen"
                summary = page.get_by_role("button", name="Project summary", exact=True)
                expect(summary).to_have_attribute("aria-expanded", "false")
                expect(page.locator("#metrics")).to_be_hidden()
                summary.click()
                expect(page.locator("#metrics")).to_be_visible()
                summary.click()
                expect(page.locator("#metrics")).to_be_hidden()
                jump = page.get_by_role("combobox", name="Jump to issue status")
                jump.select_option("ready")
                ready_card = page.locator('[data-board-status="ready"] .issue-card').first
                assert ready_card.evaluate("""issue => {
                    const card = issue.getBoundingClientRect();
                    const board = issue.closest(".board").getBoundingClientRect();
                    return card.left >= board.left - 1 && card.right <= board.right + 1;
                }"""), "The selected status should show the whole card width"
                page.get_by_role("searchbox", name="Search issues").fill("atomic")
                page.locator(".issue-card").click()
                expect(page.locator("#detail-title")).to_have_text(story["title"])
                assert page.locator("#issue-dialog").bounding_box()["width"] <= 390
                page.keyboard.press("Escape")
                page.get_by_role("button", name="Sign out").click()
                expect(page.locator("#auth-dialog")).to_be_visible()
                assert "Atomic selection is implemented" not in page.content()
                page.get_by_label("Workboard key", exact=True).fill(key["api_key"])
                page.get_by_role("button", name="Connect to workboard").click()
                expect(page.locator("#auth-dialog")).not_to_be_visible()
                cli({"op": "api_key_revoke", "id": key["key"]["id"]})
                expect(page.locator("#auth-dialog")).to_be_visible(timeout=10000)
                expect(page.locator("#auth-error")).to_contain_text("revoked")
                assert not errors, errors
                context.close()
                filter_key = cli({"op": "api_key_create", "agent": "coordinator", "label": "Board search scope fixture"})
                validate_board_search_scope(browser, origin, filter_key["api_key"], cli)
                lab_issue = cli({"op": "issue_create", "project": "LAB", "kind": "task", "title": "Activity fixture"})
                issue_keys = [story["key"], lab_issue["key"]]
                for i in range(101):
                    cli({"op": "comment_add", "key": issue_keys[i % 2], "body": f"Private fixture comment {i}"},
                        "forge" if i % 2 == 0 else "atlas")
                validate_activity_sign_in(browser, origin, activity_key, issue_keys)
                management_key = cli({"op": "api_key_create", "agent": "coordinator", "label": "Browser management fixture"})
                worker_key = cli({"op": "api_key_create", "agent": "atlas", "label": "Browser work submission fixture"})
                validate_assignee_filter_values(browser, origin, management_key["api_key"], cli)
                validate_missing_project_recovery(browser, origin, management_key["api_key"])
                validate_draft_dismissal(browser, origin, management_key["api_key"], bug["key"], ready["key"])
                validate_issue_management(browser, origin, management_key["api_key"], worker_key["api_key"], ready["key"], cli)
                validate_historical_review(browser, origin, management_key["api_key"], cli)
                validate_literal_labels(browser, origin, management_key["api_key"], cli)
                validate_max_length_labels(browser, origin, management_key["api_key"], cli)
                validate_multiline_criteria(browser, origin, management_key["api_key"], cli)
                validate_requeue_unchanged_assignment(browser, origin, management_key["api_key"], cli)
                validate_management_readback(browser, origin, management_key["api_key"], cli)
                validate_live_comments_preserve_editor(browser, origin, management_key["api_key"], cli)
                validate_project_planning(browser, origin, management_key["api_key"], cli)
                validate_live_sprint_rejection(browser, origin, management_key["api_key"], cli)
                validate_project_activity_page_overlap(browser, origin, management_key["api_key"], cli)
                validate_live_create_sprint_choices(browser, origin, management_key["api_key"], cli)
                validate_agent_open_workload(browser, origin, management_key["api_key"], cli)
                validate_viewer_is_read_only(browser, origin, viewer_key)
                validate_child_evidence(browser, origin, management_key["api_key"], viewer_key, cli)
                validate_first_issue_onboarding(browser, origin, management_key["api_key"], viewer_key, cli)
                validate_review_card_outcomes(browser, origin, management_key["api_key"], cli)
                validate_attention_filters(browser, origin, management_key["api_key"], viewer_key, cli)
                validate_unrelated_multiline_title_edit(browser, origin, management_key["api_key"], cli)
                browser.close()
            print("PASS: Chromium desktop and mobile Workboard; project and sprint planning, issue creation and editing, stale revision rejection and live drafts, relationships, assignment, comments, worker submission and independent review, board and activity access, keyboard, layout, and sign-out")
        finally:
            process.terminate()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()


def validate_attention_filters(browser, origin, agent_key, viewer_key, cli):
    project = "TRIAGE"
    cli({"op": "project_create", "key": project, "name": "Attention fixture"})
    sprint = cli({"op": "sprint_create", "project": project, "name": "This sprint"})
    outside = cli({"op": "issue_create", "project": project, "kind": "task",
                   "assignee": "atlas", "title": "Outside sprint", "priority": "high"})
    inside = cli({"op": "issue_create", "project": project, "kind": "task",
                  "assignee": "coordinator", "title": "Inside sprint", "sprint": sprint["id"]})
    for issue in (outside, inside):
        for state in ("ready", "in_progress"):
            issue = cli({"op": "issue_transition", "key": issue["key"], "state": state,
                         "expected_revision": issue["revision"]})

    url = f"{origin}/?project={project}&view=attention&sprint={sprint['id']}"
    with browser.new_context(viewport={"width": 320, "height": 844}) as context:
        page = context.new_page()
        page.goto(url)
        page.get_by_label("Workboard key", exact=True).fill(agent_key)
        page.get_by_role("button", name="Connect to workboard").click()
        filters = page.get_by_role("group", name="Filter needs attention")
        count = page.locator("#attention-count")
        rows = page.locator(".attention-row h3")
        expect(count).to_have_text("1 of 2 project handoffs")
        expect(rows).to_have_text(["Inside sprint"])
        filters.get_by_label("Accountable owner").select_option("other")
        expect(count).to_have_text("0 of 2 project handoffs")
        expect(page.get_by_role("heading", name="No handoffs match these filters")).to_be_visible()
        page.go_back()
        expect(count).to_have_text("1 of 2 project handoffs")
        expect(filters.get_by_label("Accountable owner")).to_have_value("")
        filters.get_by_label("Accountable owner").select_option("mine")
        bookmark = page.url
        assert "owner=mine" in bookmark and "coordinator" not in bookmark
        page.reload()
        expect(rows).to_have_text(["Inside sprint"])
        expect(filters.get_by_label("Accountable owner")).to_have_value("mine")
        page.locator(".attention-row a").click()
        dialog = page.locator("#issue-dialog")
        expect(dialog.get_by_role("heading", name="Inside sprint")).to_be_visible()
        page.go_back()
        expect(dialog).not_to_be_visible()
        page.locator("#project").select_option("AG")
        expect(page.locator("#breadcrumb")).to_have_text("Agent platform")
        page.go_forward()
        expect(dialog.get_by_role("heading", name="Inside sprint")).to_be_visible()
        expect(filters.get_by_label("Accountable owner")).to_have_value("mine")
        page.goto(bookmark)
        expect(rows).to_have_text(["Inside sprint"])
        page.get_by_role("button", name="Reset view").press("Enter")
        expect(count).to_have_text("2 of 2 project handoffs")
        expect(rows).to_have_text(["Outside sprint", "Inside sprint"])
        expect(filters.get_by_label("Sprint")).to_be_focused()
        assert page.evaluate("document.documentElement.scrollWidth === innerWidth")

    with browser.new_context() as context:
        page = context.new_page()
        page.goto(bookmark)
        page.get_by_label("Workboard key", exact=True).fill(viewer_key)
        page.get_by_role("button", name="Connect to workboard").click()
        expect(page.get_by_role("heading", name="This filter needs an active agent key")).to_be_visible()
        expect(page.locator("#attention-count")).to_have_text("0 of 2 project handoffs")
        page.get_by_role("button", name="Reset view").click()
        expect(page.locator(".attention-row h3")).to_have_text(["Outside sprint", "Inside sprint"])
    assert cli({"op": "issue_get", "key": inside["key"]})["issue"]["revision"] == inside["revision"] + 2


def validate_first_issue_onboarding(browser, origin, agent_key, viewer_key, cli):
    cli({"op": "project_create", "key": "FIRST", "name": "First project"})
    url = origin + "/?project=FIRST"
    with browser.new_context(viewport={"width": 390, "height": 844}) as context:
        page = context.new_page()
        page.goto(url)
        page.get_by_label("Workboard key", exact=True).fill(viewer_key)
        page.get_by_role("button", name="Connect to workboard").click()
        empty = page.locator("#content")
        expect(empty.get_by_role("heading", name="No issues yet")).to_be_visible()
        expect(empty).to_contain_text("an agent or a teammate creates one")
        expect(page.get_by_role("button", name="Create issue", exact=True)).to_have_count(0)
        expect(page.get_by_role("button", name="New issue")).to_have_count(0)

    with browser.new_context(viewport={"width": 390, "height": 844}) as context:
        page = context.new_page()
        page.goto(url)
        page.get_by_label("Workboard key", exact=True).fill(agent_key)
        page.get_by_role("button", name="Connect to workboard").click()
        empty = page.locator("#content")
        expect(empty.get_by_role("heading", name="No issues yet")).to_be_visible()
        expect(empty).to_contain_text("Create an issue to start tracking work")
        create = page.get_by_role("button", name="Create issue", exact=True)
        expect(create).to_have_count(1)
        expect(create).to_have_css("min-height", "44px")
        expect(page.get_by_role("button", name="New issue")).to_have_count(0)
        assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")
        create.focus()
        create.press("Enter")
        dialog = page.get_by_role("dialog", name="Create issue")
        title = dialog.get_by_label("Title", exact=True)
        expect(title).to_be_focused()
        page.keyboard.press("Escape")
        expect(dialog).not_to_be_visible()
        expect(create).to_be_focused()
        create.press("Enter")
        expect(dialog.get_by_label("Estimate", exact=True)).not_to_be_visible()
        title.fill("First browser-created issue")
        dialog.get_by_role("button", name="Create issue", exact=True).click()
        first = page.get_by_role("button", name="FIRST-1: First browser-created issue", exact=True)
        expect(first).to_be_visible()
        expect(first).to_be_focused()
        page.get_by_role("searchbox", name="Search issues").fill("no match")
        expect(empty.get_by_role("heading", name="No matching issues")).to_be_visible()
        expect(create).to_have_count(0)
        expect(page.get_by_role("button", name="New issue")).to_be_visible()


def validate_review_card_outcomes(browser, origin, agent_key, cli):
    project = "REVIEWS"
    cli({"op": "project_create", "key": project, "name": "Review outcomes"})
    cases = []
    for verdict in (None, True, False):
        title = f"Review fixture {len(cases) + 1}"
        issue = cli({"op": "issue_create", "project": project, "kind": "task",
                     "assignee": "sentinel", "title": title})
        for state in ("ready", "in_progress"):
            issue = cli({"op": "issue_transition", "key": issue["key"],
                         "expected_revision": issue["revision"], "state": state})
        issue = cli({"op": "issue_submit", "key": issue["key"], "expected_revision": issue["revision"],
                     "summary": "Fixture checks completed",
                     "evidence": [{"reference": "test://review-card", "summary": "Check output"}]}, "sentinel")
        if verdict is not None:
            issue = cli({"op": "issue_review", "key": issue["key"], "expected_revision": issue["revision"],
                         "submission_id": issue["submission"]["id"], "approved": verdict,
                         "note": "Fixture review"})
        label = "Waiting for review" if verdict is None else "Approved" if verdict else "Changes requested"
        assert issue["state"] == "in_review"
        cases.append((issue["key"], title, label))
    control = cli({"op": "issue_create", "project": project, "kind": "task",
                   "assignee": "sentinel", "title": "Still in backlog"})
    for width, height in ((1280, 800), (390, 844)):
        with browser.new_context(viewport={"width": width, "height": height}) as context:
            page = context.new_page()
            page.goto(f"{origin}/?project={project}")
            page.get_by_label("Workboard key", exact=True).fill(agent_key)
            page.get_by_role("button", name="Connect to workboard").click()
            for key, title, label in cases:
                card = page.get_by_role("button", name=f"{key}: {title}", exact=True)
                status = card.get_by_text(label, exact=True)
                expect(status).to_be_visible()
                expect(card).to_have_accessible_description(label)
                colors = status.evaluate("el => [getComputedStyle(el).color, getComputedStyle(el).backgroundColor]")
                assert contrast_ratio(*colors) >= 4.5
            card = page.get_by_role("button", name=f"{control['key']}: {control['title']}", exact=True)
            expect(card.locator(".card-review")).to_have_count(0)


def validate_private_projects(binary, chromium):
    with tempfile.TemporaryDirectory(prefix="workboard-private-") as temp:
        database = Path(temp) / "web.sqlite3"
        env = {**os.environ, "WORKBOARD_ENABLE_PRIVATE_PROJECTS": "1"}
        env.pop("WORKBOARD_API_KEY", None)
        activity = "wba_" + secrets.token_hex(32)
        viewer = "wbv_" + secrets.token_hex(32)
        env["WORKBOARD_ACTIVITY_ADMIN_KEY_SHA256"] = hashlib.sha256(activity.encode()).hexdigest()
        env["WORKBOARD_DASHBOARD_VIEWER_KEY_SHA256"] = hashlib.sha256(viewer.encode()).hexdigest()
        args = [str(binary), "--db", str(database), "--actor", "owner"]

        def cli(command, token=None):
            cli_env = {**env, **({"WORKBOARD_API_KEY": token} if token else {})}
            result = subprocess.run(args + ["run"], input=json.dumps(command), capture_output=True,
                                    text=True, env=cli_env, timeout=10)
            assert result.returncode == 0, result.stdout or result.stderr
            return json.loads(result.stdout)["result"]

        keys = {}
        for actor in ("owner", "reviewer", "outsider"):
            cli({"op": "agent_register", "id": actor, "name": actor})
            keys[actor] = cli({"op": "api_key_create", "agent": actor, "label": "Browser fixture"})["api_key"]
        cli({"op": "project_create", "key": "OPEN", "name": "Legacy fixture"})
        cli({"op": "issue_create", "project": "OPEN", "kind": "task", "title": "Legacy public control"})
        project = cli({"op": "project_create_private", "name": "Private browser fixture"}, keys["owner"])["key"]
        cli({"op": "issue_create", "project": project, "kind": "task", "title": "Protected issue fixture"}, keys["owner"])
        sprint_name = "Private sprint fixture"
        cli({"op": "sprint_create", "project": project, "name": sprint_name}, keys["owner"])
        grant = {"op": "project_member_grant", "project": project, "agent": "reviewer"}
        revoke = {**grant, "op": "project_member_revoke"}
        process = subprocess.Popen(args + ["web", "--listen", "127.0.0.1:0"], env=env,
                                   stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
        stderr = process.stderr
        assert stderr is not None
        try:
            lines = queue.Queue()
            threading.Thread(target=lambda: lines.put(stderr.readline()), daemon=True).start()
            line = lines.get(timeout=10)
            origin = "http://" + line.split("http://", 1)[1].split()[0]
            with sync_playwright() as playwright:
                with playwright.chromium.launch(executable_path=chromium) as browser:
                    for width in (1280, 390):
                        cli(grant, keys["owner"])
                        with browser.new_context(viewport={"width": width, "height": 844}) as context:
                            page = context.new_page()
                            page.goto(origin)
                            page.get_by_label("Workboard key", exact=True).fill(keys["reviewer"])
                            page.get_by_role("button", name="Connect to workboard").click()
                            picker = page.get_by_role("combobox", name="Project", exact=True)
                            public = page.get_by_role("button", name="OPEN-1: Legacy public control", exact=True)
                            secret = page.get_by_role("button", name=f"{project}-1: Protected issue fixture", exact=True)
                            expect(public).to_be_visible()
                            expect(picker.get_by_role("option").filter(has_text="Private browser fixture")).to_have_count(1)
                            with page.expect_request(lambda r: r.url == f"{origin}/api/events/stream?project={project}", timeout=4000):
                                picker.select_option(project)
                            expect(secret).to_be_visible()
                            expect(public).to_have_count(0)
                            if width == 1280:
                                page.locator("#create-issue").click()
                                expect(page.locator("#create-issue-project-context")).to_contain_text("Private browser fixture")
                                page.get_by_role("button", name="Close create issue form", exact=True).click()
                                scoped = f"{origin}/api/overview?project={project}"
                                fallback = f"{origin}/api/overview"

                                def unavailable(route):
                                    route.abort("connectionfailed")

                                page.route(scoped, unavailable)
                                page.locator("#refresh").click()
                                expect(page.locator("#error")).to_contain_text("Showing the last received data")
                                expect(secret).to_be_visible()
                                page.unroute(scoped, unavailable)
                                held_fallback = []

                                def hold_fallback(route):
                                    held_fallback.append(route)
                                    page.evaluate("() => { window.fallbackHeld = true; }")

                                page.route(fallback, hold_fallback)
                                held_sprint = []
                                commands = f"{origin}/api/commands"

                                def hold_sprint_response(route):
                                    if route.request.post_data_json.get("op") == "sprint_transition":
                                        response = route.fetch()
                                        assert response.ok, response.status
                                        held_sprint.append((route, response))
                                        page.evaluate("() => { window.sprintResponseHeld = true; }")
                                    else:
                                        route.continue_()

                                page.route(commands, hold_sprint_response)
                                page.get_by_role("button", name="Projects & sprints").click()
                                sprint = page.get_by_role("article", name=sprint_name)
                                with page.expect_request(lambda r: r.url == commands and r.method == "POST"):
                                    sprint.get_by_role("button", name="Start sprint").click()
                                expect(page.locator("#planning-status")).to_contain_text("Submitting once")
                                page.wait_for_function("() => window.sprintResponseHeld")
                                assert len(held_sprint) == 1
                            cli(revoke, keys["owner"])
                            if width == 1280:
                                page.wait_for_function("() => window.fallbackHeld")
                                expect(secret).to_have_count(0)
                                expect(picker.locator(f'option[value="{project}"]')).to_have_count(0)
                                expect(page.locator("#create-issue-project-context")).to_be_empty()
                                route, response = held_sprint.pop()
                                with page.expect_response(lambda r: r.url == commands and r.request.method == "POST"):
                                    route.fulfill(response=response)
                                page.wait_for_function("() => [...operations.values()].some(op => op.accepted && !op.busy)")
                                expect(page.locator("#planning-status")).to_be_empty()
                                page.unroute(commands, hold_sprint_response)
                                assert len(held_fallback) == 1
                                # Keep servicing later requests as failures until the error is shown.
                                page.route(fallback, unavailable)
                                held_fallback.pop().abort("connectionfailed")
                                expect(page.locator("#error")).to_contain_text("Unable to sync this project")
                                page.unroute(fallback)
                            expect(public).to_be_visible(timeout=8000)
                            expect(secret).to_have_count(0)
                            expect(picker.get_by_role("option").filter(has_text="Private browser fixture")).to_have_count(0)
                            print(f"{width}px: granted reviewer switched to private project; revocation removed its board and picker entry", flush=True)
                    cli(grant, keys["owner"])
                    with browser.new_context() as context:
                        page = context.new_page()
                        page.goto(f"{origin}/?project=OPEN&issue={project}-1")
                        page.get_by_label("Workboard key", exact=True).fill(keys["reviewer"])
                        page.get_by_role("button", name="Connect to workboard").click()
                        dialog = page.get_by_role("dialog")
                        expect(dialog.get_by_role("heading", name="Protected issue fixture", exact=True)).to_be_visible()
                        detail_url = f"{origin}/api/issues/{project}-1"
                        held_reads = []

                        def hold_detail_reads(route):
                            if len(held_reads) < 2:
                                held_reads.append(route)
                                if len(held_reads) == 2:
                                    page.evaluate("() => { window.detailReadsHeld = true; }")
                            else:
                                route.abort("connectionfailed")

                        page.route(detail_url, hold_detail_reads)
                        page.evaluate("() => { void refreshDetail(); void refreshDetail(); }")
                        page.wait_for_function("() => window.detailReadsHeld")
                        cli(revoke, keys["owner"])
                        held_reads[1].abort("connectionfailed")
                        denied = held_reads[0].fetch()
                        assert denied.status == 404, denied.status
                        held_reads[0].fulfill(response=denied)
                        expect(dialog).not_to_be_visible()
                        expect(page.locator("#detail-content")).to_be_empty()
                        expect(page.get_by_role("button", name="OPEN-1: Legacy public control", exact=True)).to_be_visible()
                        print("Revocation cleared an already-open issue over a still-available board", flush=True)
                    for token, prefix in ((keys["outsider"], "/api"), (viewer, "/api"), (activity, "/api/admin")):
                        api = playwright.request.new_context(base_url=origin, extra_http_headers={"Authorization": "Bearer " + token})
                        try:
                            overview = api.get(f"{prefix}/overview")
                            assert overview.ok, overview.status
                            assert [p["key"] for p in overview.json()["projects"]] == ["OPEN"]
                            for path in (f"/overview?project={project}", f"/issues/{project}-1", f"/issues/{project}-1/events", f"/issues/{project}-1/comments"):
                                assert api.get(prefix + path).status == 404, path
                            result = api.get(prefix + "/activity")
                            assert result.ok and project not in result.text()
                        finally:
                            api.dispose()
                    print("Outsider, board viewer and activity administrator saw only legacy data", flush=True)
        finally:
            process.terminate()
            try:
                process.wait(timeout=4)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=4)
            stderr.close()


if __name__ == "__main__":
    from validate_agent_lease_expiry import validate_agent_lease_expiry

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", nargs="?", default="target/debug/soulsteads-workboard")
    parser.add_argument("--install-browser", action="store_true", help="Install matching Chromium before validation")
    parser.add_argument("--with-deps", action="store_true", help="Install Chromium system dependencies too (Linux/CI)")
    parser.add_argument("--screenshots", help="Optional directory for desktop/mobile QA screenshots")
    parser.add_argument("--chromium", default=os.environ.get("WORKBOARD_CHROMIUM"), help="Use an already installed Chromium executable")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--human-only", action="store_true", help="Run human sign-in tests only (requires an owner-controlled TMPDIR)")
    mode.add_argument("--private-projects-only", action="store_true", help="Only validate private project membership and scoped live refresh")
    args = parser.parse_args()
    if args.install_browser:
        subprocess.run([sys.executable, "-m", "playwright", "install", "chromium"] + (["--with-deps"] if args.with_deps else []), check=True)
    if args.human_only:
        from validate_agent_roster import validate as validate_agent_roster
        from validate_board_operator import validate as validate_board_operator
        from validate_human_auth import validate_human_auth
        from validate_owner_enrollment import validate_owner_enrollment

        binary = Path(args.binary).resolve(strict=True)
        validate_owner_enrollment(binary, args.chromium)
        validate_human_auth(binary, args.chromium)
        validate_board_operator(binary, args.chromium)
        validate_agent_roster(binary, args.chromium)
        sys.exit(0)
    validate_private_projects(Path(args.binary).resolve(strict=True), args.chromium)
    if args.private_projects_only:
        raise SystemExit(0)

    validate(Path(args.binary).resolve(strict=True), args.screenshots, args.chromium)
    validate_live_control_focus(Path(args.binary).resolve(strict=True), args.chromium)
    validate_issue_return_focus(Path(args.binary).resolve(strict=True), args.chromium)
    validate_agent_lease_expiry(Path(args.binary).resolve(strict=True), args.chromium)
    validate_review_history(Path(args.binary).resolve(strict=True), args.chromium)
    validate_relationship_labels(Path(args.binary).resolve(strict=True), args.chromium)
    validate_pasted_text(Path(args.binary).resolve(strict=True), args.chromium)
    validate_evidence_pending(Path(args.binary).resolve(strict=True), args.chromium)
    validate_live_issue_paging(Path(args.binary).resolve(strict=True), args.chromium)
    validate_issue_catchup(Path(args.binary).resolve(strict=True), args.chromium)
