"""Exercise review history with real isolated SQLite, HTTP and two browser actors."""
from contextlib import contextmanager
import json
from pathlib import Path
import subprocess
import tempfile

from playwright.sync_api import expect, sync_playwright


def validate_review_history(binary, chromium=None, asset=None):
    with tempfile.TemporaryDirectory(prefix="workboard-review-history-") as folder:
        db = str(Path(folder) / "fixture.db")

        def cli(actor, op, **params):
            result = subprocess.run(
                [str(binary), "--db", db, "--actor", actor, "run", json.dumps({"op": op, **params})],
                text=True, capture_output=True, check=True,
            )
            return json.loads(result.stdout)["result"]

        cli("worker", "agent_register", id="worker", name="Fixture Worker")
        cli("reviewer", "agent_register", id="reviewer", name="Fixture Reviewer")
        cli("reviewer", "project_create", key="QA", name="Review history")
        issue = cli("reviewer", "issue_create", project="QA", kind="task",
                    title="Count fixture inventory", assignee="worker")
        issue_key = issue["key"]
        for state in ("ready", "in_progress"):
            issue = cli("worker", "issue_transition", key=issue_key,
                        expected_revision=issue["revision"], state=state)
        keys = {name: cli("reviewer", "api_key_create", agent=name, label="History fixture")["api_key"]
                for name in ("worker", "reviewer")}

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

        with sync_playwright() as playwright:
            browser = playwright.chromium.launch(executable_path=chromium)

            def open_issue(context, origin, role):
                page = context.new_page()
                page.set_default_timeout(5000)
                if asset:
                    def replace_asset(route):
                        original = route.fetch()
                        assert original.ok
                        route.fulfill(response=original, body=asset)
                    page.route("**/app.js", replace_asset)
                page.goto(origin + f"/?project=QA&issue={issue_key}")
                page.get_by_label("Workboard key", exact=True).fill(keys[role])
                page.get_by_role("button", name="Connect to workboard").click()
                issue = page.locator("#issue-dialog")
                expect(issue.get_by_role("heading", name="Issue history")).to_be_visible()
                return issue

            def submit(issue, label, reference):
                issue.get_by_label("Submission summary").fill(label)
                issue.get_by_label("Evidence reference").fill(reference)
                issue.get_by_label("Evidence summary").fill(f"Evidence for {label}")
                issue.get_by_role("button", name="Submit for review").click()
                expect(issue.get_by_role("heading", name="Submitted evidence")).to_be_visible()

            def change_state(issue, state):
                issue.get_by_label("Move to", exact=True).select_option(state)
                issue.get_by_role("button", name="Update status").click()
                expect(issue.get_by_text("Issue status updated.")).to_be_visible()

            def past_history(issue):
                history = issue.locator("#issue-events")
                first_review = history.locator("details").filter(has_text="Review record · Changes requested")
                first_review.locator("summary").click()
                expect(first_review.get_by_text("Count the <loading bay> as well.", exact=True)).to_be_visible()
                first_submission = history.locator("details").filter(has_text="Initial count")
                first_submission.locator("summary").click()
                expect(first_submission.get_by_text("fixture:pantry-sheet", exact=True)).to_be_visible()
                expect(first_submission.get_by_text("Evidence for Initial count", exact=True)).to_be_visible()
                assert set(first_submission.locator("p").all_inner_texts()) & set(first_review.locator("p").all_inner_texts())

            with server() as origin, browser.new_context(viewport={"width": 390, "height": 844}) as worker,                     browser.new_context(viewport={"width": 1280, "height": 900}) as reviewer:
                worker_issue = open_issue(worker, origin, "worker")
                submit(worker_issue, "Initial count", "fixture:pantry-sheet")
                reviewer_issue = open_issue(reviewer, origin, "reviewer")
                reviewer_issue.get_by_label("Review note").fill("Count the <loading bay> as well.")
                reviewer_issue.get_by_role("button", name="Request changes", exact=True).click()
                expect(reviewer_issue.get_by_role("heading", name="Independent review")).to_be_visible()
                worker_issue = open_issue(worker, origin, "worker")
                expect(worker_issue.get_by_role("heading", name="Independent review")).to_be_visible()
                change_state(worker_issue, "in_progress")
                expect(worker_issue.get_by_role("heading", name="Independent review")).to_have_count(0)
                expect(worker_issue.get_by_role("heading", name="Submitted evidence")).to_have_count(0)
                past_history(worker_issue)
                submit(worker_issue, "Updated count", "fixture:loading-bay")
                reviewer_issue = open_issue(reviewer, origin, "reviewer")
                reviewer_issue.get_by_label("Review note").fill("Approved the updated inventory.")
                reviewer_issue.get_by_role("button", name="Approve", exact=True).click()
                expect(reviewer_issue.get_by_role("heading", name="Independent review")).to_be_visible()
                change_state(reviewer_issue, "done")

            with server() as origin, browser.new_context() as worker:
                worker_issue = open_issue(worker, origin, "worker")
                past_history(worker_issue)
                expect(worker_issue.get_by_role("heading", name="Independent review")).to_be_visible()
                expect(worker_issue.get_by_role("heading", name="Submitted evidence").locator("..")).to_contain_text("fixture:loading-bay")
                expect(worker_issue.get_by_text("reviewer: Approved. Approved the updated inventory.", exact=True)).to_be_visible()
                latest_review = worker_issue.locator("#issue-events details").filter(has_text="Review record · Approved")
                latest_review.locator("summary").click()
                expect(latest_review.get_by_text("Approved the updated inventory.", exact=True)).to_be_visible()
                final = cli("worker", "issue_get", key=issue_key)["issue"]
                assert final["state"] == "done" and final["review"]["approved"]
            browser.close()
