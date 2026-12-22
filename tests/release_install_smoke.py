"""Smoke the published native Workboard installed through the README."""
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request

binary = str(Path(sys.argv[1]).resolve())
with tempfile.TemporaryDirectory(prefix="workboard-first-run-") as scratch:
    db = str(Path(scratch) / "board.sqlite3")
    cli = [binary, "--db", db]
    clean = {k: v for k, v in os.environ.items() if k not in ("WORKBOARD_ACTOR", "WORKBOARD_API_KEY")}
    started = subprocess.run([*cli, "setup"], text=True, capture_output=True, check=True, env=clean)
    key = json.loads(started.stdout)["api_key"]
    assert key
    local = dict(clean, WORKBOARD_API_KEY=key)

    def command(payload):
        result = subprocess.run([*cli, "run", json.dumps(payload)], text=True, capture_output=True,
                                check=True, env=local)
        response = json.loads(result.stdout)
        assert response["ok"] is True
        return response["result"]

    with socket.socket() as reservation:
        reservation.bind(("127.0.0.1", 0))
        port = reservation.getsockname()[1]

    def request(path, headers):
        req = urllib.request.Request(f"http://127.0.0.1:{port}{path}", headers=headers)
        try:
            with urllib.request.urlopen(req, timeout=2) as response:
                return response.status
        except urllib.error.HTTPError as error:
            return error.code

    for attempt in range(2):
        server = subprocess.Popen([*cli, "web", "--listen", f"127.0.0.1:{port}"],
                                  stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=clean)
        try:
            for _ in range(80):
                if server.poll() is not None:
                    raise RuntimeError("Web process ended before it was ready")
                try:
                    if request("/", {}) == 200:
                        break
                except OSError:
                    pass
                time.sleep(0.1)
            else:
                raise RuntimeError("Workboard never served the local dashboard")
            assert request("/api/overview", {}) == 401
            assert request("/api/overview", {"Authorization": f"Bearer {key}"}) == 200
            if attempt == 0:
                task = command({"op": "issue_create", "project": "LOCAL", "kind": "task",
                                "title": "Installer persistence check"})
                issue = task["key"]
            else:
                assert command({"op": "issue_get", "key": issue})["issue"]["title"] == "Installer persistence check"
        finally:
            server.terminate()
            try:
                server.wait(timeout=5)
            except subprocess.TimeoutExpired:
                server.kill()
                server.wait(timeout=5)
    print("Published Workboard installed; the original key and first issue survived a restart.")
