"""Smoke-test a locally built, extracted Workboard binary without inherited credentials."""

import json
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import urllib.request


def validate(binary: Path) -> None:
    with tempfile.TemporaryDirectory(prefix="workboard-first-run-") as tmp:
        home = Path(tmp)
        db = home / "workboard.sqlite3"
        env = {"HOME": tmp, "XDG_CONFIG_HOME": str(home / "config"), "PATH": ""}
        base = [str(binary), "--db", str(db), "--actor", "smoke"]

        def run(op: str, **args):
            output = subprocess.run(
                [*base, "run", json.dumps({"op": op, **args})],
                cwd=tmp,
                env=env,
                check=True,
                capture_output=True,
                text=True,
                timeout=15,
            )
            result = json.loads(output.stdout)
            if result["ok"] is not True:
                raise RuntimeError(f"Workboard rejected {op}")
            return result["result"]

        run("agent_register", id="smoke", name="Archive QA")
        run("project_create", key="DEMO", name="Disposable first run")
        epic = run("issue_create", project="DEMO", kind="epic", title="First project")
        story = run(
            "issue_create", project="DEMO", kind="story", title="First story", parent=epic["key"]
        )
        run("issue_transition", key=story["key"], expected_revision=story["revision"], state="ready")
        issue = run("issue_get", key="DEMO-2")["issue"]
        if not db.is_file() or (issue["key"], issue["kind"], issue["state"], issue["parent"]) != (
            "DEMO-2", "story", "ready", "DEMO-1"
        ):
            raise RuntimeError("Extracted binary did not persist the ready story")

        # Capture the once-shown secret without putting it in a command or receipt.
        key = run("api_key_create", agent="smoke", label="Disposable archive smoke")["api_key"]
        if not isinstance(key, str) or not key:
            raise RuntimeError("Workboard did not issue a key for the first-run agent")

        # An ephemeral loopback port never competes with an operator's instance.
        def check_listener():
            log = home / "listener.log"
            with log.open("w") as stderr:
                server = subprocess.Popen(
                    [*base, "web", "--listen", "127.0.0.1:0"], cwd=tmp,
                    env=env, stdout=subprocess.DEVNULL, stderr=stderr,
                )
                try:
                    endpoint = None
                    for _ in range(50):
                        if server.poll() is not None:
                            raise RuntimeError("Extracted Workboard stopped before binding")
                        endpoint = next((word for word in log.read_text().split()
                                         if word.startswith("http://127.0.0.1:")), None)
                        if endpoint is not None:
                            break
                        time.sleep(0.1)
                    if endpoint is None or not endpoint.rsplit(":", 1)[1].isdecimal():
                        raise RuntimeError("Extracted Workboard did not report a loopback listener")
                    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
                    with opener.open(endpoint, timeout=3) as page:
                        if page.status != 200 or b"Agent Workboard" not in page.read():
                            raise RuntimeError("Loopback Workboard did not serve the dashboard")
                    request = urllib.request.Request(
                        endpoint + "/api/session", headers={"Authorization": "Bearer " + key}
                    )
                    with opener.open(request, timeout=3) as response:
                        if json.load(response).get("agent", {}).get("id") != "smoke":
                            raise RuntimeError("Workboard did not recognize the new dashboard key")
                    if key in log.read_text():
                        raise RuntimeError("Workboard logged a disposable API key")
                finally:
                    server.terminate()
                    try:
                        server.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        server.kill()
                        server.wait(timeout=5)
        check_listener()
        persisted = run("issue_get", key="DEMO-2")["issue"]
        if persisted != issue:
            raise RuntimeError("Workboard changed durable issue state after restart")
        check_listener()
        print("PASS: extracted Workboard persisted DEMO-2, and served authenticated loopback HTTP before and after restart")


if __name__ == "__main__":
    if len(sys.argv) != 2:
        raise SystemExit("Usage: validate_release_first_run.py EXTRACTED_WORKBOARD_BINARY")
    validate(Path(sys.argv[1]).resolve(strict=True))
