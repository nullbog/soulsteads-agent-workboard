"""Run a real named Board Operator browser journey against disposable Workboard data."""
import argparse
import json
import os
from pathlib import Path
import queue
import subprocess
import tempfile
import threading

from playwright.sync_api import expect, sync_playwright


def validate(binary, chromium):
    admin = "Local synthetic owner phrase"
    writer = "Local synthetic writer phrase"
    viewer = "Local synthetic viewer phrase"
    env = {key: value for key, value in os.environ.items() if key not in (
        "WORKBOARD_API_KEY", "WORKBOARD_ACTIVITY_ADMIN_KEY_SHA256", "WORKBOARD_DASHBOARD_VIEWER_KEY_SHA256",
    )}
    env["WORKBOARD_ENABLE_PRIVATE_PROJECTS"] = "1"
    with tempfile.TemporaryDirectory(prefix="wbop-") as temp:
        root = Path(temp).resolve()
        accounts = root / "humans"
        accounts.mkdir(mode=0o700)
        args = [str(binary.resolve()), "--db", str(root / "board"), "--human-auth-dir", str(accounts)]

        def cli(words, data):
            result = subprocess.run(args + words, input=data, env=env, text=True,
                                    capture_output=True, timeout=15)
            assert result.returncode == 0, result.stderr
            return json.loads(result.stdout)["result"]

        def run(command, token=None):
            return cli((["--api-key", token] if token else []) + ["run"], json.dumps(command))

        run({"op": "agent_register", "id": "agent", "name": "Default agent"})
        run({"op": "agent_register", "id": "planner", "name": "Same-named worker"})
        run({"op": "project_create", "key": "QA", "name": "Public QA"})
        key = run({"op": "api_key_create", "agent": "agent", "label": "Private owner fixture"})["api_key"]
        project = run({"op": "project_create_private", "name": "Restricted browser fixture"}, key)["key"]
        issue = run({"op": "issue_create", "project": project, "kind": "task", "title": "Private browser work"}, key)["key"]
        cli(["accounts", "bootstrap", "owner"], admin + "\n")
        cli(["accounts", "--as", "owner", "create", "planner", "board-operator"], f"{admin}\n{writer}\n")
        cli(["accounts", "--as", "owner", "create", "viewer", "board-viewer"], f"{admin}\n{viewer}\n")
        process = subprocess.Popen(args + ["web", "--listen", "127.0.0.1:0", "--human-dev-allow-http-loopback"],
                                   stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True, env=env)
        stderr = process.stderr
        assert stderr is not None
        lines = queue.Queue()
        watcher = threading.Thread(target=lambda: lines.put(stderr.readline()), daemon=True)
        watcher.start()
        try:
            line = lines.get(timeout=15)
            assert "http://127.0.0.1:" in line, line
            origin = "http://" + line.split("http://", 1)[1].split()[0]
            route = f"project={project}&issue={issue}"
            bookmark = f"{origin}/?{route}"

            def login(page, username, password):
                form = page.locator("#human-login")
                form.get_by_label("Username", exact=True).fill(username)
                form.get_by_label("Password", exact=True).fill(password)
                form.get_by_role("button", name="Sign in", exact=True).click()

            with sync_playwright() as p, p.chromium.launch(executable_path=chromium, chromium_sandbox=True) as browser:
                with browser.new_context() as context:
                    page = context.new_page()
                    errors = []
                    # Drain competing reads before releasing the command denial.
                    page.add_init_script("""(() => {
                        const fetch = window.fetch.bind(window);
                        window.pendingFixtureReads = 0;
                        window.freezeFixtureReads = false;
                        window.fetch = async (url, options) => {
                            const path = new URL(url, location.href).pathname;
                            if (!path.startsWith('/api/') || (options?.method || 'GET') !== 'GET') {
                                return fetch(url, options);
                            }
                            if (window.freezeFixtureReads) throw new TypeError('Fixture read paused');
                            window.pendingFixtureReads++;
                            try { return await fetch(url, options); }
                            finally { window.pendingFixtureReads--; }
                        };
                    })()""")
                    page.on("pageerror", lambda error: errors.append(str(error)))
                    requests = []
                    page.on("request", lambda request: requests.append(request))
                    page.goto(bookmark + "&return=https%3A%2F%2Felsewhere.invalid%2F&search=ignored-fixture")
                    page.get_by_role("link", name="Sign in with a local account").click()
                    sign_in_url = page.url
                    expect(page.get_by_text("Private browser work", exact=True)).to_have_count(0)
                    login(page, "planner", writer)
                    expect(page.locator("#observer-mode")).to_have_text("Signed in as planner · Board Operator")
                    expect(page.locator("#issue-dialog").get_by_role("heading", name="Private browser work", exact=True)).to_be_visible()
                    expect(page.locator("#detail-key")).to_have_text(f"{project} / {issue}")
                    assert sign_in_url == f"{origin}/human#{route}", sign_in_url
                    expect(page).to_have_url(bookmark)
                    documents = [request.url.split("#", 1)[0] for request in requests if request.is_navigation_request()]
                    assert documents[1:] == [origin + "/human", origin + "/"], documents
                    for request in requests:
                        if request.url.startswith(origin + "/api/human/"):
                            assert "?" not in request.url
                            assert project not in (request.post_data or "") and issue not in (request.post_data or "")
                            assert not request.headers.get("referer")
                    print("Chromium: private bookmark survived sign-in, reopened the exact issue, and was not sent to the sign-in endpoints", flush=True)
                    card = page.get_by_role("button", name=f"{issue}: Private browser work")
                    text = "Private note from the named browser operator"
                    page.get_by_role("textbox", name="Comment").fill(text)
                    with page.expect_response(lambda reply: reply.url == origin + "/api/human/commands") as pending:
                        page.get_by_role("button", name="Add comment").click()
                    reply = pending.value
                    assert reply.ok, reply.text()
                    assert reply.json()["actor"] == "human:planner"
                    assert reply.request.headers.get("authorization") is None
                    assert "x-workboard-session-binding" in reply.request.headers
                    assert page.evaluate("sessionStorage.getItem('workboard-key')") is None
                    assert "workboard-human" not in page.evaluate("document.cookie")
                    expect(page.locator("#issue-comments").get_by_text(text, exact=True)).to_be_visible()
                    events = run({"op": "events", "key": issue}, key)
                    notes = [event for event in events if event["action"] == "comment_added"]
                    assert len(notes) == 1 and notes[0]["actor"] == "human:planner" and notes[0]["data"]["body"] == text
                    page.reload()
                    expect(page.locator("#issue-comments").get_by_text(text, exact=True)).to_be_visible()
                    assert not errors, errors
                    print("Chromium: restricted comment persisted as human:planner after reload and fresh CLI readback", flush=True)
                    page.keyboard.press("Escape")
                    page.get_by_role("button", name="Projects & sprints").click()
                    private_form = page.get_by_role("form", name="New private project")
                    expect(private_form).to_be_visible()
                    private_form.get_by_label("Project name", exact=True).fill("Operator's new private project")
                    private_form.get_by_label("Owner agent").select_option("agent")
                    with page.expect_response(lambda reply: reply.url == origin + "/api/human/commands") as creation:
                        private_form.get_by_role("button", name="Create private project").click()
                    assert creation.value.ok, creation.value.text()
                    created = creation.value.json()
                    expect(page.locator("#project")).to_have_value(created["key"])
                    assert created["owner"] == "agent"
                    members = page.get_by_role("form", name="Private project access")
                    expect(members).to_be_visible()
                    expect(members.get_by_text("No additional members")).to_be_visible()
                    endpoint = origin + "/api/human/commands"
                    grant_keys = []

                    def lose_grant_reply(route):
                        grant_keys.append(route.request.headers["idempotency-key"])
                        accepted = route.fetch()
                        assert accepted.ok, accepted.text()
                        route.abort("connectionfailed")

                    page.route(endpoint, lose_grant_reply, times=1)
                    members.get_by_label("Member agent").select_option("planner")
                    page.once("dialog", lambda dialog: dialog.accept())
                    members.get_by_role("button", name="Grant access").click()
                    expect(members.get_by_text("Members: planner", exact=True)).to_be_visible()
                    for action in ("Revoke access", "Grant access"):
                        members.get_by_label("Member agent").select_option("planner")
                        page.once("dialog", lambda dialog: dialog.accept())
                        with page.expect_response(lambda reply: reply.url == endpoint) as granting:
                            members.get_by_role("button", name=action).click()
                        assert granting.value.ok, granting.value.text()
                        if action == "Revoke access":
                            expect(members.get_by_text("No additional members")).to_be_visible()
                    assert granting.value.ok, granting.value.text()
                    assert granting.value.request.headers["idempotency-key"] not in grant_keys
                    assert granting.value.headers.get("idempotent-replayed") is None
                    expect(members.get_by_text("Members: planner", exact=True)).to_be_visible()
                    assert any(record["key"] == created["key"] for record in run({"op": "project_list"}, key))
                    assert not errors, errors
                    print("Chromium: private creation and membership controls persisted the named action", flush=True)
                    page.get_by_role("button", name="Issue board").click()
                    expect(page.locator("#private-project-owner")).to_be_empty()
                    expect(page.locator("#private-project-members")).to_be_empty()
                    expect(members.locator('select[name="agent"] option[value="planner"]')).to_have_count(0)
                    page.locator("#project").select_option(project)
                    card.click()
                    page.get_by_role("textbox", name="Comment").fill("Must not be saved after revocation")
                    held = []

                    def hold_command(route):
                        held.append(route)
                        page.evaluate("() => { window.operatorCommandHeld = true; }")

                    page.route(endpoint, hold_command, times=1)
                    page.get_by_role("button", name="Add comment").click()
                    page.wait_for_function("() => window.operatorCommandHeld")
                    page.keyboard.press("Escape")
                    page.evaluate("() => { window.freezeFixtureReads = true; }")
                    page.wait_for_function("() => window.pendingFixtureReads === 0")
                    page.locator("#project").select_option("QA")
                    expect(page.locator("#project")).to_have_value("QA")
                    cli(["accounts", "--as", "owner", "revoke-sessions", "planner"], admin + "\n")
                    denied = held[0].fetch()
                    assert denied.status == 401
                    expect(page.locator("#observer-mode")).to_have_text("Signed in as planner · Board Operator")
                    with page.expect_response(lambda reply: reply.url == endpoint) as revoked:
                        held[0].fulfill(response=denied)
                    assert revoked.value.status == 401
                    expect(page.get_by_role("link", name="Sign in with a local account")).to_be_visible()
                    expect(page.locator("#private-project-owner")).to_be_empty()
                    expect(page.locator("#private-project-members")).to_be_empty()
                    expect(members.locator('select[name="agent"] option[value="planner"]')).to_have_count(0)
                    assert run({"op": "events", "key": issue}, key) == events
                    print("Chromium: a write already submitted by a revoked tab returned 401 and appended no event", flush=True)
                with browser.new_context(viewport={"width": 390, "height": 844}) as context:
                    page = context.new_page()
                    page.goto(bookmark)
                    page.get_by_role("link", name="Sign in with a local account").click()
                    with page.expect_response(lambda reply: reply.url == f"{origin}/api/overview?project={project}") as scoped:
                        login(page, "viewer", viewer)
                    assert scoped.value.status == 404
                    expect(page.locator("#project-link-recovery")).to_be_visible()
                    expect(page.locator("#observer-mode")).to_have_text("Signed in as viewer")
                    expect(page.locator("#project")).to_have_value("QA")
                    assert project not in page.locator("#project option").evaluate_all("options => options.map(option => option.value)")
                    expect(page.locator("#issue-dialog")).to_be_hidden()
                    expect(page.get_by_text("Private browser work", exact=True)).to_have_count(0)
                    expect(page.get_by_role("button", name="New issue")).to_be_hidden()
                    print("Chromium: the same private bookmark returned 404 for an ordinary viewer; no private UI or edit controls", flush=True)
                with browser.new_context() as context:
                    page = context.new_page()
                    escaped = []

                    def loopback_only(request_route):
                        if request_route.request.url.startswith(origin + "/"):
                            request_route.continue_()
                        else:
                            escaped.append(request_route.request.url)
                            request_route.abort()

                    page.route("**/*", loopback_only)
                    page.goto(f"{origin}/human?{route}#//elsewhere.invalid/?project=%2Fsecret&issue={issue}%0A&return=%2F%2Felsewhere.invalid")
                    with page.expect_navigation() as returned:
                        login(page, "viewer", viewer)
                    assert returned.value.url == origin + "/", returned.value.url
                    expect(page).to_have_url(origin + "/?project=QA")
                    expect(page.locator("#issue-dialog")).to_be_hidden()
                    assert not escaped, escaped
                    print("Chromium: sign-in ignored a query destination and malformed/foreign fragment", flush=True)
        finally:
            process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=5)
            watcher.join(timeout=5)
            stderr.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--chromium", required=True)
    args = parser.parse_args()
    validate(args.binary, args.chromium)