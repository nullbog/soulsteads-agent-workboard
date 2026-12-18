"""Verify evidence inputs stay locked across a real browser submission."""
from contextlib import contextmanager
import json
from pathlib import Path
import subprocess
import tempfile

from playwright.sync_api import expect, sync_playwright


def validate_evidence_pending(binary, chromium=None, asset=None, baseline=False):
    with tempfile.TemporaryDirectory(prefix="workboard-evidence-pending-") as folder:
        db = str(Path(folder) / "fixture.sqlite3")

        def cli(op, **fields):
            result = subprocess.run(
                [str(binary), "--db", db, "--actor", "worker", "run", json.dumps({"op": op, **fields})],
                text=True, capture_output=True, check=True,
            )
            return json.loads(result.stdout)["result"]

        cli("agent_register", id="worker", name="Evidence fixture worker")
        cli("project_create", key="QA", name="Evidence fixture")
        credential = cli("api_key_create", agent="worker", label="Browser evidence fixture")["api_key"]
        fixtures = []
        for mode in ("held", "immediate"):
            issue = cli("issue_create", project="QA", kind="task", title=f"Evidence {mode}", assignee="worker")
            for state in ("ready", "in_progress"):
                issue = cli("issue_transition", key=issue["key"], expected_revision=issue["revision"], state=state)
            fixtures.append((mode, issue["key"]))

        @contextmanager
        def server():
            with subprocess.Popen(
                [str(binary), "--db", db, "web", "--listen", "127.0.0.1:0"],
                text=True, stderr=subprocess.PIPE, stdout=subprocess.DEVNULL,
            ) as process:
                try:
                    line = process.stderr.readline()
                    assert "http://" in line, line
                    yield "http://" + line.split("http://", 1)[1].split()[0]
                finally:
                    process.terminate()
                    process.wait(timeout=10)

        with server() as origin, sync_playwright() as playwright:
            browser = playwright.chromium.launch(executable_path=chromium)
            for mode, key in fixtures:
                with browser.new_context(viewport={"width": 390 if mode == "held" else 1280, "height": 844}) as context:
                    page = context.new_page()
                    page.set_default_timeout(5000)
                    captured = []
                    queued = []

                    def pending(route):
                        request = route.request
                        if request.method == "POST" and request.post_data_json["op"] == "issue_submit":
                            captured.append(request.post_data_json)
                            if mode == "held":
                                queued.append(route)
                                return  # Explicitly continue this one request after testing the held UI.
                        route.continue_()

                    page.route("**/api/commands", pending)
                    if asset:
                        def substitute(route):
                            response = route.fetch()
                            assert response.ok
                            route.fulfill(response=response, body=asset)
                        page.route("**/app.js", substitute)
                    page.goto(origin + f"/?project=QA&issue={key}")
                    page.get_by_label("Workboard key", exact=True).fill(credential)
                    page.get_by_role("button", name="Connect to workboard").click()
                    issue = page.locator("#issue-dialog")
                    add = issue.get_by_role("button", name="Add evidence reference")
                    remove = issue.get_by_role("button", name="Remove this reference")
                    submit = issue.get_by_role("button", name="Submit for review")
                    issue.get_by_label("Submission summary").fill("Synthetic reviewed work")
                    add.click()
                    expect(remove).to_be_enabled()
                    remove.click()
                    expect(issue.get_by_label("Evidence reference")).to_have_count(1)
                    add.click()
                    expected = [
                        {"reference": "fixture:first", "summary": "First prepared item"},
                        {"reference": "fixture:second", "summary": "Second prepared item"},
                    ]
                    for idx, entry in enumerate(expected):
                        issue.get_by_label("Evidence reference").nth(idx).fill(entry["reference"])
                        issue.get_by_label("Evidence summary").nth(idx).fill(entry["summary"])
                    submit.click()
                    if mode == "held":
                        expect(issue.get_by_text("Submitting once…", exact=True)).to_be_visible()
                        expect(submit).to_be_disabled()
                        expect(issue.get_by_label("Evidence reference").first).to_be_disabled()
                        for _ in range(100):
                            if queued:
                                break
                            page.wait_for_timeout(10)
                        assert len(queued) == 1
                        if baseline:
                            add.click()
                            issue.get_by_label("Evidence reference").last.fill("fixture:late")
                            issue.get_by_label("Evidence summary").last.fill("Late text lost on success")
                            expect(issue.get_by_label("Evidence reference")).to_have_count(3)
                        else:
                            expect(add).to_be_disabled()
                            expect(remove).to_be_disabled()
                            expect(issue.get_by_label("Evidence reference")).to_have_count(2)
                        assert cli("issue_get", key=key)["issue"]["state"] == "in_progress"
                        queued[0].continue_()
                    expect(issue.get_by_role("heading", name="Submitted evidence")).to_be_visible()
                    evidence = issue.get_by_role("heading", name="Submitted evidence").locator("..")
                    expect(evidence).to_contain_text("fixture:first")
                    expect(evidence).to_contain_text("fixture:second")
                    expect(evidence).not_to_contain_text("fixture:late")
                    assert len(captured) == 1 and captured[0]["evidence"] == expected
                    installed = cli("issue_get", key=key)["issue"]
                    assert installed["state"] == "in_review" and installed["submission"]["evidence"] == expected
                    events = [event for event in cli("events", key=key) if event["action"] == "evidence_submitted"]
                    assert len(events) == 1 and events[0]["data"]["submission"]["evidence"] == expected
                    page.reload()
                    expect(evidence).to_contain_text("fixture:second")
                    expect(evidence).not_to_contain_text("fixture:late")
                    assert len(captured) == 1
                    print(f"{mode}: exactly one accepted submission with both prepared rows; baseline={baseline}")
            browser.close()
