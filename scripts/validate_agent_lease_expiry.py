"""Exercise the Agents recovery cue against live, expired, and unleased work."""
import json
from pathlib import Path
import subprocess
import tempfile

from playwright.sync_api import expect, sync_playwright


def validate_agent_lease_expiry(binary, chromium=None, *, baseline=False):
    with tempfile.TemporaryDirectory(prefix="workboard-agent-lease-") as folder:
        db = str(Path(folder) / "fixture.sqlite3")

        def cli(op, actor="editor", **fields):
            call = subprocess.run(
                [str(binary), "--db", db, "--actor", actor, "run", json.dumps({"op": op, **fields})],
                text=True, capture_output=True, check=True,
            )
            return json.loads(call.stdout)["result"]

        for actor, name in (("editor", "Fixture editor"), ("solo", "Single lease"),
                            ("mixed", "Mixed workload"), ("peer", "Recovery peer")):
            cli("agent_register", id=actor, name=name)
        cli("project_create", key="QA", name="Lease recovery fixture")
        token = cli("api_key_create", agent="editor", label="Lease recovery fixture")["api_key"]

        def create(title, state, assignee=None):
            issue = cli("issue_create", project="QA", kind="task", title=title, assignee=assignee)
            ready = cli("issue_transition", key=issue["key"],
                        expected_revision=issue["revision"], state="ready")
            if state == "ready":
                return ready
            return cli("issue_transition", key=issue["key"],
                       expected_revision=ready["revision"], state=state)

        solo = create("Single lease work", "ready", "solo")
        mixed = create("Mixed lease work", "ready", "mixed")
        create("Deliberately unleased work", "in_progress", "mixed")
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
                    pages = [
                        browser.new_page(viewport={"width": width, "height": 844})
                        for width in (390, 1280)
                    ]
                    writes = []

                    def card(page, name):
                        return page.locator(".agent-card").filter(
                            has=page.get_by_role("heading", name=name, exact=True))

                    def status(page, name, value, in_flight):
                        agent = card(page, name)
                        expect(agent.locator(".agent-status")).to_have_text(value)
                        expect(agent.locator(".workload strong").first).to_have_text(str(in_flight))
                        return agent

                    for page in pages:
                        page.set_default_timeout(8000)
                        page.on("request", lambda request: writes.append(request.url)
                                if request.method == "POST" and request.url.endswith("/api/commands") else None)
                        page.goto(f"{origin}/?project=QA")
                        page.get_by_label("Workboard key", exact=True).fill(token)
                        page.get_by_role("button", name="Connect to workboard").click()
                        page.locator('[data-view="agents"]').click()
                        status(page, "Single lease", "Available", 0)
                        status(page, "Mixed workload", "Working", 1)

                    claimed = cli("issue_claim", actor="solo", project="QA", key=solo["key"],
                                  lease_seconds=8)["claimed"]
                    assert claimed and claimed["lease"]
                    assert cli("issue_claim", actor="mixed", project="QA", key=mixed["key"],
                               lease_seconds=8)["claimed"]["lease"]
                    focused = []
                    for page in pages:
                        agent = status(page, "Single lease", "Working", 1)
                        status(page, "Mixed workload", "Working", 2)
                        link = agent.get_by_role("button", name=f'{solo["key"]} · Single lease work')
                        link.focus()
                        focused.append(link.element_handle())

                    for page, original in zip(pages, focused):
                        expect(page.locator(".metric-note").get_by_text("2 expired leases", exact=False)).to_be_visible(timeout=12000)
                        if baseline:
                            status(page, "Single lease", "Working", 1)
                            status(page, "Mixed workload", "Working", 2)
                        else:
                            agent = status(page, "Single lease", "Awaiting recovery", 0)
                            expect(agent.get_by_text("1 expired lease · awaiting recovery", exact=True)).to_be_visible()
                            agent = status(page, "Mixed workload", "Working", 1)
                            expect(agent.get_by_text("1 expired lease · awaiting recovery", exact=True)).to_be_visible()
                        assert original.evaluate("node => node === document.activeElement")
                    assert not writes
                    unchanged = cli("issue_get", key=solo["key"])["issue"]
                    assert unchanged["assignee"] == "solo" and unchanged["revision"] == claimed["revision"]

                    recovered = cli("issue_claim", actor="peer", project="QA", key=solo["key"],
                                    lease_seconds=120)["claimed"]
                    assert recovered["assignee"] == "peer" and recovered["lease"]
                    for page in pages:
                        previous = status(page, "Single lease", "Available", 0)
                        expect(previous.get_by_text("awaiting recovery", exact=False)).not_to_be_visible()
                        status(page, "Recovery peer", "Working", 1)
                        page.locator('[data-view="activity"]').click()
                        event = page.locator(".event").filter(has_text="recovered an expired lease").filter(
                            has=page.get_by_role("button", name=solo["key"], exact=True))
                        expect(event).to_be_visible()
                    assert not writes
                    browser.close()
                    print(f"390px and 1280px: lease expiry, mixed workload, focus, and peer recovery checks, baseline={baseline}")
            finally:
                server.terminate()
                server.wait(timeout=10)
