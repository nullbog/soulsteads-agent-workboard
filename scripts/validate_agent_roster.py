"""Exercise named Operator roster controls in Chromium on a disposable empty board."""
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
    admin = "Synthetic roster administrator phrase"
    operator = "Synthetic roster operator phrase"
    viewer = "Synthetic roster viewer phrase"
    env = {k: v for k, v in os.environ.items() if k not in (
        "WORKBOARD_API_KEY", "WORKBOARD_ACTIVITY_ADMIN_KEY_SHA256", "WORKBOARD_DASHBOARD_VIEWER_KEY_SHA256",
        "WORKBOARD_ENABLE_PRIVATE_PROJECTS",
    )}
    with tempfile.TemporaryDirectory(prefix="wb-roster-") as scratch:
        root = Path(scratch).resolve()
        accounts = root / "humans"
        accounts.mkdir(mode=0o700)
        args = [str(binary.resolve()), "--db", str(root / "board"), "--human-auth-dir", str(accounts)]

        def cli(words, data):
            result = subprocess.run(args + words, input=data, env=env, text=True, capture_output=True, timeout=15)
            assert result.returncode == 0, result.stderr
            return json.loads(result.stdout)["result"]

        def run(op, **fields):
            return cli(["--actor", "planner", "run"], json.dumps({"op": op, **fields}))

        def register_locally(agent, label):
            return run("agent_register", id=agent, name=label)

        assert run("agent_list") == [] and run("project_list") == []
        cli(["accounts", "bootstrap", "owner"], f"{admin}\n")
        cli(["accounts", "--as", "owner", "create", "planner", "board-operator"], f"{admin}\n{operator}\n")
        cli(["accounts", "--as", "owner", "create", "viewer", "board-viewer"], f"{admin}\n{viewer}\n")
        process = subprocess.Popen(args + ["web", "--listen", "127.0.0.1:0", "--human-dev-allow-http-loopback"],
                                   stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True, env=env)
        stderr = process.stderr
        assert stderr is not None
        ready = queue.Queue()
        watcher = threading.Thread(target=lambda: ready.put(stderr.readline()), daemon=True)
        watcher.start()
        try:
            line = ready.get(timeout=15)
            assert "http://127.0.0.1:" in line, line
            origin = "http://" + line.split("http://", 1)[1].split()[0]
            command_url = origin + "/api/human/commands"

            def sign_in(page, username, password):
                page.goto(origin + "/human")
                login = page.locator("#human-login")
                login.get_by_label("Username", exact=True).fill(username)
                login.get_by_label("Password", exact=True).fill(password)
                login.get_by_role("button", name="Sign in", exact=True).click()

            def agents(page):
                page.locator('[data-view="agents"]').click()
                expect(page.get_by_role("heading", name="Agents", exact=True)).to_be_visible()

            def no_controls(page):
                expect(page.get_by_role("button", name="Register agent", exact=True)).to_have_count(0)
                expect(page.get_by_role("button", name="Deactivate agent", exact=True)).to_have_count(0)
                expect(page.get_by_role("button", name="Activate agent", exact=True)).to_have_count(0)

            with sync_playwright() as p, p.chromium.launch(executable_path=chromium, chromium_sandbox=True) as browser:
                with browser.new_context() as context:
                    page = context.new_page()
                    page.set_default_timeout(7000)
                    errors = []
                    writes = []
                    page.on("pageerror", lambda error: errors.append(str(error)))
                    page.on("request", lambda req: writes.append(req) if req.method == "POST" and
                            req.url in (command_url, origin + "/api/commands") else None)
                    sign_in(page, "planner", operator)
                    expect(page.locator("#observer-mode")).to_have_text("Signed in as planner · Board Operator")
                    agents(page)
                    register = page.get_by_role("button", name="Register agent", exact=True)
                    expect(register).to_be_visible()
                    expect(page.get_by_text("No agents registered", exact=True)).to_be_visible()
                    identity = page.get_by_label("Agent ID", exact=True)
                    name = page.get_by_label("Display name", exact=True)
                    capabilities = page.get_by_label("Capabilities (one per line)", exact=True)
                    status = page.locator("#agent-roster-status")
                    identity.fill("planner")  # A same-named agent must not become the browser actor.
                    name.fill("First Roster Agent")
                    capabilities.fill("review\ninspect, verify")
                    with page.expect_response(lambda reply: reply.url == command_url) as pending:
                        register.click()
                    assert pending.value.ok, pending.value.text()
                    assert pending.value.request.post_data_json == {
                        "op": "agent_register", "id": "planner", "name": "First Roster Agent",
                        "capabilities": ["review", "inspect, verify"],
                    }
                    assert not pending.value.request.headers.get("authorization")
                    assert pending.value.request.headers.get("x-workboard-session-binding")
                    expect(status).to_have_text("Registered @planner.")
                    first = page.get_by_role("article").filter(has=page.get_by_role("heading", name="First Roster Agent", exact=True))
                    expect(first).to_be_visible()
                    assert run("agent_list") == [pending.value.json()]
                    assert run("api_key_list") == [] and run("project_list") == []
                    print("Chromium: registered first agent before any project; fresh CLI confirmed record and no keys", flush=True)

                    identity.fill("planner")
                    name.fill("Duplicate draft")
                    capabilities.fill("retained capability")
                    focus = capabilities.element_handle()
                    register_locally("other", "Other Roster Agent")
                    expect(page.get_by_role("heading", name="Other Roster Agent", exact=True)).to_be_visible(timeout=20000)
                    assert focus.evaluate("node => node === document.activeElement")
                    expect(identity).to_have_value("planner")
                    expect(name).to_have_value("Duplicate draft")
                    expect(capabilities).to_have_value("retained capability")
                    expect(status).to_have_text("Registered @planner.")
                    with page.expect_response(lambda reply: reply.url == command_url) as rejected:
                        register.click()
                    assert rejected.value.status == 409
                    expect(status).to_contain_text("IDs are stable")
                    register_locally("later", "Later Roster Agent")
                    expect(page.get_by_role("heading", name="Later Roster Agent", exact=True)).to_be_visible(timeout=20000)
                    expect(name).to_have_value("Duplicate draft")
                    expect(status).to_contain_text("IDs are stable")
                    print("Chromium: focused draft, accepted outcome, and real conflict survived live roster refreshes", flush=True)

                    before = len(writes)
                    prompts = []

                    def dismiss(dialog):
                        prompts.append(dialog.message)
                        dialog.dismiss()

                    page.once("dialog", dismiss)
                    first.get_by_role("button", name="Deactivate agent", exact=True).click()
                    assert prompts and "@planner" in prompts[0] and "lease" in prompts[0]
                    assert len(writes) == before and run("agent_list")[0]["active"] is True

                    def persisted_status():
                        roster = run("agent_list")
                        assert [agent["id"] for agent in roster] == ["planner", "other", "later"]
                        events = [event for event in run("events") if event["actor"] == "human:planner"]
                        assert events[0]["action"] == "agent_registered"
                        assert all(event["action"] == "agent_active_changed" and event["data"]["id"] == "planner"
                                   for event in events[1:])
                        return roster[0]["active"], [event["data"]["active"] for event in events[1:]]

                    def toggle(active):
                        button = first.get_by_role("button", name="Activate agent" if active else "Deactivate agent", exact=True)
                        if not active:
                            page.once("dialog", lambda dialog: dialog.accept())
                        button.click()

                    def check_toggle(request, active):
                        assert request.post_data_json == {"op": "agent_set_active", "id": "planner", "active": active}
                        key = request.headers.get("idempotency-key")
                        assert key
                        return key

                    overview_url = origin + "/api/overview"
                    dropped = []
                    held_reads = []

                    def drop_first_receipt(route):
                        receipt = route.fetch(max_redirects=0, max_retries=0)
                        assert receipt.ok and receipt.json()["active"] is False
                        assert persisted_status() == (False, [False])
                        dropped.append(check_toggle(route.request, False))
                        route.abort()

                    def hold_readback(route):
                        if dropped and route.request.method == "GET":
                            held_reads.append(route)
                        else:
                            route.continue_()

                    page.route(command_url, drop_first_receipt, times=1)
                    page.route(overview_url, hold_readback)
                    try:
                        with page.expect_request(lambda req: req.url == overview_url and bool(dropped)):
                            toggle(False)
                            expect(status).to_contain_text("result is unknown")
                        page.wait_for_function("document.querySelector('#refresh').ariaDisabled === 'true'")
                        assert held_reads and len(dropped) == 1
                        toggles = page.locator("[data-agent-roster-id]")
                        fenced = toggles.evaluate_all("buttons => buttons.length === 3 && buttons.every(b => b.ariaDisabled === 'true')")
                        assert len(writes) == before + 1
                    finally:
                        for route in held_reads:
                            response = route.fetch(max_redirects=0, max_retries=0)
                            assert response.ok
                            assert [agent["active"] for agent in response.json()["agents"] if agent["id"] == "planner"] == [False]
                            route.fulfill(response=response)
                        page.unroute(overview_url, hold_readback)

                    expect(first.locator(".agent-status")).to_have_text("Inactive")
                    assert persisted_status() == (False, [False]) and len(writes) == before + 1
                    with page.expect_response(lambda reply: reply.url == command_url) as enabled:
                        toggle(True)
                    assert enabled.value.ok and enabled.value.json()["active"] is True
                    activate_key = check_toggle(enabled.value.request, True)
                    expect(status).to_have_text("Activated @planner.")
                    expect(first.locator(".agent-status")).to_have_text("Available")
                    assert persisted_status() == (True, [False, True])

                    with page.expect_response(lambda reply: reply.url == command_url) as disabled:
                        toggle(False)
                    assert disabled.value.ok and disabled.value.json()["active"] is False
                    deactivate_key = check_toggle(disabled.value.request, False)
                    actual = (fenced, disabled.value.headers.get("idempotent-replayed"),
                              len({*dropped, activate_key, deactivate_key}), persisted_status(), len(writes) - before)
                    assert actual == (True, None, 3, (False, [False, True, False]), 3), actual
                    expect(status).to_have_text("Deactivated @planner.")
                    expect(first.locator(".agent-status")).to_have_text("Inactive")
                    expect(name).to_have_value("Duplicate draft")
                    page.reload()
                    expect(first.locator(".agent-status")).to_have_text("Inactive")
                    assert persisted_status() == (False, [False, True, False]) and len(writes) == before + 3
                    print("Chromium: lost Deactivate receipt fenced all toggles; fresh readback, Activate and new Deactivate produced exactly three named human events", flush=True)

                    with page.expect_response(lambda reply: reply.url == command_url) as restored:
                        toggle(True)
                    assert restored.value.ok and persisted_status() == (True, [False, True, False, True])
                    assert len(writes) == before + 4 and not errors, errors

                with browser.new_context() as context:
                    page = context.new_page()
                    sign_in(page, "viewer", viewer)
                    expect(page.locator("#observer-mode")).to_have_text("Signed in as viewer")
                    agents(page)
                    expect(page.get_by_role("heading", name="First Roster Agent", exact=True)).to_be_visible()
                    no_controls(page)
                    result = page.evaluate("""async () => (await fetch('/api/human/commands', {
                        method: 'POST', headers: { 'Content-Type': 'application/json',
                        'X-Workboard-Session-Binding': sessionStorage.getItem('workboard-human-binding') },
                        body: JSON.stringify({op: 'agent_set_active', id: 'planner', active: false})
                    })).status""")
                    assert result == 403 and run("agent_list")[0]["active"] is True
                with browser.new_context() as context:
                    page = context.new_page()
                    key = run("api_key_create", agent="planner", label="Synthetic worker control")["api_key"]
                    page.goto(origin + "/")
                    page.locator("#api-key").fill(key)
                    page.locator("#api-key").press("Enter")
                    expect(page.locator("#observer-mode")).to_have_text("Signed in as planner")
                    agents(page)
                    expect(page.get_by_role("heading", name="First Roster Agent", exact=True)).to_be_visible()
                    no_controls(page)
                print("Chromium: human viewer and same-named machine agent saw the roster but not operator controls", flush=True)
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
    opts = parser.parse_args()
    validate(opts.binary, opts.chromium)
