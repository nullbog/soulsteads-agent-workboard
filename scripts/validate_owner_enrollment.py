"""Exercise opt-in first-owner enrollment against the actual disposable Workboard CLI."""
import errno
import os
from pathlib import Path
import pty
import queue
import re
import select
import time
import subprocess
import tempfile
import threading

from playwright.sync_api import expect, sync_playwright


def issue_code(args, env):
    master, slave = pty.openpty()
    try:
        proc = subprocess.Popen(args + ["accounts", "issue-enrollment"], stdin=subprocess.DEVNULL,
                                stdout=slave, stderr=subprocess.DEVNULL, env=env)
    finally:
        os.close(slave)
    try:
        data = bytearray()
        deadline = time.monotonic() + 15
        while True:
            assert select.select([master], [], [], max(0, deadline-time.monotonic()))[0], "Host issuance timed out"
            try:
                chunk = os.read(master, 4096)
            except OSError as exc:
                if exc.errno == errno.EIO:
                    break
                raise
            if not chunk:
                break
            data.extend(chunk)
        assert proc.wait(timeout=15) == 0, "Host issuance failed"
        match = re.search(rb"One-time enrollment code \(valid for 30 minutes\): ([A-Za-z0-9_-]{43})", data)
        assert match, "Host issuance did not return a code on the terminal"
        return match.group(1).decode()
    finally:
        os.close(master)
        if proc.poll() is None:
            proc.kill()
            proc.wait()


def run_server(args, env):
    process = subprocess.Popen(args + ["web", "--listen", "127.0.0.1:0", "--human-dev-allow-http-loopback"],
                               stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True, env=env)
    lines = queue.Queue()
    threading.Thread(target=lambda: lines.put(process.stderr.readline()), daemon=True).start()
    try:
        line = lines.get(timeout=15)
        assert "http://127.0.0.1:" in line, "Workboard listener did not start"
        return process, "http://" + line.split("http://", 1)[1].split()[0]
    except BaseException:
        process.terminate()
        process.wait(timeout=15)
        raise


def validate_owner_enrollment(binary, chromium):
    env = {key: value for key, value in os.environ.items()
           if key not in {"WORKBOARD_API_KEY", "WORKBOARD_ACTIVITY_ADMIN_KEY_SHA256",
                          "WORKBOARD_DASHBOARD_VIEWER_KEY_SHA256"}}
    password = "Synthetic private owner phrase"
    with tempfile.TemporaryDirectory(prefix="owner-enrollment-") as temp:
        root = Path(temp).resolve()
        humans = root / "humans"
        humans.mkdir(mode=0o700)
        args = [str(binary), "--db", str(root / "board.sqlite3"), "--human-auth-dir", str(humans)]
        refused = subprocess.run(args + ["accounts", "issue-enrollment"], capture_output=True, env=env, timeout=15)
        assert refused.returncode != 0 and not (humans / "accounts.sqlite3").exists()
        previous = issue_code(args, env)
        code = issue_code(args, env)
        assert previous != code
        process, origin = run_server(args, env)
        try:
            with sync_playwright() as p:
                with p.chromium.launch(executable_path=chromium, chromium_sandbox=True) as browser:
                    with browser.new_context(viewport={"width": 411, "height": 814}) as context:
                        page = context.new_page()
                        # A stale tab label from an older installation is not
                        # authority and must not hide a fresh pending setup.
                        page.add_init_script("sessionStorage.setItem('workboard-human-binding','synthetic-stale-browser-label')")
                        page.goto(origin + "/?project=QA&issue=QA-1")
                        page.get_by_role("link", name="Sign in with a local account").click()
                        expect(page.get_by_role("heading", name="Create the first owner account")).to_be_visible()
                        bookmark = origin + "/human#project=QA&issue=QA-1"
                        expect(page).to_have_url(bookmark)
                        for proof in (previous, code):
                            page.get_by_label("One-time enrollment code").fill(proof)
                            page.locator("#human-enrollment").get_by_label("Username", exact=True).fill("operator")
                            page.locator("#human-enrollment").get_by_label("Password", exact=True).fill(password)
                            page.get_by_role("button", name="Create account").click()
                            if proof == previous:
                                expect(page.get_by_text("Could not confirm owner enrollment", exact=False)).to_be_visible()
                                expect(page.get_by_role("heading", name="Create the first owner account")).to_be_visible()
                        expect(page.get_by_role("heading", name="Sign in")).to_be_visible()
                        expect(page.get_by_label("One-time enrollment code")).to_be_hidden()
                        expect(page).to_have_url(bookmark)
                        page.locator("#human-login").get_by_label("Password", exact=True).fill(password)
                        page.get_by_role("button", name="Sign in").click()
                        expect(page.get_by_text("operator · account admin · enabled", exact=True)).to_be_visible()
                        expect(page).to_have_url(bookmark)
                        page.get_by_role("button", name="Sign out").click()
                        expect(page.get_by_role("heading", name="Sign in")).to_be_visible()
                        page.locator("#human-login").get_by_label("Username", exact=True).fill("operator")
                        page.locator("#human-login").get_by_label("Password", exact=True).fill(password)
                        page.get_by_role("button", name="Sign in").click()
                        expect(page.get_by_text("operator · account admin · enabled", exact=True)).to_be_visible()
                    process.terminate()
                    process.wait(timeout=15)
                    process, origin = run_server(args, env)
                    with browser.new_context() as context:
                        page = context.new_page()
                        page.goto(origin + "/human")
                        expect(page.get_by_role("heading", name="Sign in")).to_be_visible()
                        expect(page.get_by_label("One-time enrollment code")).to_be_hidden()
                        page.locator("#human-login").get_by_label("Username", exact=True).fill("operator")
                        page.locator("#human-login").get_by_label("Password", exact=True).fill(password)
                        page.get_by_role("button", name="Sign in").click()
                        expect(page.get_by_text("operator · account admin · enabled", exact=True)).to_be_visible()
                        page.get_by_role("button", name="Sign out").click()
                        expect(page.get_by_role("heading", name="Sign in")).to_be_visible()
        finally:
            if process.poll() is None:
                process.terminate()
                process.wait(timeout=15)
    print("Actual Workboard CLI + Chromium: opted-in owner enrollment, reissue, sign-in, sign-out, restart, re-login passed.")


if __name__ == "__main__":
    import sys
    validate_owner_enrollment(Path(sys.argv[1]).resolve(strict=True), sys.argv[2] if len(sys.argv) > 2 else None)
