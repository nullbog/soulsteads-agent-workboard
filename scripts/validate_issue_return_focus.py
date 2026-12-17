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


def validate_live_control_focus(binary, chromium=None, asset=None, baseline=False):
    """Keyboard controls retain their place across real peer writes."""
    with tempfile.TemporaryDirectory(prefix="workboard-control-focus-") as folder:
        db = str(Path(folder) / "fixture.sqlite3")

        def cli(op, actor="editor", **fields):
            result = subprocess.run(
                [str(binary), "--db", db, "--actor", actor, "run", json.dumps({"op": op, **fields})],
                text=True, capture_output=True, check=True,
            )
            return json.loads(result.stdout)["result"]

        cli("agent_register", id="editor", name="Fixture editor")
        cli("agent_register", id="peer", name="Fixture peer")
        token = cli("api_key_create", agent="editor", label="Focus fixture")["api_key"]
        cli("project_create", key="TEAM", name="Agents focus fixture")
        issue = cli("issue_create", project="TEAM", kind="task", title="Hold the issue link", assignee="editor")
        key = issue["key"]
        with subprocess.Popen(
            [str(binary), "--db", db, "web", "--listen", "127.0.0.1:0"],
            text=True, stderr=subprocess.PIPE, stdout=subprocess.DEVNULL,
        ) as server:
            try:
                line = server.stderr.readline()
                assert "http://" in line, line
                origin = "http://" + line.split("http://", 1)[1].split()[0]

                def settle_frame(page):
                    page.evaluate("() => new Promise(done => requestAnimationFrame(() => requestAnimationFrame(done)))")

                def peer_comment():
                    cli("comment_add", actor="peer", key=key, body="Refresh the live board.")

                with sync_playwright() as playwright:
                    browser = playwright.chromium.launch(executable_path=chromium)
                    for width, project in ((390, "NARROW"), (1280, "WIDE")):
                        cli("project_create", key=project, name=f"Create focus fixture {width}")
                        with browser.new_context(viewport={"width": width, "height": 844}) as context:
                            page = context.new_page()
                            page.set_default_timeout(10000)
                            if asset:
                                def substitute(route):
                                    response = route.fetch()
                                    assert response.ok
                                    route.fulfill(response=response, body=asset)
                                page.route("**/app.js", substitute)
                            page.goto(f"{origin}/?project=TEAM&view=agents")
                            page.get_by_label("Workboard key", exact=True).fill(token)
                            page.get_by_role("button", name="Connect to workboard").click()
                            link = page.get_by_role("button", name=f"{key} · Hold the issue link", exact=True)
                            link.focus()
                            expect(link).to_be_focused()
                            old = link.element_handle()
                            settle_frame(page)
                            expect(link).to_be_focused()
                            assert old.evaluate("node => node.isConnected")
                            peer_comment()
                            page.wait_for_function("node => !node.isConnected", arg=old)
                            if baseline:
                                assert page.evaluate("document.activeElement === document.body")
                            else:
                                expect(link).to_be_focused()

                            # A redraw is not a reason to move focus out of navigation.
                            agents = page.locator('[data-view="agents"]')
                            agents.focus()
                            old = link.element_handle()
                            peer_comment()
                            page.wait_for_function("node => !node.isConnected", arg=old)
                            expect(agents).to_be_focused()

                            # If an issue is no longer shown, the Agents control is a stable fallback.
                            link.focus()
                            old = link.element_handle()
                            revision = cli("issue_get", key=key)["issue"]["revision"]
                            cli("issue_assign", key=key, expected_revision=revision, assignee=None)
                            page.wait_for_function("node => !node.isConnected", arg=old)
                            expect(link).to_have_count(0)
                            if not baseline:
                                expect(agents).to_be_focused()
                            revision = cli("issue_get", key=key)["issue"]["revision"]
                            cli("issue_assign", key=key, expected_revision=revision, assignee="editor")

                            page.locator("#project").select_option(project)
                            page.locator('[data-view="board"]').click()
                            first = page.locator("#create-first-issue")
                            form = page.get_by_role("dialog", name="Create issue")
                            title = form.get_by_label("Title", exact=True)
                            first.press("Enter")
                            expect(title).to_be_focused()
                            page.keyboard.press("Escape")
                            expect(form).not_to_be_visible()
                            expect(first).to_be_focused()

                            first.press("Enter")
                            title.fill("This draft should be preserved when discard is declined")
                            old = first.element_handle()
                            cli("sprint_create", actor="peer", project=project, name="Peer sprint")
                            page.wait_for_function("node => !node.isConnected", arg=old)
                            page.once("dialog", lambda dialog: dialog.dismiss())
                            page.keyboard.press("Escape")
                            expect(title).to_have_value("This draft should be preserved when discard is declined")
                            page.once("dialog", lambda dialog: dialog.accept())
                            page.keyboard.press("Escape")
                            expect(form).not_to_be_visible()
                            settle_frame(page)
                            if baseline:
                                assert page.evaluate("document.activeElement === document.body")
                            else:
                                expect(first).to_be_focused()

                            # If a peer creates the first issue, focus the visible toolbar action.
                            first.press("Enter")
                            expect(title).to_be_focused()
                            cli("issue_create", actor="peer", project=project, kind="task", title="Peer first issue")
                            board_action = page.locator("#create-issue")
                            expect(first).to_have_count(0)
                            page.keyboard.press("Escape")
                            expect(form).not_to_be_visible()
                            expect(board_action).to_be_visible()
                            if not baseline:
                                expect(board_action).to_be_focused()
                            assert len(cli("issue_list", filter={"project": project})["items"]) == 1
                            print(f"{width}px: live Agents link and Create issue focus verified, baseline={baseline}")
                    browser.close()
            finally:
                server.terminate()
                server.wait(timeout=10)
