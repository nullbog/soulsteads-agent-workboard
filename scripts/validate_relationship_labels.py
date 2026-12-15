"""Check directional relationship labels with the real Workboard browser."""
import json
from pathlib import Path
import subprocess
import tempfile

from playwright.sync_api import expect, sync_playwright


def validate_relationship_labels(binary, chromium=None, asset=None, baseline=False):
    with tempfile.TemporaryDirectory(prefix="workboard-relationships-") as folder:
        db = str(Path(folder) / "fixture.sqlite3")

        def cli(op, **fields):
            result = subprocess.run(
                [str(binary), "--db", db, "--actor", "writer", "run", json.dumps({"op": op, **fields})],
                text=True, capture_output=True, check=True,
            )
            return json.loads(result.stdout)["result"]

        cli("agent_register", id="writer", name="Relationship fixture")
        cli("project_create", key="QA", name="Relationship labels")
        credential = cli("api_key_create", agent="writer", label="Relationship fixture")["api_key"]
        original, duplicate, blocker, related = [
            cli("issue_create", project="QA", kind="task", title=title)["key"]
            for title in ("Original report", "Duplicate report", "Incoming blocker", "Related report")
        ]
        with subprocess.Popen(
            [str(binary), "--db", db, "web", "--listen", "127.0.0.1:0"],
            text=True, stderr=subprocess.PIPE, stdout=subprocess.DEVNULL,
        ) as server:
            try:
                line = server.stderr.readline()
                assert "http://" in line, line
                origin = "http://" + line.split("http://", 1)[1].split()[0]
                with sync_playwright() as playwright:
                    browser = playwright.chromium.launch(executable_path=chromium)
                    with browser.new_context(viewport={"width": 390, "height": 844}) as context:
                        page = context.new_page()
                        page.set_default_timeout(5000)
                        removals = []

                        def record(request):
                            if request.method == "POST" and request.url.endswith("/api/commands"):
                                command = request.post_data_json
                                if command["op"] == "link_remove":
                                    removals.append(command)

                        page.on("request", record)
                        if asset:
                            def substitute(route):
                                response = route.fetch()
                                assert response.ok
                                route.fulfill(response=response, body=asset)
                            page.route("**/app.js", substitute)
                        issue = page.locator("#issue-dialog")

                        def open_issue(key):
                            page.goto(origin + f"/?project=QA&issue={key}")
                            token = page.get_by_label("Workboard key", exact=True)
                            if token.is_visible():
                                token.fill(credential)
                                page.get_by_role("button", name="Connect to workboard").click()
                            expect(issue.get_by_role("heading", name="Management", exact=True)).to_be_visible()

                        def add_relation(other, kind):
                            issue.get_by_label("Other issue key").fill(other)
                            issue.get_by_label("Relationship", exact=True).select_option(kind)
                            issue.get_by_role("button", name="Add relationship").click()

                        def management_row(other, label):
                            remove = issue.get_by_role("button", name=f"Remove relationship with {other}")
                            expect(remove.locator("..")).to_contain_text(f"{label} {other}")
                            return remove

                        def linked_row(other, label):
                            links = issue.get_by_role("heading", name="Linked issues").locator("..")
                            row = links.locator(".relation").filter(has=page.get_by_role("button", name=other, exact=True))
                            expect(row).to_contain_text(label)

                        open_issue(duplicate)
                        add_relation(original, "duplicates")
                        linked_row(original, "Duplicates")
                        management_row(original, "Duplicates")
                        assert cli("issue_get", key=original)["links"] == [
                            {"source": duplicate, "target": original, "kind": "duplicates"}
                        ]
                        open_issue(original)
                        add_relation(blocker, "blocked_by")
                        linked_row(blocker, "Blocked by")
                        management_row(blocker, "Is blocked by")
                        add_relation(related, "relates_to")
                        linked_row(related, "Related to")
                        management_row(related, "Relates to")
                        linked_row(duplicate, "Duplicated by")
                        remove = management_row(duplicate, "Duplicates" if baseline else "Duplicated by")

                        page.once("dialog", lambda dialog: dialog.dismiss())
                        remove.click()
                        assert not removals
                        assert len(cli("issue_get", key=original)["links"]) == 3
                        page.once("dialog", lambda dialog: dialog.accept())
                        remove.click()
                        expect(remove).to_have_count(0)
                        assert removals == [{"op": "link_remove", "source": duplicate, "target": original,
                                             "kind": "duplicates"}]
                        remaining = cli("issue_get", key=original)["links"]
                        assert len(remaining) == 2
                        assert {link["kind"] for link in remaining} == {"blocks", "relates_to"}
                        print(f"Directional relationship controls and one precise removal; baseline={baseline}")
                    browser.close()
            finally:
                server.terminate()
                server.wait(timeout=10)
