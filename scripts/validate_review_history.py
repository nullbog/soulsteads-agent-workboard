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

            def open_issue(context, origin, role, submission_id=None, key=issue_key):
                page = context.new_page()
                page.set_default_timeout(5000)
                if asset:
                    def replace_asset(route):
                        original = route.fetch()
                        assert original.ok
                        route.fulfill(response=original, body=asset)
                    page.route("**/app.js", replace_asset)
                route = f"/?project=QA&issue={key}"
                if submission_id:
                    route += f"&submission={submission_id}"
                page.goto(origin + route)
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
                issue.get_by_role("button", name="Update status").press("Enter")
                expect(issue.get_by_text("Issue status updated.")).to_be_visible()

            def past_history(issue):
                history = issue.locator("#issue-events")
                first_review = history.locator("details").filter(has_text="Review record · Changes requested")
                first_review.locator("summary").click()
                expect(first_review.get_by_text("Count the <loading bay> as well.", exact=True)).to_be_visible()
                first_submission = history.locator("details").filter(has_text="Initial count")
                first_submission.locator("summary").click()
                expect(first_submission.get_by_text("https://example.invalid/pantry-sheet", exact=True)).to_be_visible()
                expect(first_submission.get_by_text("Evidence for Initial count", exact=True)).to_be_visible()
                assert set(first_submission.locator("p").all_inner_texts()) & set(first_review.locator("p").all_inner_texts())

            with server() as origin, browser.new_context(viewport={"width": 390, "height": 844}) as worker,                     browser.new_context(viewport={"width": 1280, "height": 900}) as reviewer:
                worker_issue = open_issue(worker, origin, "worker")
                submit(worker_issue, "Initial count", "https://example.invalid/pantry-sheet")
                first = cli("worker", "issue_get", key=issue_key)["issue"]["submission"]
                reviewer_issue = open_issue(reviewer, origin, "reviewer", first["id"])
                review_note = "Count the <loading bay> as well."
                note = reviewer_issue.get_by_label("Review note")
                note.fill(review_note)
                received = []

                def lose_first_review_receipt(route):
                    received.append(route.fetch().status)
                    route.abort()

                reviewer_issue.page.route("**/api/commands", lose_first_review_receipt)
                reviewer_issue.get_by_role("button", name="Request changes", exact=True).press("Enter")
                expect(reviewer_issue.get_by_text("The result is unknown", exact=False)).to_be_visible()
                reload_issue = reviewer_issue.page.get_by_role("button", name="Reload issue", exact=True)
                expect(reload_issue).to_be_visible()
                reviewer_issue.page.once("dialog", lambda prompt: prompt.dismiss())
                reload_issue.press("Enter")
                expect(note).to_have_value(review_note)
                expect(reload_issue).to_be_focused()
                reviewer_issue.page.once("dialog", lambda prompt: prompt.accept())
                reload_issue.press("Enter")
                expect(reviewer_issue.get_by_role("heading", name="Independent review")).to_be_visible()
                expect(reviewer_issue.get_by_role("heading", name="Independent review")).to_be_focused()
                assert received == [200]
                issued = cli("worker", "issue_get", key=issue_key)["issue"]
                assert issued["review"]["submission_id"] == first["id"] and issued["review"]["note"] == review_note
                worker_issue = open_issue(worker, origin, "worker", first["id"])
                expect(worker_issue.get_by_role("heading", name="Independent review")).to_be_visible()
                # Keep one observer on a linked artifact while a separate
                # browser writes a status change with another unsaved form.
                observer_issue = open_issue(reviewer, origin, "reviewer", first["id"])
                artifact_link = observer_issue.get_by_role("link", name="Open artifact:", exact=False)
                artifact_link.focus()
                expect(artifact_link).to_be_focused()

                comment = worker_issue.get_by_label("Comment", exact=True)
                comment.fill("Unsaved draft")
                status = worker_issue.get_by_role("button", name="Update status")
                worker_issue.get_by_label("Move to", exact=True).select_option("in_progress")
                transitions = []

                def record_transition(route):
                    transitions.append(route.request.method)
                    if len(transitions) == 1:
                        route.abort()
                    else:
                        route.continue_()

                worker_issue.page.route("**/api/commands", record_transition)
                status.press("Enter")
                expect(worker_issue.get_by_text("The result is unknown", exact=False)).to_be_visible()
                expect(status).not_to_have_attribute("aria-disabled", "true")
                expect(status).to_be_focused()
                worker_issue.page.keyboard.press("Enter")
                expect(status).to_have_attribute("aria-disabled", "true")
                expect(worker_issue.get_by_text("Issue status updated.")).to_be_visible()
                # Enter must no longer submit the accepted, stale revision.
                worker_issue.page.keyboard.press("Enter")
                # The separate browser observes the committed update over the live
                # event stream, without navigating or submitting a local command.
                expect(observer_issue.get_by_role("heading", name="Earlier submission", exact=True)).to_be_focused()
                assert transitions == ["POST", "POST"], transitions
                expect(comment).to_have_value("Unsaved draft")
                expect(worker_issue.get_by_text("Issue status updated.")).to_be_visible()
                worker_issue.page.unroute("**/api/commands", record_transition)
                # The status receipt can arrive before the readback finishes.
                # A keyboard press on a disabled reload button has no effect.
                worker_reload = worker_issue.page.get_by_role("button", name="Reload issue", exact=True)
                expect(worker_reload).to_be_enabled()
                worker_issue.page.once("dialog", lambda prompt: prompt.accept())
                worker_reload.press("Enter")
                expect(worker_issue.get_by_role("heading", name="Earlier submission", exact=True)).to_be_focused()
                expect(worker_issue.get_by_text("Current issue status: In progress.", exact=True)).to_be_visible()
                assert first["id"] in worker_issue.page.url
                worker_issue.get_by_role("button", name="View current issue").click()
                expect(worker_issue.get_by_role("heading", name="Independent review")).to_have_count(0)
                expect(worker_issue.get_by_role("heading", name="Submitted evidence")).to_have_count(0)
                past_history(worker_issue)
                submit(worker_issue, "Updated count", "fixture:loading-bay")
                current_issue = cli("worker", "issue_get", key=issue_key)["issue"]
                current = current_issue["submission"]
                reviewer_issue = open_issue(reviewer, origin, "reviewer", current["id"])
                comparison = reviewer_issue.locator("#submission-comparison")
                expect(reviewer_issue.locator("#linked-submission")).to_contain_text(current["id"])
                comparison.get_by_text("Compare submissions", exact=True).press("Enter")
                expect(comparison.get_by_label("Earlier submission")).to_have_value(first["id"])
                earlier = comparison.locator('[data-comparison-side="earlier"]')
                latest = comparison.locator('[data-comparison-side="current"]')
                expect(earlier.get_by_text(first["id"], exact=True)).to_be_visible()
                expect(earlier.get_by_text("https://example.invalid/pantry-sheet", exact=True)).to_be_visible()
                expect(earlier.get_by_text("Count the <loading bay> as well.", exact=False)).to_be_visible()
                expect(latest.get_by_text(current["id"], exact=True)).to_be_visible()
                expect(latest.get_by_text("fixture:loading-bay", exact=True)).to_be_visible()
                expect(latest.get_by_text("No independent review was recorded for this submission.")).to_be_visible()
                assert cli("worker", "issue_get", key=issue_key)["issue"] == current_issue
                approved_note = "Approved the updated inventory."
                reviewer_issue.get_by_label("Review note").fill(approved_note)
                attempts = []

                def interrupt_review(route):
                    response = route.fetch()
                    attempts.append(response.status)
                    if len(attempts) == 1:
                        route.abort()
                    else:
                        route.fulfill(response=response)

                reviewer_issue.page.route("**/api/commands", interrupt_review)
                approval = reviewer_issue.get_by_role("button", name="Approve", exact=True)
                approval.press("Enter")
                expect(reviewer_issue.get_by_text("The result is unknown", exact=False)).to_be_visible()
                expect(approval).to_be_focused()
                expect(reviewer_issue.get_by_label("Review note")).to_have_value(approved_note)
                assert cli("worker", "issue_get", key=issue_key)["issue"]["review"]["submission_id"] == current["id"]
                reviewer_issue.page.keyboard.press("Enter")
                expect(reviewer_issue.get_by_role("heading", name="Independent review")).to_be_visible()
                expect(reviewer_issue.get_by_role("heading", name="Independent review")).to_be_focused()
                expect(latest.get_by_text(approved_note, exact=False)).to_be_visible()
                expect(earlier.get_by_text("Count the <loading bay> as well.", exact=False)).to_be_visible()
                reviewer_issue.page.unroute("**/api/commands", interrupt_review)
                assert attempts == [200, 200]
                events = cli("worker", "events", key=issue_key, limit=100)
                assert sum(event["action"] == "review_recorded"
                           and event["data"]["review"]["submission_id"] == current["id"] for event in events) == 1
                change_state(reviewer_issue, "done")
                decision = reviewer_issue.get_by_role("heading", name="Independent review")
                expect(decision).to_be_focused()
                expect(decision).to_have_accessible_description("Current issue status: Done")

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

                artifact_issue = cli("reviewer", "issue_create", project="QA", kind="task",
                                     title="Check the manifest identity", assignee="worker")
                artifact_key = artifact_issue["key"]
                for state in ("ready", "in_progress"):
                    artifact_issue = cli("worker", "issue_transition", key=artifact_key,
                                         expected_revision=artifact_issue["revision"], state=state)
                files = [{"path": "inventory.csv", "sha256": "a" * 64},
                         {"path": "locations.txt", "sha256": "b" * 64}]

                def submit_manifest(issue, entries):
                    return cli("worker", "issue_submit", key=artifact_key, expected_revision=issue["revision"],
                               summary="Inventory manifest", evidence=[{"reference": "fixture:count", "summary": "Count"}],
                               artifact={"version": 1, "files": entries})

                first_manifest = submit_manifest(artifact_issue, files)
                ready = cli("worker", "issue_transition", key=artifact_key,
                            expected_revision=first_manifest["revision"], state="in_progress")
                reversed_manifest = submit_manifest(ready, list(reversed(files)))
                artifact_view = open_issue(worker, origin, "worker", reversed_manifest["submission"]["id"], artifact_key)
                artifact_view.get_by_text("Compare submissions", exact=True).press("Enter")
                identity = artifact_view.locator(".comparison-row").filter(has_text="Worker-reported artifact identity")
                expect(identity.locator('[data-comparison-side="earlier"]')).to_contain_text("inventory.csv")
                expect(identity.locator('[data-comparison-side="current"]')).to_contain_text("inventory.csv")
                expect(identity.get_by_text("Changed", exact=True)).to_have_count(0)
            browser.close()
