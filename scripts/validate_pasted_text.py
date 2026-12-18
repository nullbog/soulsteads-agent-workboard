"""Verify pasted text against Workboard's live HTTP and SQLite paths."""
from contextlib import contextmanager
import json
from pathlib import Path
import subprocess
import tempfile

from playwright.sync_api import expect, sync_playwright


def validate_pasted_text(binary, chromium=None, assets=None, baseline=False):
    with tempfile.TemporaryDirectory(prefix="workboard-paste-") as folder:
        db = str(Path(folder) / "paste.sqlite3")

        def cli(op, **fields):
            run = subprocess.run(
                [str(binary), "--db", db, "--actor", "writer", "run", json.dumps({"op": op, **fields})],
                text=True, capture_output=True, check=True,
            )
            return json.loads(run.stdout)["result"]

        cli("agent_register", id="writer", name="Fixture writer")
        cli("project_create", key="QA", name="Paste test")
        credential = cli("api_key_create", agent="writer", label="Browser paste fixture")["api_key"]
        seed = cli("issue_create", project="QA", kind="task", title="Original edit control")["key"]
        reference = "A" * 300 + "Z"
        api_seed = cli("issue_create", project="QA", kind="task", title=reference)["key"]
        assert cli("issue_get", key=api_seed)["issue"]["title"] == reference
        plain_comment = "c" * 10000 + "J"
        cli("comment_add", key=api_seed, body=plain_comment)
        assert cli("comment_list", key=api_seed)[0]["body"] == plain_comment

        @contextmanager
        def server():
            with subprocess.Popen(
                [str(binary), "--db", db, "web", "--listen", "127.0.0.1:0"],
                text=True, stderr=subprocess.PIPE, stdout=subprocess.DEVNULL,
            ) as process:
                try:
                    line = process.stderr.readline()
                    assert "http://" in line, line
                    yield "http://" + line.split("http://", 1)[1].split()[0]
                finally:
                    process.terminate()
                    process.wait(timeout=10)

        with server() as origin, sync_playwright() as playwright:
            browser = playwright.chromium.launch(executable_path=chromium)
            for width in (390, 1280):
                with browser.new_context(viewport={"width": width, "height": 844},
                                         permissions=["clipboard-read", "clipboard-write"]) as context:
                    page = context.new_page()
                    page.set_default_timeout(5000)
                    writes = []

                    def record(request):
                        if request.method == "POST" and request.url.endswith("/api/commands"):
                            data = request.post_data_json
                            if data["op"] in {"issue_create", "issue_update", "comment_add"}:
                                writes.append(data)

                    page.on("request", record)
                    if assets:
                        def substitute(body):
                            def handle(route):
                                upstream = route.fetch()
                                assert upstream.ok
                                route.fulfill(response=upstream, body=body)
                            return handle
                        for path, body in assets.items():
                            page.route(origin + path, substitute(body))

                    def paste(field, text):
                        page.evaluate("(text) => navigator.clipboard.writeText(text)", text)
                        field.focus()
                        field.press("ControlOrMeta+A")
                        field.press("ControlOrMeta+V")

                    page.goto(origin)
                    page.get_by_label("Workboard key", exact=True).fill(credential)
                    page.get_by_role("button", name="Connect to workboard").click()
                    page.get_by_role("button", name="New issue").click()
                    dialog = page.get_by_role("dialog", name="Create issue")
                    create_title = dialog.get_by_role("textbox", name="Title")
                    create = dialog.get_by_role("button", name="Create issue", exact=True)
                    if not baseline:
                        oversized = "é" * 50000 + "Z"
                        paste(create_title, oversized)
                        assert create_title.input_value() == oversized
                        create.click()
                        expect(dialog.get_by_text("Title must be at most 100,000 bytes", exact=False)).to_be_visible()
                        assert create_title.input_value() == oversized
                        assert not writes
                    title = "R" * 300 + ("N" if width == 390 else "W")
                    paste(create_title, title)
                    expected = title[:300] if baseline else title
                    assert create_title.input_value() == expected
                    with page.expect_response(lambda response: response.url.endswith("/api/commands") and
                                              response.request.post_data_json["op"] == "issue_create") as sent:
                        create.click()
                    assert sent.value.ok
                    created = sent.value.json()["key"]
                    assert cli("issue_get", key=created)["issue"]["title"] == expected
                    expect(dialog).not_to_be_visible()

                    page.goto(origin + f"/?project=QA&issue={seed}")
                    key_input = page.get_by_label("Workboard key", exact=True)
                    if key_input.is_visible():
                        key_input.fill(credential)
                        page.get_by_role("button", name="Connect to workboard").click()
                    issue = page.locator("#issue-dialog")
                    issue.get_by_text("Edit issue", exact=True).click()
                    edit = issue.get_by_role("textbox", name="Title")
                    edited = ("L" if width == 390 else "M") * 300 + "Y"
                    paste(edit, edited)
                    expected_edit = edited[:300] if baseline else edited
                    assert edit.input_value() == expected_edit
                    issue.get_by_role("button", name="Save changes").click()
                    expect(issue.get_by_text("Issue details saved.", exact=True)).to_be_visible()
                    assert cli("issue_get", key=seed)["issue"]["title"] == expected_edit

                    comment = issue.get_by_role("textbox", name="Comment")
                    add = issue.get_by_role("button", name="Add comment", exact=True)
                    if not baseline:
                        oversized = "é" * 50000 + "J"
                        paste(comment, oversized)
                        assert comment.input_value() == oversized
                        add.click()
                        expect(issue.get_by_text("Comment must be at most 100,000 bytes", exact=False)).to_be_visible()
                        assert comment.input_value() == oversized
                        assert len(writes) == 2
                    note = "D" * 10000 + ("S" if width == 390 else "T")
                    if width == 1280 and not baseline:
                        note = "é" * 49999 + "OK"
                        assert len(note.encode()) == 100000
                    paste(comment, note)
                    expected_note = note[:10000] if baseline else note
                    assert comment.input_value() == expected_note
                    add.click()
                    expect(issue.get_by_text("Comment added.", exact=True)).to_be_visible()
                    assert cli("comment_list", key=seed)[-1]["body"] == expected_note
                    assert [row["op"] for row in writes] == ["issue_create", "issue_update", "comment_add"]
                    print(f"{width}px: paste title={len(expected)}, edit={len(expected_edit)}, comment={len(expected_note.encode())} bytes; 3 expected writes")
            browser.close()
