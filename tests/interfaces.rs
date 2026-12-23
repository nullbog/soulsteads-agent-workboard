use serde_json::{Value, json};
use std::{
    io::Write,
    process::{Command, Stdio},
    sync::{Arc, Barrier},
};
use tempfile::TempDir;

fn cli(dir: &TempDir, actor: &str, command: Value) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_soulsteads-workboard"))
        .arg("--db")
        .arg(dir.path().join("board.sqlite3"))
        .args(["--actor", actor, "run", &command.to_string()])
        .output()
        .unwrap()
}
fn success(dir: &TempDir, actor: &str, command: Value) -> Value {
    let o = cli(dir, actor, command);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stdout));
    assert!(o.stderr.is_empty());
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["ok"], true);
    v["result"].clone()
}
fn setup(dir: &TempDir) {
    success(
        dir,
        "a",
        json!({"op":"agent_register","id":"a","name":"Worker"}),
    );
    success(
        dir,
        "a",
        json!({"op":"project_create","key":"WB","name":"Workboard"}),
    );
}

#[test]
fn cli_stdin_errors_schema_and_persistence() {
    let dir = tempfile::tempdir().unwrap();
    setup(&dir);
    let mut p = Command::new(env!("CARGO_BIN_EXE_soulsteads-workboard"))
        .arg("--db")
        .arg(dir.path().join("board.sqlite3"))
        .args(["--actor", "a", "run"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    p.stdin
        .take()
        .unwrap()
        .write_all(br#"{"op":"issue_create","project":"WB","kind":"bug","title":"Fix crash"}"#)
        .unwrap();
    let out = p.wait_with_output().unwrap();
    assert!(out.status.success());
    assert_eq!(
        success(&dir, "a", json!({"op":"issue_get","key":"WB-1"}))["issue"]["title"],
        "Fix crash"
    );
    let err = cli(&dir, "a", json!({"op":"issue_get","key":"WB-404"}));
    assert!(!err.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&err.stdout).unwrap()["error"]["code"],
        "not_found"
    );
    let err = cli(
        &dir,
        "a",
        json!({"op":"issue_create","project":"WB","kind":"bogus","title":"x"}),
    );
    assert!(!err.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&err.stdout).unwrap()["error"]["code"],
        "invalid"
    );
    let schema = Command::new(env!("CARGO_BIN_EXE_soulsteads-workboard"))
        .args(["schema"])
        .output()
        .unwrap();
    assert!(schema.status.success());
    let schema: Value = serde_json::from_slice(&schema.stdout).unwrap();
    assert_eq!(schema["type"], "object");
    assert!(schema.to_string().contains("issue_claim"));
}

#[test]
fn eight_competing_processes_claim_exactly_once_and_conflict_on_stale_edits() {
    let dir = Arc::new(tempfile::tempdir().unwrap());
    setup(&dir);
    let issue = success(
        &dir,
        "a",
        json!({"op":"issue_create","project":"WB","kind":"task","title":"Once"}),
    );
    success(
        &dir,
        "a",
        json!({"op":"issue_transition","key":issue["key"],"expected_revision":1,"state":"ready"}),
    );
    let barrier = Arc::new(Barrier::new(8));
    let mut handles = vec![];
    for n in 0..8 {
        let actor = format!("worker-{n}");
        success(
            &dir,
            &actor,
            json!({"op":"agent_register","id":actor,"name":actor}),
        );
        let d = dir.clone();
        let b = barrier.clone();
        handles.push(std::thread::spawn(move || {
            b.wait();
            success(&d, &actor, json!({"op":"issue_claim","project":"WB"}))
        }));
    }
    let claims: Vec<_> = handles
        .into_iter()
        .map(|h| h.join().unwrap())
        .filter(|r| !r["claimed"].is_null())
        .collect();
    assert_eq!(claims.len(), 1);
    let old = success(&dir, "a", json!({"op":"issue_get","key":"WB-1"}))["issue"].clone();
    success(
        &dir,
        "a",
        json!({"op":"issue_assign","key":"WB-1","expected_revision":old["revision"],"assignee":"a"}),
    );
    let conflict = cli(
        &dir,
        "a",
        json!({"op":"issue_update","key":"WB-1","expected_revision":old["revision"],"title":"stale"}),
    );
    assert!(!conflict.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&conflict.stdout).unwrap()["error"]["code"],
        "conflict"
    );
}

