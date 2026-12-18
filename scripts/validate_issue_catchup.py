"""Check disjoint live workboard windows with actual SQLite and Chromium."""
import hashlib
import json
import os
from pathlib import Path
import secrets
import subprocess
import tempfile

from playwright.sync_api import expect, sync_playwright


def validate_issue_catchup(binary, chromium=None, asset=None, baseline=False):
    with tempfile.TemporaryDirectory(prefix="workboard-detail-catchup-") as folder:
        db = str(Path(folder) / "fixture.sqlite3")

        def cli(op, **fields):
            result = subprocess.run(
                [str(binary), "--db", db, "--actor", "writer", "run", json.dumps({"op": op, **fields})],
                text=True, capture_output=True, check=True,
            )
            return json.loads(result.stdout)["result"]

        cli("agent_register", id="writer", name="Fixture writer")
        cli("project_create", key="QA", name="Catch-up fixture")
        credential = "wbv_" + secrets.token_hex(32)
        env = {**os.environ, "WORKBOARD_DASHBOARD_VIEWER_KEY_SHA256":
               hashlib.sha256(credential.encode()).hexdigest()}
        with subprocess.Popen(
            [str(binary), "--db", db, "web", "--listen", "127.0.0.1:0"],
            text=True, stderr=subprocess.PIPE, stdout=subprocess.DEVNULL, env=env,
        ) as server:
            try:
                line = server.stderr.readline()
                assert "http://" in line, line
                origin = "http://" + line.split("http://", 1)[1].split()[0]
                with sync_playwright() as playwright:
                    browser = playwright.chromium.launch(executable_path=chromium)
                    for count in (100, 101):
                        item = cli("issue_create", project="QA", kind="task", title=f"Catch up {count}")
                        key = item["key"]
                        cli("comment_add", key=key, body="An already visible handoff")
                        with browser.new_context(viewport={"width": 390 if count == 101 else 1280, "height": 844}) as context:
                            page = context.new_page()
                            page.set_default_timeout(6000)
                            held = []
                            reads = []
                            writes = []
                            hold = False

                            def record(request):
                                if request.method == "POST" and request.url.endswith("/api/commands"):
                                    writes.append(request)
                                if f"/api/issues/{key}/" in request.url and "?before=" in request.url:
                                    reads.append(request)

                            def detail_read(route):
                                if hold and not held:
                                    held.append(route)
                                else:
                                    route.continue_()

                            page.on("request", record)
                            page.route(f"{origin}/api/issues/{key}", detail_read)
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
                            comments = issue.locator("#issue-comments")
                            history = issue.locator("#issue-events")
                            expect(comments.get_by_text("An already visible handoff", exact=True)).to_be_visible()
                            heading = issue.get_by_role("heading", name=f"Catch up {count}")
                            close = issue.get_by_role("button", name="Close issue details")
                            close.focus()
                            hold = True
                            cli("comment_add", key=key, body="Incoming handoff 001")
                            for _ in range(500):
                                if held:
                                    break
                                page.wait_for_timeout(20)
                            assert len(held) == 1
                            for idx in range(2, count + 1):
                                cli("comment_add", key=key, body=f"Incoming handoff {idx:03}")
                            hold = False
                            held[0].continue_()
                            expect(comments.get_by_text(f"Incoming handoff {count:03}", exact=True)).to_be_visible(timeout=15000)
                            expect(close).to_be_focused()
                            expect(heading).to_be_visible()
                            expect(comments.get_by_text("An already visible handoff", exact=True)).to_be_visible()
                            if baseline:
                                expect(comments.get_by_role("button", name="Check for earlier updates")).to_have_count(0)
                                expect(comments.get_by_text("Incoming handoff 001", exact=True)).to_have_count(int(count == 100))
                                expect(history.get_by_text("Incoming handoff 001", exact=True)).to_have_count(int(count == 100))
                                expect(comments.get_by_role("button", name="Load earlier comments")).to_have_count(0)
                                expect(history.get_by_role("button", name="Load earlier history")).to_have_count(0)
                            else:
                                for listing in (comments, history):
                                    pending = listing.get_by_role("status").filter(has_text="Live updates may have skipped entries")
                                    expect(pending).to_be_visible()
                                    button = listing.get_by_role("button", name="Check for earlier updates")
                                    button.press("Enter")
                                    expect(pending).to_have_count(0)
                                    expect(listing).to_be_focused()
                                stored_comments = cli("comment_list", key=key, limit=200)
                                stored_events = cli("events", key=key, limit=200)
                                assert comments.locator(".comment .prose").all_text_contents() == [
                                    row["body"] for row in reversed(stored_comments)
                                ]
                                events = history.locator(".event-meta > span").filter(has_text="Event #").all_text_contents()
                                assert events == [f"Event #{row['id']}" for row in reversed(stored_events)]
                                assert len(reads) == 2
                            assert not writes
                            print(f"Catch-up {count} writes: baseline={baseline}, gap reads={len(reads)}")
                    if not baseline:
                        cli("agent_register", id="draft-owner", name="Fixture draft owner")
                        draft_key = cli("api_key_create", agent="draft-owner", label="Draft preservation fixture")["api_key"]
                        item = cli("issue_create", project="QA", kind="task", title="Preserve the draft")
                        draft_issue = item["key"]
                        with browser.new_context() as context:
                            page = context.new_page()
                            draft_writes = []
                            page.on("request", lambda request: draft_writes.append(request) if
                                    request.method == "POST" and request.url.endswith("/api/commands") else None)
                            if asset:
                                def substitute_draft(route):
                                    original = route.fetch()
                                    assert original.ok
                                    route.fulfill(response=original, body=asset)
                                page.route("**/app.js", substitute_draft)
                            page.goto(origin + f"/?project=QA&issue={draft_issue}")
                            page.get_by_label("Workboard key", exact=True).fill(draft_key)
                            page.get_by_role("button", name="Connect to workboard").click()
                            draft = page.get_by_role("textbox", name="Comment", exact=True)
                            draft.fill("Unsent draft while work arrives")
                            draft.focus()
                            cli("comment_add", key=draft_issue, body="An independent live comment")
                            expect(page.locator("#detail-stale")).to_be_visible(timeout=15000)
                            expect(draft).to_have_value("Unsent draft while work arrives")
                            expect(draft).to_be_focused()
                            assert not draft_writes
                    browser.close()
            finally:
                server.terminate()
                server.wait(timeout=10)
