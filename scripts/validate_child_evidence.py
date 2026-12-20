"""Check current child evidence and exact submission links in the dashboard."""
from urllib.parse import parse_qs, urlsplit

from playwright.sync_api import expect


def validate_child_evidence(browser, origin, agent_key, viewer_key, cli):
    project = "TEAM"
    cli({"op": "project_create", "key": project, "name": "Cooperative evidence"})

    def create(kind, title, **fields):
        return cli({"op": "issue_create", "project": project, "kind": kind, "title": title, **fields})

    def move(issue, state):
        return cli({"op": "issue_transition", "key": issue["key"], "expected_revision": issue["revision"],
                    "state": state})

    def submit(issue, **fields):
        return cli({"op": "issue_submit", "key": issue["key"], "expected_revision": issue["revision"],
                    "summary": "Submitted note belongs inside the child",
                    "evidence": [{"reference": "fixture:child", "summary": "Child evidence note"}], **fields},
                   issue["assignee"])

    def approve(issue, reviewer):
        return cli({"op": "issue_review", "key": issue["key"], "expected_revision": issue["revision"],
                    "submission_id": issue["submission"]["id"], "approved": True,
                    "note": "Review note belongs inside the child"}, reviewer)

    parent = move(move(create("epic", "Review a team result", assignee="coordinator"), "ready"), "in_progress")
    implementation = create("task", "Prepare a scoped implementation", parent=parent["key"], assignee="forge")
    submitted = submit(move(move(implementation, "ready"), "in_progress"),
                       artifact={"version": 1, "files": [{"path": "private-fixture.txt", "sha256": "a" * 64}]})
    completed = move(approve(submitted, "sentinel"), "done")
    canceled = move(create("task", "Testing interrupted", parent=parent["key"], assignee="sentinel"), "canceled")
    report = create("task", "Record test observations", parent=parent["key"], assignee="atlas")
    pending = submit(move(move(report, "ready"), "in_progress"))
    parent = approve(submit(parent), "forge")

    for width, credential in ((1280, agent_key), (320, viewer_key)):
        with browser.new_context(viewport={"width": width, "height": 800}, has_touch=width == 320) as context:
            page = context.new_page()
            writes = []
            page.on("request", lambda request: writes.append(request.url)
                    if request.method == "POST" and request.url.endswith("/api/commands") else None)
            page.goto(f"{origin}/?project={project}&view=attention&issue={parent['key']}")
            page.get_by_label("Workboard key", exact=True).fill(credential)
            page.get_by_role("button", name="Connect to workboard").click()
            section = page.get_by_role("heading", name="Child issues", exact=True).locator("..")

            def child(title):
                button = page.get_by_role("button", name=title, exact=True)
                return section.get_by_role("listitem").filter(has=button)

            delivered = child(f"{completed['key']} · {completed['title']}")
            heading = section.get_by_role("heading", name="Child issues", exact=True)
            expect(heading).to_be_visible()
            expect(delivered).to_contain_text("by forge")
            expect(delivered).to_contain_text("1 file reported")
            expect(delivered).to_contain_text("Approved by sentinel")
            expect(delivered).to_contain_text("Parent reviewer forge also authored this child’s current submission.")
            missing = child(f"{canceled['key']} · {canceled['title']}")
            expect(missing).to_contain_text("Canceled")
            expect(missing).to_contain_text("No current submission")
            expect(missing.get_by_role("link")).to_have_count(0)
            unreviewed = child(f"{pending['key']} · {pending['title']}")
            expect(unreviewed).to_contain_text("No manifest submitted")
            expect(unreviewed).to_contain_text("No decision for this submission")
            expect(unreviewed).not_to_contain_text("Parent reviewer")
            expect(section).not_to_contain_text("private-fixture.txt")
            expect(section).not_to_contain_text("Child evidence note")
            expect(section).not_to_contain_text("Review note belongs inside the child")
            revision = submitted["submission"]["revision"]
            link = delivered.get_by_role("link", name=f"{completed['key']} · Submission revision {revision}")
            assert parse_qs(urlsplit(link.get_attribute("href")).query)["submission"] == [submitted["submission"]["id"]]
            link.press("Enter")
            exact = page.locator("#linked-submission").get_by_role("heading", name="Submitted evidence", exact=True)
            expect(exact).to_be_focused()
            assert parse_qs(urlsplit(page.url).query)["issue"] == [completed["key"]]
            page.go_back()
            expect(heading).to_be_visible()
            assert parse_qs(urlsplit(page.url).query)["issue"] == [parent["key"]]
            assert page.locator("#issue-dialog").evaluate("el => el.scrollWidth <= el.clientWidth + 1")
            assert not writes

    focus_parent = create("epic", "Observe child evidence during updates")
    focus_child = create("task", "Focus on this existing submission", parent=focus_parent["key"], assignee="forge")
    focus_child = submit(move(move(focus_child, "ready"), "in_progress"))
    spare = create("task", "Another child remains", parent=focus_parent["key"])
    with browser.new_context(viewport={"width": 320, "height": 600}, has_touch=True) as context:
        page = context.new_page()
        page.goto(f"{origin}/?project={project}&issue={focus_parent['key']}")
        page.get_by_label("Workboard key", exact=True).fill(viewer_key)
        page.get_by_role("button", name="Connect to workboard").click()
        section = page.get_by_role("heading", name="Child issues", exact=True)
        title = page.get_by_role("button", name=f"{focus_child['key']} · {focus_child['title']}", exact=True)
        revision = focus_child["submission"]["revision"]
        link = page.get_by_role("link", name=f"{focus_child['key']} · Submission revision {revision}")
        dialog = page.locator("#issue-dialog")
        link.focus()
        href = link.get_attribute("href")
        scroll = dialog.evaluate("el => { el.scrollTop = 32; return el.scrollTop; }")
        cli({"op": "comment_add", "key": focus_parent["key"], "body": "Parent refreshed while the link remained current."})
        expect(dialog.locator("#issue-comments").get_by_text(
            "Parent refreshed while the link remained current.", exact=True)).to_be_visible()
        expect(link).to_be_focused()
        expect(link).to_have_attribute("href", href)
        assert dialog.evaluate("el => el.scrollTop") == scroll

        reassigned = cli({"op": "issue_assign", "key": focus_child["key"], "expected_revision": focus_child["revision"],
                          "assignee": "sentinel"})
        expect(link).to_have_count(0)
        expect(title).to_be_focused()
        assert dialog.evaluate("el => el.scrollTop") == scroll

        cli({"op": "issue_update", "key": reassigned["key"], "expected_revision": reassigned["revision"],
             "clear_parent": True})
        expect(title).to_have_count(0)
        expect(section).to_be_focused()
        assert dialog.evaluate("el => el.scrollTop") == scroll

        cli({"op": "issue_update", "key": spare["key"], "expected_revision": spare["revision"],
             "clear_parent": True})
        expect(section).to_have_count(0)
        expect(dialog.get_by_role("heading", name=focus_parent["title"], exact=True)).to_be_focused()
        assert dialog.evaluate("el => el.scrollTop") == scroll