fn rpc(id: i64, method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
}
#[test]
fn mcp_stdio_handshake_tools_resources_prompts_and_errors() {
    let dir = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_soulsteads-workboard"))
        .arg("--db")
        .arg(dir.path().join("board.sqlite3"))
        .args(["--actor", "a", "mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let messages = [
        rpc(0, "tools/list", json!({})),
        rpc(
            1,
            "initialize",
            json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"integration-test","version":"1"}}),
        ),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        rpc(2, "tools/list", json!({})),
        rpc(
            3,
            "tools/call",
            json!({"name":"workboard_execute","arguments":{"op":"agent_register","id":"a","name":"Worker"}}),
        ),
        rpc(
            4,
            "tools/call",
            json!({"name":"workboard_execute","arguments":{"op":"project_create","key":"WB","name":"Board"}}),
        ),
        rpc(
            5,
            "tools/call",
            json!({"name":"workboard_execute","arguments":{"op":"issue_create","project":"WB","kind":"story","title":"MCP story"}}),
        ),
        rpc(6, "resources/list", json!({})),
        rpc(7, "resources/templates/list", json!({})),
        rpc(
            8,
            "resources/read",
            json!({"uri":"workboard://issues/WB-1"}),
        ),
        rpc(
            9,
            "resources/read",
            json!({"uri":"workboard://projects/WB/board"}),
        ),
        rpc(10, "prompts/list", json!({})),
        rpc(
            11,
            "prompts/get",
            json!({"name":"work-issue","arguments":{"project":"WB"}}),
        ),
        rpc(
            12,
            "tools/call",
            json!({"name":"workboard_execute","arguments":{"op":"issue_get","key":"WB-404"}}),
        ),
        rpc(
            13,
            "tools/call",
            json!({"name":"workboard_execute","arguments":{"op":"made_up"}}),
        ),
        rpc(14, "unknown/method", json!({})),
        rpc(15, "tools/call", json!({"name":"unknown","arguments":{}})),
        json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":123,"reason":"unused"}}),
        rpc(16, "ping", json!({})),
    ];
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(b"not json\n").unwrap();
    for msg in messages {
        writeln!(stdin, "{msg}").unwrap();
    }
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stderr.is_empty());
    let responses: Vec<Value> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(responses.len(), 18);
    assert_eq!(responses[0]["error"]["code"], -32700);
    let response = |id: i64| responses.iter().find(|r| r["id"] == id).unwrap();
    assert_eq!(response(0)["error"]["code"], -32002);
    assert_eq!(response(1)["result"]["protocolVersion"], "2025-11-25");
    assert_eq!(
        response(2)["result"]["tools"][0]["inputSchema"]["type"],
        "object"
    );
    assert_eq!(
        response(5)["result"]["structuredContent"]["result"]["key"],
        "WB-1"
    );
    let context: Value = serde_json::from_str(
        response(8)["result"]["contents"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(context["issue"]["title"], "MCP story");
    assert!(response(9)["result"]["contents"].is_array());
    assert!(
        response(11)["result"]["messages"][0]["content"]["text"]
            .as_str()
            .unwrap()
            .contains("WB")
    );
    assert_eq!(response(12)["result"]["isError"], true);
    assert_eq!(response(13)["result"]["isError"], true);
    assert_eq!(response(14)["error"]["code"], -32601);
    assert_eq!(response(15)["error"]["code"], -32602);
    assert_eq!(response(16)["result"], json!({}));
    assert_eq!(success(&dir, "a", json!({"op":"issue_list"}))["total"], 1);
}

#[test]
fn mcp_each_legacy_revision_keeps_discovery_and_read_shapes() {
    use std::io::{BufRead, BufReader};

    let dir = tempfile::tempdir().unwrap();
    setup(&dir);
    for revision in ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"] {
        let credential = success(
            &dir,
            "a",
            json!({"op":"api_key_create","agent":"a","label":format!("Legacy {revision}")}),
        );
        let mut child = Command::new(env!("CARGO_BIN_EXE_soulsteads-workboard"))
            .arg("--db")
            .arg(dir.path().join("board.sqlite3"))
            .arg("mcp")
            .env("WORKBOARD_API_KEY", credential["api_key"].as_str().unwrap())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut ask = |request: Value| -> Value {
            writeln!(stdin, "{request}").unwrap();
            let mut line = String::new();
            assert!(stdout.read_line(&mut line).unwrap() > 0, "{revision}");
            let response: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(response["id"], request["id"], "{revision}");
            response
        };
        let responses = [
            rpc(
                0,
                "initialize",
                json!({"protocolVersion":revision,"capabilities":{},"clientInfo":{}}),
            ),
            rpc(1, "tools/list", json!({})),
            rpc(2, "resources/read", json!({"uri":"workboard://projects"})),
            rpc(
                3,
                "tools/call",
                json!({"name":"workboard_execute","arguments":{"op":"project_list"},"requestState":123}),
            ),
            rpc(
                4,
                "tools/call",
                json!({"name":"workboard_execute","arguments":{"op":"issue_get","key":"WB-404"}}),
            ),
        ]
        .map(&mut ask);
        assert_eq!(responses[0]["result"]["protocolVersion"], revision);
        assert_eq!(
            responses[1]["result"]["tools"][0]["name"],
            "workboard_execute"
        );
        let resource = &responses[2]["result"]["contents"][0];
        assert_eq!(resource["mimeType"], "application/json");
        assert_eq!(resource["uri"], "workboard://projects");
        assert_eq!(
            serde_json::from_str::<Value>(resource["text"].as_str().unwrap()).unwrap(),
            success(&dir, "a", json!({"op":"project_list"})),
        );
        let tool = &responses[3]["result"];
        assert_eq!(tool["isError"], false, "{revision}: {tool}");
        assert_eq!(
            tool["structuredContent"]["result"],
            success(&dir, "a", json!({"op":"project_list"}))
        );
        assert_eq!(
            responses[4]["result"]["structuredContent"]["error"]["code"],
            "not_found"
        );
        assert_eq!(responses[4]["result"]["isError"], true);
        for response in responses {
            assert!(!response["result"].is_null(), "{revision}: {response}");
            for field in ["resultType", "cacheScope", "ttlMs"] {
                assert!(
                    response["result"].get(field).is_none(),
                    "{revision}: {response}"
                );
            }
        }
        let malformed = ask(rpc(
            5,
            "tools/call",
            json!({"name":"workboard_execute","arguments":null}),
        ));
        assert_eq!(malformed["result"]["isError"], true);
        assert_eq!(
            malformed["result"]["structuredContent"]["error"]["code"],
            "invalid"
        );
        let denied = ask(rpc(
            6,
            "tools/call",
            json!({"name":"workboard_execute","arguments":{"op":"api_key_revoke","id":credential["key"]["id"]}}),
        ));
        assert_eq!(denied["error"]["code"], -32001, "{revision}: {denied}");
        assert_eq!(ask(rpc(7, "ping", json!({})))["result"], json!({}));
        success(
            &dir,
            "a",
            json!({"op":"api_key_revoke","id":credential["key"]["id"]}),
        );
        assert_eq!(ask(rpc(8, "ping", json!({})))["error"]["code"], -32001);
        assert_eq!(
            ask(rpc(9, "tools/list", json!({})))["error"]["code"],
            -32001
        );
        drop(stdin);
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{revision}: {:?}", output.stderr);
        assert!(output.stderr.is_empty());
    }
}

