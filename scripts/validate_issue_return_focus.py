"""Exercise issue-detail focus return after real board updates."""
import json
from pathlib import Path
import subprocess
import tempfile

from playwright.sync_api import expect, sync_playwright


def validate_issue_return_focus(binary, chromium=None, asset=None, baseline=False):
    with tempfile.TemporaryDirectory(prefix="workboard-return-focus-") as folder:
        db = str(Path(folder) / "fixture.sqlite3")

        def cli(op, **fields):
            result = subprocess.run(
                [str(binary), "--db", db, "--actor", "editor", "run", json.dumps({"op": op, **fields})],
                text=True, capture_output=True, check=True,
            )
            return json.loads(result.stdout)["result"]

        cli("agent_register", id="editor", name="Fixture editor")
        cli("agent_register", id="observer", name="Fixture observer")
        cli("project_create", key="QA", name="Focus fixture")
        tokens = {actor: cli("api_key_create", agent=actor, label="Focus fixture")["api_key"]
                  for actor in ("editor", "observer")}
        opener = cli("issue_create", project="QA", kind="task", title="Keep the originating card")
        key = opener["key"]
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
                    for width in (390, 1280):
                        with browser.new_context(viewport={"width": width, "height": 844}) as observer_context,                                 browser.new_context() as editor_context:
                            observer = observer_context.new_page()
                            editor = editor_context.new_page()
                            for role, page in (("observer", observer), ("editor", editor)):
                                page.set_default_timeout(8000)
                                if asset:
                                    def substitute(route):
                                        response = route.fetch()
                                        assert response.ok
                                        route.fulfill(response=response, body=asset)
                                    page.route("**/app.js", substitute)
                                page.goto(origin)
                                page.get_by_label("Workboard key", exact=True).fill(tokens[role])
                                page.get_by_role("button", name="Connect to workboard").click()
                            card = observer.locator(f'.issue-card[data-focus="{key}"]')
                            dialog = observer.locator("#issue-dialog")
                            card.press("Enter")
                            expect(dialog.get_by_role("heading", name="Keep the originating card")).to_be_visible()
                            observer.keyboard.press("Escape")
                            expect(dialog).not_to_be_visible()
                            observer.wait_for_function("() => !new URL(location.href).searchParams.has('issue')")
                            expect(card).to_be_focused()

                            card.press("Enter")
                            heading = dialog.get_by_role("heading", name="Keep the originating card")
                            expect(heading).to_be_visible()
                            old_card = card.element_handle()
                            old_heading = heading.element_handle()
                            editor.get_by_role("button", name="New issue").click()
                            create = editor.get_by_role("dialog", name="Create issue")
                            title = f"Separate editor issue {width}"
                            create.get_by_role("textbox", name="Title").fill(title)
                            create.get_by_role("button", name="Create issue", exact=True).click()
                            expect(create).not_to_be_visible()
                            observer.wait_for_function(
                                "(title) => [...document.querySelectorAll('.issue-card')].some(n => n.textContent.includes(title))",
                                arg=title, timeout=15000,
                            )
                            assert not old_card.evaluate("node => node.isConnected")
                            assert old_heading.evaluate("node => node.isConnected")
                            expect(dialog).to_be_visible()
                            observer.keyboard.press("Escape")
                            expect(dialog).not_to_be_visible()
                            observer.wait_for_function("() => !new URL(location.href).searchParams.has('issue')")
                            if baseline:
                                assert observer.evaluate("document.activeElement.tagName") == "BODY", observer.evaluate("document.activeElement.outerHTML.slice(0, 180)")
                            else:
                                expect(card).to_be_focused()

                            search = observer.get_by_role("searchbox", name="Search issues")
                            search.fill("Keep the originating card")
                            card.press("Enter")
                            expect(dialog).to_be_visible()
                            revision = cli("issue_get", key=key)["issue"]["revision"]
                            cli("issue_update", key=key, expected_revision=revision, title="No longer matches")
                            observer.wait_for_function("(key) => ![...document.querySelectorAll('.issue-card')].some(n => n.dataset.focus === key)", arg=key,
                                                       timeout=15000)
                            observer.keyboard.press("Escape")
                            expect(dialog).not_to_be_visible()
                            observer.wait_for_function("() => !new URL(location.href).searchParams.has('issue')")
                            if not baseline:
                                expect(search).to_be_focused()  # Filter empty: no board element remains.
                            revision = cli("issue_get", key=key)["issue"]["revision"]
                            cli("issue_update", key=key, expected_revision=revision, title="Keep the originating card")
                            search.focus()
                            expect(card).to_be_visible(timeout=15000)
                            expect(search).to_be_focused()  # No unrelated focus stealing.
                            print(f"{width}px: live replacement and missing-card focus checks, baseline={baseline}")
                    browser.close()
            finally:
                server.terminate()
                server.wait(timeout=10)
