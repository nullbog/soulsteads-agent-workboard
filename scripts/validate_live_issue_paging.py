"""Verify a real earlier page survives an intervening live issue refresh."""
import hashlib
import json
import os
import secrets
from pathlib import Path
import subprocess
import tempfile

from playwright.sync_api import expect, sync_playwright


def validate_live_issue_paging(binary, chromium=None, asset=None, baseline=False):
    with tempfile.TemporaryDirectory(prefix="workboard-live-issue-paging-") as folder:
        db = str(Path(folder) / "fixture.sqlite3")

        def cli(op, **fields):
            result = subprocess.run(
                [str(binary), "--db", db, "--actor", "writer", "run", json.dumps({"op": op, **fields})],
                text=True, capture_output=True, check=True,
            )
            return json.loads(result.stdout)["result"]

        cli("agent_register", id="writer", name="Fixture writer")
        cli("project_create", key="QA", name="Issue paging")
        credential = "wbv_" + secrets.token_hex(32)
        env = {**os.environ, "WORKBOARD_DASHBOARD_VIEWER_KEY_SHA256":
               hashlib.sha256(credential.encode()).hexdigest()}
        items = {}
        for kind in ("comments", "events"):
            item = cli("issue_create", project="QA", kind="task", title=f"Earlier {kind}")
            items[kind] = item["key"]
            for note in range(1, 106):
                cli("comment_add", key=item["key"], body=f"{kind} fixture handoff {note:03}")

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
                    for kind, key in items.items():
                        with browser.new_context(viewport={"width": 390, "height": 844}) as context:
                            page = context.new_page()
                            page.set_default_timeout(6000)
                            held = []
                            requests = []
                            writes = []
                            endpoint = f"/api/issues/{key}/{kind}?before="

                            def record(request):
                                if request.method == "POST" and request.url.endswith("/api/commands"):
                                    writes.append(request)

                            def earlier(route):
                                response = route.fetch()
                                assert response.ok
                                requests.append(route.request.url)
                                if not held:
                                    held.append((route, response))
                                else:
                                    route.fulfill(response=response)

                            page.on("request", record)
                            page.route(f"**{endpoint}*", earlier)
                            if asset:
                                def substitute(route):
                                    original = route.fetch()
                                    assert original.ok
                                    route.fulfill(response=original, body=asset)
                                page.route("**/app.js", substitute)
                            page.goto(origin + f"/?project=QA&issue={key}")
                            page.get_by_label("Workboard key", exact=True).fill(credential)
                            page.get_by_role("button", name="Connect to workboard").click()
                            dialog = page.locator("#issue-dialog")
                            rows = dialog.locator("#issue-comments article" if kind == "comments" else "#issue-events article")
                            button = dialog.get_by_role("button", name="Load earlier comments" if kind == "comments" else "Load earlier history")
                            expect(rows).to_have_count(100)
                            button.click()
                            for _ in range(100):
                                if held:
                                    break
                                page.wait_for_timeout(20)
                            assert len(held) == 1 and held[0][1].json()["items"]
                            if kind == "comments":
                                issue = cli("issue_get", key=key)["issue"]
                                cli("issue_update", key=key, expected_revision=issue["revision"], title="Edited by another client")
                                expect(dialog.get_by_role("heading", name="Edited by another client")).to_be_visible(timeout=15000)
                            else:
                                cli("comment_add", key=key, body="Newest event while earlier page is held")
                                expect(dialog.locator("#issue-events").get_by_text(
                                    "Newest event while earlier page is held", exact=True)).to_be_visible(timeout=15000)
                            if not baseline:
                                expect(button).to_be_disabled()
                            route, response = held[0]
                            with page.expect_response(lambda received: endpoint in received.url and received.ok):
                                route.fulfill(response=response)
                            if baseline:
                                expect(button).to_be_enabled()
                                assert rows.get_by_text(f"{kind} fixture handoff 001", exact=True).count() == 0
                                button.click()
                            stored = cli("comment_list" if kind == "comments" else "events", key=key, limit=200)
                            expect(rows).to_have_count(len(stored))
                            expect(button).to_have_count(0)
                            cli("comment_add", key=key, body="One follow-up after the complete list was loaded")
                            stored = cli("comment_list" if kind == "comments" else "events", key=key, limit=200)
                            expect(rows).to_have_count(len(stored), timeout=15000)
                            expect(button).to_have_count(0)
                            if kind == "comments":
                                assert rows.locator(".prose").all_text_contents() == [
                                    row["body"] for row in reversed(stored)
                                ]
                            else:
                                ids = rows.locator(".event-meta > span").filter(has_text="Event #").all_text_contents()
                                assert ids == [f"Event #{row['id']}" for row in reversed(stored)]
                            assert len(requests) == (2 if baseline else 1)
                            assert not writes
                            print(f"{kind}: all {len(stored)} stored rows in order; earlier reads={len(requests)}")
                    browser.close()
            finally:
                server.terminate()
                server.wait(timeout=10)