fn modern_rpc(id: i64, method: &str, mut params: Value) -> Value {
    params["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": {"name":"integration-test","version":"1"},
        "io.modelcontextprotocol/clientCapabilities": {},
    });
    rpc(id, method, params)
}

#[test]
fn mcp_modern_stdio_reads_without_handshake_and_checks_live_key() {
    use std::io::{BufRead, BufReader};

    let dir = tempfile::tempdir().unwrap();
    setup(&dir);
    let credential = success(
        &dir,
        "a",
        json!({"op":"api_key_create","agent":"a","label":"Fixture"}),
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_soulsteads-workboard"))
        .arg("--db")
        .arg(dir.path().join("board.sqlite3"))
        .arg("mcp")
        .env("WORKBOARD_API_KEY", credential["api_key"].as_str().unwrap())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut ask = |request: Value| -> Value {
        writeln!(stdin, "{request}").unwrap();
        let mut line = String::new();
        assert!(stdout.read_line(&mut line).unwrap() > 0);
        let response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["id"], request["id"]);
        response
    };
    // Discovery isn't a handshake: a valid tool call can be the first request.
    let board = || json!({"name":"workboard_execute","arguments":{"op":"board","project":"WB"}});
    let read = ask(modern_rpc(1, "tools/call", board()));
    assert_eq!(read["result"]["isError"], false, "{read}");
    assert_eq!(read["result"]["resultType"], "complete");
    assert_eq!(
        read["result"]["structuredContent"]["result"],
        success(&dir, "a", json!({"op":"board","project":"WB"}))
    );

    let discover = ask(modern_rpc(2, "server/discover", json!({})));
    let result = &discover["result"];
    assert_eq!(result["resultType"], "complete");
    assert!(
        result["supportedVersions"]
            .as_array()
            .unwrap()
            .contains(&json!("2026-07-28"))
    );
    assert!(
        result["supportedVersions"]
            .as_array()
            .unwrap()
            .contains(&json!("2025-11-25"))
    );
    assert_eq!(
        result["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        "soulsteads-agent-workboard"
    );
    for capability in ["tools", "resources", "prompts"] {
        assert!(result["capabilities"][capability].is_object());
    }
    for (id, method, params) in [
        (3, "tools/list", json!({})),
        (4, "resources/list", json!({})),
        (5, "resources/templates/list", json!({})),
        (
            6,
            "resources/read",
            json!({"uri":"workboard://projects/WB/board"}),
        ),
        (7, "prompts/list", json!({})),
    ] {
        let response = ask(modern_rpc(id, method, params));
        assert_eq!(response["result"]["resultType"], "complete");
        assert_eq!(response["result"]["ttlMs"], 0);
        assert_eq!(response["result"]["cacheScope"], "private");
    }
    assert_eq!(result["ttlMs"], 0);
    assert_eq!(result["cacheScope"], "private");
    let prompt = ask(modern_rpc(
        8,
        "prompts/get",
        json!({"name":"work-issue","arguments":{"project":"WB"}}),
    ));
    assert_eq!(prompt["result"]["resultType"], "complete");
    assert_eq!(prompt["result"]["messages"][0]["role"], "user");
    let denied = ask(modern_rpc(
        9,
        "tools/call",
        json!({"name":"workboard_execute","arguments":{"op":"api_key_revoke","id":credential["key"]["id"]}}),
    ));
    assert_eq!(denied["error"]["code"], -32001);
    assert_eq!(
        ask(modern_rpc(10, "tools/call", board()))["result"]["isError"],
        false
    );
    success(
        &dir,
        "a",
        json!({"op":"api_key_revoke","id":credential["key"]["id"]}),
    );
    for (id, method, params) in [
        (11, "tools/call", board()),
        (12, "server/discover", json!({})),
    ] {
        assert_eq!(ask(modern_rpc(id, method, params))["error"]["code"], -32001);
    }
    // Even ping is gated after revocation; no SDK handshake shortcut may reply.
    assert_eq!(ask(rpc(13, "ping", json!({})))["error"]["code"], -32001);
    assert_eq!(
        ask(modern_rpc(14, "ping", json!({})))["error"]["code"],
        -32001
    );
    drop(stdin);
    assert!(child.wait_with_output().unwrap().status.success());
}

#[test]
fn mcp_modern_metadata_is_per_request_and_legacy_shape_is_retained() {
    use agent_workboard::{Store, mcp::Server};
    let mut server = Server::new(Store::open(":memory:").unwrap(), "a".into());
    let mut ask = |request| server.handle(request).unwrap();
    assert_eq!(
        ask(modern_rpc(1, "server/discover", json!({})))["result"]["resultType"],
        "complete"
    );
    assert_eq!(
        ask(rpc(2, "tools/list", json!({})))["error"]["code"],
        -32002
    );
    assert_eq!(
        ask(rpc(
            3,
            "initialize",
            json!({"protocolVersion":"2025-11-25","clientInfo":{},"capabilities":{}})
        ))["result"]["protocolVersion"],
        "2025-11-25"
    );
    assert_eq!(ask(rpc(4, "ping", json!({})))["result"], json!({}));

    let modern_ping = modern_rpc(5, "ping", json!({}));
    for field in ["protocolVersion", "clientCapabilities", "clientInfo"] {
        let key = format!("io.modelcontextprotocol/{field}");
        let mut invalid = modern_ping.clone();
        invalid["params"]["_meta"][&key] = json!(null);
        assert_eq!(ask(invalid)["error"]["code"], -32602, "{field}");
    }
    let mut no_identity = modern_ping.clone();
    no_identity["params"]["_meta"]
        .as_object_mut()
        .unwrap()
        .remove("io.modelcontextprotocol/clientInfo");
    assert_eq!(ask(no_identity)["result"], json!({"resultType":"complete"}));
    let mut unsupported = modern_ping;
    unsupported["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!("2099-01-01");
    let error = ask(unsupported)["error"].clone();
    assert_eq!(error["code"], -32022);
    assert_eq!(error["data"]["requested"], "2099-01-01");
    assert_eq!(error["data"]["supported"][0], "2026-07-28");

    let missing = json!({"uri":"workboard://issues/WB-404"});
    assert_eq!(
        ask(rpc(6, "resources/read", missing.clone()))["error"]["code"],
        -32002
    );
    let response = ask(modern_rpc(7, "resources/read", missing.clone()));
    assert_eq!(response["error"]["code"], -32602, "{response}");
    assert_eq!(response["error"]["data"], missing);
    let unknown = json!({"uri":"workboard://unsupported"});
    assert_eq!(
        ask(modern_rpc(8, "resources/read", unknown.clone()))["error"]["data"],
        unknown
    );
    let rejected = ask(modern_rpc(
        9,
        "tools/call",
        json!({"name":"workboard_execute","arguments":{"op":"project_list","idempotency_key":123}}),
    ));
    assert_eq!(rejected["result"]["resultType"], "complete");
    assert_eq!(rejected["result"]["isError"], true);
    let with_ignored_extension = ask(modern_rpc(
        10,
        "tools/call",
        json!({"name":"workboard_execute","arguments":{"op":"project_list"},"requestState":123}),
    ));
    assert_eq!(with_ignored_extension["result"]["isError"], false);
    let malformed = ask(modern_rpc(
        11,
        "tools/call",
        json!({"name":"workboard_execute","arguments":null}),
    ));
    assert_eq!(malformed["result"]["isError"], true);
    assert_eq!(
        malformed["result"]["structuredContent"]["error"]["code"],
        "invalid"
    );
}

#[test]
fn invalid_rpc_and_oversized_frames_do_not_corrupt_store() {
    use agent_workboard::{
        Store,
        mcp::{Server, serve},
    };
    let mut server = Server::new(Store::open(":memory:").unwrap(), "a".into());
    for value in [
        json!([]),
        json!({"jsonrpc":"1.0","id":1,"method":"ping"}),
        json!({"jsonrpc":"2.0","id":true,"method":"ping"}),
        json!({"jsonrpc":"2.0","id":1,"method":"ping","params":42}),
    ] {
        assert_eq!(server.handle(value).unwrap()["error"]["code"], -32600);
    }
    assert!(
        server
            .handle(json!({"jsonrpc":"2.0","method":"ping"}))
            .is_none()
    );
    let mut out = vec![];
    let frame = vec![b' '; 8 * 1024 * 1024 + 1];
    assert!(serve(std::io::Cursor::new(frame), &mut out, server).is_err());
    assert!(out.is_empty());
}

#[test]
fn stdio_boundary_and_original_request_ids_round_trip() {
    use agent_workboard::{
        Store,
        mcp::{Server, serve},
    };

    // The Workboard limit includes the line ending. A migration must preserve
    // the exact boundary and terminate on an oversized frame, not continue.
    const FRAME_LIMIT: usize = 8 * 1024 * 1024;
    let server = || Server::new(Store::open(":memory:").unwrap(), "a".into());
    let mut frame = rpc(1, "ping", json!({})).to_string().into_bytes();
    frame.resize(FRAME_LIMIT - 1, b' ');
    frame.push(b'\n');
    let mut out = vec![];
    serve(std::io::Cursor::new(&frame), &mut out, server()).unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&out).unwrap()["id"], 1);

    frame.insert(FRAME_LIMIT - 1, b' ');
    writeln!(frame, "{}", rpc(2, "ping", json!({}))).unwrap();
    out.clear();
    assert!(serve(std::io::Cursor::new(&frame), &mut out, server()).is_err());
    assert!(out.is_empty());

    let mut input = Vec::new();
    let ids = [json!("fixture"), json!(7), json!(1.25), json!(u64::MAX)];
    for id in &ids {
        writeln!(
            input,
            "{}",
            json!({"jsonrpc":"2.0","id":id,"method":"ping"})
        )
        .unwrap();
    }
    out.clear();
    serve(std::io::Cursor::new(&input), &mut out, server()).unwrap();
    let received: Vec<Value> = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["id"].clone())
        .collect();
    assert_eq!(received, ids);
}
