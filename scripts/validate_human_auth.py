"""Exercise native human sign-in against a disposable Workboard listener."""
import json
import os
from pathlib import Path
import queue
import subprocess
import tempfile
import threading

from playwright.sync_api import expect, sync_playwright


def validate_human_auth(binary, chromium):
    admin = "Synthetic operator phrase"
    viewer = "Synthetic viewer phrase"
    observer = "Synthetic observer phrase"
    env = {key: value for key, value in os.environ.items() if key != "WORKBOARD_API_KEY"}
    with tempfile.TemporaryDirectory(prefix="human-web-") as temp:
        root = Path(temp).resolve()
        accounts = root / "humans"
        accounts.mkdir(mode=0o700)
        args = [str(binary), "--db", str(root / "board.sqlite3"), "--human-auth-dir", str(accounts)]

        def cli(words, data):
            return json.loads(subprocess.run(args + words, input=data, env=env, text=True,
                                             capture_output=True, check=True, timeout=15).stdout)

        cli(["accounts", "bootstrap", "operator"], admin + "\n")
        for name, role, password in [("reader", "board-viewer", viewer), ("observer", "activity-reader", observer)]:
            cli(["accounts", "--as", "operator", "create", name, role], f"{admin}\n{password}\n")
        for command in [
            {"op": "agent_register", "id": "agent", "name": "QA agent"},
            {"op": "project_create", "key": "QA", "name": "QA Project"},
            {"op": "issue_create", "project": "QA", "kind": "task", "title": "Dedicated browser fixture", "description": "not activity metadata"},
        ]:
            cli(["run"], json.dumps(command))

        process = subprocess.Popen(args + ["web", "--listen", "127.0.0.1:0", "--human-dev-allow-http-loopback"],
                                   stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True, env=env)
        lines = queue.Queue()
        watcher = threading.Thread(target=lambda: lines.put(process.stderr.readline()), daemon=True)
        watcher.start()
        try:
            line = lines.get(timeout=15)
            assert "http://127.0.0.1:" in line, line
            origin = "http://" + line.split("http://", 1)[1].split()[0]
            with sync_playwright() as p:
                with p.chromium.launch(executable_path=chromium, chromium_sandbox=True) as browser:
                    with browser.new_context() as context:
                        stale = context.new_page()
                        fresh = context.new_page()
                        for page in (stale, fresh):
                            page.goto(origin + "/human")
                            expect(page.locator("#human-login").get_by_label("Username", exact=True)).to_be_visible()
                        for page in (stale, fresh):
                            page.locator("#human-login").get_by_label("Username", exact=True).fill("reader")
                            page.locator("#human-login").get_by_label("Password", exact=True).fill(viewer)
                            page.get_by_role("button", name="Sign in", exact=True).click()
                            expect(page.get_by_role("button", name="QA-1: Dedicated browser fixture")).to_be_visible()
                        with stale.expect_response(lambda reply: reply.url == origin + "/api/session") as denied:
                            stale.reload()
                        assert denied.value.status == 401
                        expect(stale.get_by_role("link", name="Sign in with a local account")).to_be_visible(timeout=3000)
                        expect(stale.get_by_role("button", name="QA-1: Dedicated browser fixture")).to_have_count(0)
                        fresh.reload()
                        expect(fresh.get_by_role("button", name="QA-1: Dedicated browser fixture")).to_be_visible()

                    with browser.new_context() as context:
                        stale = context.new_page()
                        fresh = context.new_page()
                        # Hold stale-tab polling so the actual logout request tests
                        # the stale binding before background revalidation retires it.
                        stale.add_init_script("""window.setInterval = () => 0;
                            document.addEventListener('visibilitychange', e => e.stopImmediatePropagation(), true);""")
                        for page in (stale, fresh):
                            page.goto(origin + "/human")
                            expect(page.locator("#human-login").get_by_label("Username", exact=True)).to_be_visible()
                        for page in (stale, fresh):
                            page.locator("#human-login").get_by_label("Username", exact=True).fill("operator")
                            page.locator("#human-login").get_by_label("Password", exact=True).fill(admin)
                            page.get_by_role("button", name="Sign in", exact=True).click()
                            expect(page.get_by_text("reader · board viewer · enabled", exact=True)).to_be_visible()
                        with stale.expect_response(lambda reply: reply.url == origin + "/api/human/logout") as denied:
                            stale.get_by_role("button", name="Sign out").click()
                        assert denied.value.status == 401
                        assert denied.value.header_value("set-cookie") is None
                        expect(stale.get_by_text("reader · board viewer · enabled", exact=True)).to_have_count(0)
                        expect(stale.locator("#human-login").get_by_label("Username", exact=True)).to_be_visible()
                        fresh.reload()
                        expect(fresh.get_by_text("reader · board viewer · enabled", exact=True)).to_be_visible()
                        held = []
                        logout_url = origin + "/api/human/logout"

                        def delay_logout(route):
                            held.append((route, route.fetch(max_redirects=0)))

                        fresh.route(logout_url, delay_logout)
                        fresh.get_by_role("button", name="Sign out").click()
                        for _ in range(100):
                            if held:
                                break
                            fresh.wait_for_timeout(20)
                        assert len(held) == 1
                        route, response = held[0]
                        try:
                            assert response.status == 204
                            stale.locator("#human-login").get_by_label("Username", exact=True).fill("operator")
                            stale.locator("#human-login").get_by_label("Password", exact=True).fill(admin)
                            stale.get_by_role("button", name="Sign in", exact=True).click()
                            expect(stale.get_by_text("reader · board viewer · enabled", exact=True)).to_be_visible()
                        finally:
                            route.fulfill(response=response)
                        expect(fresh.locator("#human-login").get_by_label("Username", exact=True)).to_be_visible()
                        stale.reload()
                        expect(stale.get_by_text("reader · board viewer · enabled", exact=True)).to_be_visible()

                    for width in (1280, 390):
                        with browser.new_context(viewport={"width": width, "height": 844}) as context:
                            page = context.new_page()
                            errors, requests = [], []
                            page.on("pageerror", lambda error: errors.append(str(error)))
                            page.on("request", lambda request: requests.append((request.method, request.url)))
                            page.goto(origin)
                            page.get_by_role("link", name="Sign in with a local account").click(timeout=3000)
                            username = page.locator("#human-login").get_by_label("Username", exact=True)
                            password = page.locator("#human-login").get_by_label("Password", exact=True)
                            expect(username).to_have_attribute("autocomplete", "username")
                            expect(password).to_have_attribute("autocomplete", "current-password")
                            expect(password).to_have_attribute("type", "password")
                            assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")
                            username.fill("reader")
                            if width == 1280:
                                password.fill("Invalid synthetic phrase")
                                password.press("Enter")
                                expect(page.get_by_role("alert")).to_contain_text("Invalid username or password")
                                expect(password).to_have_value("")
                            password.fill(viewer)
                            page.get_by_role("button", name="Sign in", exact=True).click()
                            card = page.get_by_role("button", name="QA-1: Dedicated browser fixture")
                            expect(card).to_be_visible()
                            expect(page.get_by_role("button", name="New issue")).to_be_hidden()
                            expect(page.locator("#observer-mode")).to_have_text("Signed in as reader")
                            # Recent Chromium excludes Secure cookies from HTTP-URL
                            # filtering even on its trusted loopback transport. Inspect
                            # the otherwise isolated context and assert exact scope.
                            cookies = context.cookies()
                            assert len(cookies) == 1
                            cookie = cookies[0]
                            assert cookie["domain"] == "127.0.0.1" and cookie["path"] == "/"
                            assert (cookie["name"], cookie["httpOnly"], cookie["secure"], cookie["sameSite"]) == (
                                "__Host-workboard-human", True, True, "Strict")
                            assert "workboard-human" not in page.evaluate("document.cookie")
                            assert page.evaluate("sessionStorage.getItem('workboard-key')") is None
                            page.reload()
                            expect(card).to_be_visible()
                            card.click()
                            expect(page.get_by_text("not activity metadata", exact=True)).to_be_visible()
                            page.keyboard.press("Escape")
                            binding = page.evaluate("sessionStorage.getItem('workboard-human-binding')")
                            page.get_by_role("button", name="Sign out").click()
                            expect(page.locator("#human-login").get_by_label("Username", exact=True)).to_be_visible()
                            assert binding
                            assert page.evaluate("(binding) => fetch('/api/overview', {credentials:'same-origin', headers:{'X-Workboard-Session-Binding':binding}}).then(r=>r.status)", binding) == 401
                            assert not any(url.endswith(("/api/events/stream", "/api/commands")) for _, url in requests)
                            assert not errors, errors

                    for name, password, heading, shown in [
                        ("observer", observer, "Activity metadata", "issue_created"),
                        ("operator", admin, "Local accounts", "reader"),
                    ]:
                        with browser.new_context() as context:
                            page = context.new_page()
                            page.goto(origin + "/human")
                            page.locator("#human-login").get_by_label("Username", exact=True).fill(name)
                            page.locator("#human-login").get_by_label("Password", exact=True).fill(password)
                            page.get_by_role("button", name="Sign in", exact=True).click()
                            expect(page.get_by_role("heading", name=heading)).to_be_visible()
                            expect(page.get_by_text(shown, exact=False).first).to_be_visible()
                            expect(page.get_by_text("not activity metadata", exact=True)).to_have_count(0)
                            binding = page.evaluate("sessionStorage.getItem('workboard-human-binding')")
                            assert page.evaluate("(binding) => fetch('/api/overview', {credentials:'same-origin', headers:{'X-Workboard-Session-Binding':binding}}).then(r=>r.status)", binding) == 403
                            page.get_by_role("button", name="Sign out").click()
                            expect(page.locator("#human-login").get_by_label("Username", exact=True)).to_be_visible()
        finally:
            process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=5)
            watcher.join(timeout=5)
            process.stderr.close()
    print("Human sign-in: 6 Chromium scenarios passed (desktop/mobile viewer, activity reader, account administrator, stale reload, stale logout)")
