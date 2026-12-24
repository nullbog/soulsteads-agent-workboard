use agent_workboard::Store;
use serde_json::{Value, json};
use std::{
    fs::{self, Permissions},
    io::{BufRead, BufReader, Write},
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

const ADMIN: &str = "Synthetic admin phrase only";
const VIEWER: &str = "Synthetic viewer phrase only";
const COOKIE: &str = "__Host-workboard-human";
const BINDING: &str = "X-Workboard-Session-Binding";

fn disposable_root() -> tempfile::TempDir {
    let temp = std::env::temp_dir().canonicalize().unwrap();
    let uid = unsafe { libc::geteuid() };
    let trusted = temp.ancestors().all(|ancestor| {
        let info = ancestor.metadata().unwrap();
        (info.uid() == uid || info.uid() == 0) && info.mode() & 0o022 == 0
    });
    // Default /tmp on Unix is world-writable, so use a disposable directory
    // under HOME for runners without a trusted temporary root.
    let parent = if trusted {
        temp
    } else {
        PathBuf::from(std::env::var_os("HOME").unwrap())
            .canonicalize()
            .unwrap()
    };
    tempfile::Builder::new()
        .prefix("wb-human-")
        .tempdir_in(parent)
        .unwrap()
}

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
struct Board {
    root: tempfile::TempDir,
    key: String,
}
impl Board {
    fn new() -> Self {
        let root = disposable_root();
        fs::create_dir(root.path().join("humans")).unwrap();
        fs::set_permissions(root.path().join("humans"), Permissions::from_mode(0o700)).unwrap();
        let mut store = Store::open(root.path().join("board.sqlite3")).unwrap();
        let mut apply = |op| {
            store
                .execute("reader", serde_json::from_value(op).unwrap())
                .unwrap()
        };
        // Matching names must not let a human impersonate a Workboard agent.
        apply(json!({"op":"agent_register","id":"reader","name":"Agent Reader"}));
        apply(json!({"op":"project_create","key":"QA","name":"QA Project"}));
        apply(
            json!({"op":"issue_create","project":"QA","kind":"task","title":"Synthetic issue","description":"private fixture body"}),
        );
        apply(json!({"op":"comment_add","key":"QA-1","body":"synthetic fixture comment"}));
        let key =
            apply(json!({"op":"api_key_create","agent":"reader","label":"Regression"}))["api_key"]
                .as_str()
                .unwrap()
                .to_owned();
        Self { root, key }
    }
    fn path(&self) -> &Path {
        self.root.path()
    }
    fn cli(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_soulsteads-workboard"));
        command
            .args(["--db"])
            .arg(self.path().join("board.sqlite3"))
            .arg("--human-auth-dir")
            .arg(self.path().join("humans"))
            .env_remove("WORKBOARD_API_KEY")
            .env_remove("WORKBOARD_ACTIVITY_ADMIN_KEY_SHA256")
            .env_remove("WORKBOARD_DASHBOARD_VIEWER_KEY_SHA256");
        command
    }
    fn account(&self, args: &[&str], secrets: &str) -> Output {
        let mut child = self
            .cli()
            .arg("accounts")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(secrets.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }
    fn ok(&self, args: &[&str], secrets: &str) {
        let result = self.account(args, secrets);
        assert!(
            result.status.success(),
            "{args:?}: {} {}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }
    fn bootstrap(&self) {
        self.ok(&["bootstrap", "operator"], &format!("{ADMIN}\n"));
    }
    fn db(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(self.path().join("humans/accounts.sqlite3")).unwrap()
    }
    fn start(&self) -> (Server, Client) {
        self.start_with(&["--human-dev-allow-http-loopback"])
    }
    fn start_with(&self, options: &[&str]) -> (Server, Client) {
        self.start_configured(options, false)
    }
    fn start_configured(&self, options: &[&str], enable_private: bool) -> (Server, Client) {
        let mut proc = Server(
            self.cli()
                .env(
                    "WORKBOARD_ENABLE_PRIVATE_PROJECTS",
                    if enable_private { "1" } else { "0" },
                )
                .args(["web", "--listen", "127.0.0.1:0"])
                .args(options)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let stderr = proc.0.stderr.take().unwrap();
        let (send, recv) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if let Some(origin) = line
                    .split_whitespace()
                    .find(|word| word.starts_with("http://127.0.0.1:"))
                {
                    let _ = send.send(origin.to_string());
                }
            }
        });
        let origin = recv
            .recv_timeout(Duration::from_secs(15))
            .expect("loopback server did not report readiness");
        (
            proc,
            Client {
                origin,
                http: ureq::Agent::config_builder()
                    .proxy(None)
                    .http_status_as_error(false)
                    .timeout_global(Some(Duration::from_secs(15)))
                    .build()
                    .into(),
            },
        )
    }
}
struct Client {
    origin: String,
    http: ureq::Agent,
}
#[derive(Debug, PartialEq)]
struct BrowserSession {
    cookie: String,
    binding: String,
}
impl Client {
    fn get(&self, path: &str, cookie: &str) -> ureq::http::Response<ureq::Body> {
        self.get_with(path, cookie, None)
    }
    fn get_with(
        &self,
        path: &str,
        cookie: &str,
        binding: Option<&str>,
    ) -> ureq::http::Response<ureq::Body> {
        let mut request = self
            .http
            .get(format!("{}{path}", self.origin))
            .header("Cookie", cookie);
        if let Some(binding) = binding {
            request = request.header(BINDING, binding);
        }
        request.call().unwrap()
    }
    fn read(&self, path: &str, session: &BrowserSession) -> ureq::http::Response<ureq::Body> {
        self.get_with(path, &session.cookie, Some(&session.binding))
    }
    fn logout(
        &self,
        origin: &str,
        cookie: &str,
        binding: Option<&str>,
    ) -> ureq::http::Response<ureq::Body> {
        let mut request = self
            .http
            .post(format!("{}/api/human/logout", self.origin))
            .header("Origin", origin)
            .header("Cookie", cookie);
        if let Some(binding) = binding {
            request = request.header(BINDING, binding);
        }
        request.send_empty().unwrap()
    }
    fn sign_in(&self, username: &str, password: &str) -> BrowserSession {
        self.replace_session(username, password, "")
    }
    fn replace_session(&self, username: &str, password: &str, previous: &str) -> BrowserSession {
        let reply = self.post(
            "/api/human/login",
            &self.origin,
            previous,
            json!({"username":username,"password":password}),
        );
        let cookie = cookie(&reply);
        let reply = body(reply);
        let discovery = body(self.get("/api/human/session", &cookie));
        assert_eq!(discovery, reply);
        assert!(discovery.get("human").is_none());
        let binding = reply["binding"].as_str().unwrap().to_owned();
        BrowserSession { cookie, binding }
    }
    fn post(
        &self,
        path: &str,
        origin: &str,
        cookie: &str,
        body: Value,
    ) -> ureq::http::Response<ureq::Body> {
        self.http
            .post(format!("{}{path}", self.origin))
            .header("Origin", origin)
            .header("Cookie", cookie)
            .header("Content-Type", "application/json")
            .send(body.to_string())
            .unwrap()
    }
    fn login(&self, username: &str, password: &str) -> ureq::http::Response<ureq::Body> {
        self.post(
            "/api/human/login",
            &self.origin,
            "",
            json!({"username":username,"password":password}),
        )
    }
}
fn body(mut response: ureq::http::Response<ureq::Body>) -> Value {
    serde_json::from_str(&response.body_mut().read_to_string().unwrap()).unwrap()
}
fn cookie(response: &ureq::http::Response<ureq::Body>) -> String {
    assert_eq!(response.status(), 200);
    let header = response.headers()["Set-Cookie"].to_str().unwrap();
    for attribute in [
        "Path=/",
        "HttpOnly",
        "SameSite=Strict",
        "Secure",
        "Max-Age=28800",
    ] {
        assert!(header.split(';').skip(1).any(|p| p.trim() == attribute));
    }
    let cookie = header.split(';').next().unwrap();
    assert!(cookie.starts_with(&format!("{COOKIE}=")));
    cookie.to_string()
}

#[test]
fn denied_board_commands_do_not_wait_for_a_board_writer() {
    let board = Board::new();
    board.bootstrap();
    const OPERATOR: &str = "Synthetic board operator phrase only";
    board.ok(
        &["--as", "operator", "create", "reader", "board-operator"],
        &format!("{ADMIN}\n{OPERATOR}\n"),
    );
    board.ok(
        &["--as", "operator", "create", "observer", "board-viewer"],
        &format!("{ADMIN}\n{VIEWER}\n"),
    );
    let (_server, http) = board.start();
    let viewer = http.sign_in("observer", VIEWER);
    let expired = http.sign_in("reader", OPERATOR);
    assert_eq!(http.read("/api/human/session", &expired).status(), 200);
    assert_eq!(
        board
            .db()
            .execute(
                "UPDATE sessions SET expires_at=1 WHERE username='reader'",
                []
            )
            .unwrap(),
        1
    );
    let post = |session: &BrowserSession, data: &str| {
        http.http
            .post(format!("{}/api/human/commands", http.origin))
            .header("Origin", &http.origin)
            .header("Content-Type", "application/json")
            .header("Cookie", &session.cookie)
            .header(BINDING, &session.binding)
            .send(data)
            .unwrap()
    };
    let data = r#"{"op":"comment_add","key":"QA-1","body":"Writer reservation probe"}"#;
    let mut independent = rusqlite::Connection::open(board.path().join("board.sqlite3")).unwrap();
    let writer = independent
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    let mut results = Vec::new();
    for (label, session, data, expected) in [
        ("ordinary viewer", &viewer, data, 403),
        ("expired operator", &expired, data, 401),
        ("ordinary viewer with invalid JSON", &viewer, "{", 403),
    ] {
        let start = Instant::now();
        let status = post(session, data).status().as_u16();
        let elapsed = start.elapsed();
        println!("While holding board writer: {label} returned {status} in {elapsed:?}");
        results.push((label, status, expected, elapsed));
    }
    writer.rollback().unwrap();
    let live = http.sign_in("reader", OPERATOR);
    let accepted = post(&live, data);
    assert_eq!(accepted.status(), 200);
    assert_eq!(body(accepted)["actor"], "human:reader");
    println!("After release: live operator returned 200 as human:reader");
    for (label, actual, expected, elapsed) in results {
        assert_eq!(actual, expected, "{label} after {elapsed:?}");
        assert!(elapsed < Duration::from_secs(3), "{label} took {elapsed:?}");
    }
}

#[test]
fn named_operator_manages_roster_without_keys_or_resurrecting_work_claims() {
    let board = Board::new();
    board.bootstrap();
    board.ok(
        &["--as", "operator", "create", "reader", "board-operator"],
        &format!("{ADMIN}\n{VIEWER}\n"),
    );
    board.ok(
        &["--as", "operator", "create", "observer", "board-viewer"],
        &format!("{ADMIN}\n{VIEWER}\n"),
    );
    let mut local = Store::open(board.path().join("board.sqlite3"))
        .unwrap()
        .allow_private_project_creation();
    let private = local
        .execute_with_api_key(
            &board.key,
            None,
            serde_json::from_value(json!({"op":"project_create_private","name":"Private claims"}))
                .unwrap(),
        )
        .unwrap()
        .0;
    let project = private["key"].as_str().unwrap();
    let (_server, http) = board.start();
    let operator = http.sign_in("reader", VIEWER);
    let viewer = http.sign_in("observer", VIEWER);
    let admin = http.sign_in("operator", ADMIN);
    let send = |session: &BrowserSession, key: &str, value: &Value, origin: &str, binding: &str| {
        http.http
            .post(format!("{}/api/human/commands", http.origin))
            .header("Origin", origin)
            .header("Content-Type", "application/json")
            .header("Cookie", &session.cookie)
            .header(BINDING, binding)
            .header("Idempotency-Key", key)
            .send(value.to_string())
            .unwrap()
    };
    let operate =
        |key: &str, value: Value| send(&operator, key, &value, &http.origin, &operator.binding);
    let register = json!({"op":"agent_register","id":"roster-fixture","name":"Roster Fixture","capabilities":["inspect"]});
    let deactivate = json!({"op":"agent_set_active","id":"reader","active":false});
    for command in [&register, &deactivate] {
        for session in [&viewer, &admin] {
            assert_eq!(
                send(session, "denied", command, &http.origin, &session.binding).status(),
                403
            );
        }
        assert_eq!(
            send(
                &operator,
                "denied",
                command,
                "http://127.0.0.1:1",
                &operator.binding
            )
            .status(),
            403
        );
        assert_eq!(
            send(&operator, "denied", command, &http.origin, &viewer.binding).status(),
            401
        );
    }
    let fresh = || Store::open(board.path().join("board.sqlite3")).unwrap();
    let read = |value| {
        fresh()
            .execute("reader", serde_json::from_value(value).unwrap())
            .unwrap()
    };
    let original_keys = read(json!({"op":"api_key_list"}));
    for command in [
        json!({"op":"api_key_create","agent":"reader","label":"denied"}),
        json!({"op":"api_key_list"}),
        json!({"op":"api_key_revoke","id":original_keys[0]["id"]}),
        json!({"op":"issue_claim","project":project}),
    ] {
        assert_eq!(operate("not-allowed", command).status(), 403);
    }
    assert_eq!(
        operate(
            "bad-id",
            json!({"op":"agent_register","id":"human:reader","name":"Not an agent"})
        )
        .status(),
        400
    );
    let registered = operate("register", register.clone());
    let status = registered.status();
    let receipt = body(registered);
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(
        receipt,
        json!({"id":"roster-fixture","name":"Roster Fixture","capabilities":["inspect"],"active":true})
    );
    assert_eq!(operate("duplicate", register.clone()).status(), 409);
    let replay = operate("register", register);
    assert_eq!(replay.headers()["idempotent-replayed"], "true");
    assert_eq!(body(replay), receipt);

    let worker = |command: Value| {
        http.http
            .post(format!("{}/api/commands", http.origin))
            .header("Authorization", format!("Bearer {}", board.key))
            .header("Content-Type", "application/json")
            .send(command.to_string())
            .unwrap()
    };
    assert_eq!(
        worker(deactivate.clone()).status(),
        403,
        "private activation must still fence machine status changes"
    );
    let issue = body(worker(
        json!({"op":"issue_create","project":project,"kind":"task","title":"Claim must stay fenced"}),
    ));
    let key = issue["key"].as_str().unwrap();
    assert_eq!(
        worker(json!({"op":"issue_transition","key":key,"expected_revision":issue["revision"],"state":"ready"})).status(),
        200
    );
    let claim = body(worker(
        json!({"op":"issue_claim","project":project,"key":key,"lease_seconds":900}),
    ))["claimed"]
        .clone();
    let lease = claim["lease"]["token"].as_str().unwrap();
    let heartbeat = || worker(json!({"op":"issue_heartbeat","key":key,"lease_token":lease}));
    let disabled = operate("disable", deactivate);
    assert_eq!(disabled.status(), 200);
    assert_eq!(body(disabled)["active"], false);
    assert_eq!(heartbeat().status(), 401);
    let enabled = operate(
        "enable",
        json!({"op":"agent_set_active","id":"reader","active":true}),
    );
    assert_eq!(enabled.status(), 200);
    assert_eq!(body(enabled)["active"], true);
    assert_eq!(heartbeat().status(), 409);
    let work_path = format!("/api/issues/{key}");
    assert_eq!(http.read(&work_path, &viewer).status(), 404);
    let live_issue = body(http.read(&work_path, &operator));
    assert_eq!(live_issue["issue"]["assignee"], "reader");
    assert_eq!(live_issue["issue"]["state"], "in_progress");
    assert_eq!(
        live_issue["issue"]["revision"],
        claim["revision"].as_i64().unwrap() + 1
    );
    // A rollback can reach the Unix epoch, the earliest time accepted by
    // the store clock. Check the persisted lease against that boundary
    // without changing the host clock.
    let earliest_supported_time = 0;
    let expires = live_issue["issue"]["lease"]["expires_at"].as_i64().unwrap();
    assert!(
        expires <= earliest_supported_time,
        "retired claim could become live again at epoch: expiry {expires}"
    );
    assert!(!live_issue.to_string().contains(lease));
    let private_events = body(http.read(&format!("{work_path}/events"), &operator));
    assert!(private_events["items"].as_array().unwrap().iter().any(|event|
        event["action"] == "claim_invalidated" && event["actor"] == "human:reader"));
    let reclaimed = body(worker(
        json!({"op":"issue_claim","project":project,"key":key}),
    ))["claimed"]
        .clone();
    let next_lease = reclaimed["lease"]["token"].as_str().unwrap();
    assert_ne!(next_lease, lease);

    // Legacy local status changes leave the claim alone. Give the disposable
    // fixture an ordinary expired (but still positive) deadline so this also
    // covers claims that appear expired before a later clock rollback.
    let synthetic_deadline = 1;
    let fixture = rusqlite::Connection::open(board.path().join("board.sqlite3")).unwrap();
    assert_eq!(
        fixture
            .execute(
                "UPDATE issues SET doc=json_set(doc,'$.lease.expires_at',?1) WHERE id=?2",
                rusqlite::params![synthetic_deadline, key],
            )
            .unwrap(),
        1
    );
    local
        .execute(
            "roster-fixture",
            serde_json::from_value(json!({"op":"agent_set_active","id":"reader","active":false}))
                .unwrap(),
        )
        .unwrap();
    let after_local = body(http.read(&work_path, &operator));
    assert_eq!(
        after_local["issue"]["lease"]["expires_at"],
        synthetic_deadline
    );
    assert_eq!(
        operate(
            "enable-after-local",
            json!({"op":"agent_set_active","id":"reader","active":true})
        )
        .status(),
        200
    );
    assert_eq!(
        worker(json!({"op":"issue_heartbeat","key":key,"lease_token":next_lease})).status(),
        409
    );
    let after_activation = body(http.read(&work_path, &operator));
    let expires = after_activation["issue"]["lease"]["expires_at"]
        .as_i64()
        .unwrap();
    assert!(
        expires <= earliest_supported_time,
        "legacy claim could become live again at epoch: expiry {expires}"
    );
    assert_eq!(after_activation["issue"]["assignee"], "reader");
    assert_eq!(after_activation["issue"]["state"], "in_progress");

    assert_eq!(
        read(json!({"op":"agent_list"})),
        json!([
            {"id":"reader","name":"Agent Reader","capabilities":[],"active":true}, receipt
        ])
    );
    assert_eq!(read(json!({"op":"api_key_list"})), original_keys);
    let events = read(json!({"op":"events"}));
    let actions: Vec<_> = events
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["actor"] == "human:reader")
        .map(|event| event["action"].as_str().unwrap())
        .collect();
    assert_eq!(
        actions,
        [
            "agent_registered",
            "agent_active_changed",
            "agent_active_changed",
            "agent_active_changed"
        ]
    );
}

#[test]
fn named_board_operator_edits_private_work_without_becoming_the_worker() {
    let board = Board::new();
    board.bootstrap();
    const OPERATOR: &str = "Synthetic board operator phrase only";
    board.ok(
        &["--as", "operator", "create", "reader", "board-operator"],
        &format!("{ADMIN}\n{OPERATOR}\n"),
    );
    board.ok(
        &["--as", "operator", "create", "observer", "board-viewer"],
        &format!("{ADMIN}\n{VIEWER}\n"),
    );
    let mut store = Store::open(board.path().join("board.sqlite3"))
        .unwrap()
        .allow_private_project_creation();
    let mut worker = |value| {
        store
            .execute_with_api_key(&board.key, None, serde_json::from_value(value).unwrap())
            .unwrap()
            .0
    };
    let private = worker(json!({"op":"project_create_private","name":"Restricted plans"}));
    let project = private["key"].as_str().unwrap();
    let issue = worker(
        json!({"op":"issue_create","project":project,"kind":"task","title":"Private work","assignee":"reader"}),
    );
    let key = issue["key"].as_str().unwrap();
    worker(
        json!({"op":"issue_transition","key":key,"state":"ready","expected_revision":issue["revision"]}),
    );
    let claimed = worker(json!({"op":"issue_claim","project":project,"key":key}));
    let claim = &claimed["claimed"];
    let lease = claim["lease"]["token"].as_str().unwrap();
    let (_server, http) = board.start();
    let admin = http.sign_in("operator", ADMIN);
    let viewer = http.sign_in("observer", VIEWER);
    let operator = http.sign_in("reader", OPERATOR);
    let overview = body(http.read(&format!("/api/overview?project={project}"), &operator));
    assert_eq!(overview["projects"][1]["key"], project, "{overview}");
    let issue_path = format!("/api/issues/{key}");
    let detail = body(http.read(&issue_path, &operator));
    assert_eq!(detail["issue"]["key"], key);
    assert!(detail["issue"]["lease"]["expires_at"].is_number());
    assert!(!detail.to_string().contains(lease));
    assert_eq!(http.read(&issue_path, &viewer).status(), 404);
    assert_eq!(http.read(&issue_path, &admin).status(), 403);
    let send = |session: &BrowserSession,
                origin: Option<&str>,
                binding: &str,
                replay: &str,
                value: &Value| {
        let mut request = http
            .http
            .post(format!("{}/api/human/commands", http.origin))
            .header("Content-Type", "application/json")
            .header("Cookie", &session.cookie)
            .header(BINDING, binding)
            .header("Idempotency-Key", replay);
        if let Some(origin) = origin {
            request = request.header("Origin", origin);
        }
        request.send(value.to_string()).unwrap()
    };
    let comment = json!({"op":"comment_add","key":key,"body":"Operator's private note"});
    // Both legacy comments and their derived search state must survive the
    // first named human comment's backwards-compatible table expansion.
    let query = json!({"op":"issue_search","query":"\"synthetic fixture comment\""});
    let prior_search = worker(query.clone());
    assert_eq!(prior_search["total"], 1);
    for session in [&viewer, &admin] {
        assert_eq!(
            send(
                session,
                Some(&http.origin),
                &session.binding,
                "note",
                &comment
            )
            .status(),
            403
        );
    }
    assert_eq!(
        send(&operator, None, &operator.binding, "note", &comment).status(),
        403
    );
    assert_eq!(
        send(
            &operator,
            Some("http://127.0.0.1:1"),
            &operator.binding,
            "note",
            &comment
        )
        .status(),
        403
    );
    assert_eq!(
        send(
            &operator,
            Some(&http.origin),
            &viewer.binding,
            "note",
            &comment
        )
        .status(),
        401
    );
    assert_eq!(
        http.post(
            "/api/commands",
            &http.origin,
            &operator.cookie,
            comment.clone()
        )
        .status(),
        401
    );
    for command in [
        json!({"op":"issue_release","key":key,"lease_token":lease}),
        json!({"op":"api_key_create","agent":"reader","label":"denied"}),
    ] {
        assert_eq!(
            send(
                &operator,
                Some(&http.origin),
                &operator.binding,
                "not-allowed",
                &command
            )
            .status(),
            403
        );
    }
    let cross_link = json!({"op":"link_add","source":key,"target":"QA-1","kind":"relates_to"});
    assert_eq!(
        send(
            &operator,
            Some(&http.origin),
            &operator.binding,
            "cross-link",
            &cross_link
        )
        .status(),
        400
    );
    let cancel = json!({"op":"issue_transition","key":key,"expected_revision":claim["revision"],"state":"canceled"});
    assert_eq!(
        send(
            &operator,
            Some(&http.origin),
            &operator.binding,
            "cancel",
            &cancel
        )
        .status(),
        409
    );
    let receipt = send(
        &operator,
        Some(&http.origin),
        &operator.binding,
        "note",
        &comment,
    );
    let status = receipt.status();
    let persisted = body(receipt);
    assert_eq!(status, 200, "{persisted}");
    assert_eq!(persisted["actor"], "human:reader");
    let replay = send(
        &operator,
        Some(&http.origin),
        &operator.binding,
        "note",
        &comment,
    );
    assert_eq!(replay.status(), 200);
    assert_eq!(&replay.headers()["idempotent-replayed"], "true");
    let events = body(http.read(&format!("{issue_path}/events"), &operator));
    let notes: Vec<_> = events["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["action"] == "comment_added")
        .collect();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0]["actor"], "human:reader");
    assert_eq!(worker(query), prior_search);
    let public_comment = json!({"op":"comment_add","key":"QA-1","body":"uniqueoperatorlexeme"});
    let public = send(
        &operator,
        Some(&http.origin),
        &operator.binding,
        "public-note",
        &public_comment,
    );
    assert_eq!(public.status(), 200);
    assert_eq!(body(public)["actor"], "human:reader");
    assert_eq!(
        worker(json!({"op":"issue_search","query":"uniqueoperatorlexeme"}))["total"],
        1
    );
    let worker_readback = worker(json!({"op":"issue_get","key":key}));
    assert_eq!(worker_readback["issue"]["revision"], claim["revision"]);
    assert_eq!(worker_readback["issue"]["lease"]["token"], lease);
    let assignment = json!({"op":"issue_assign","key":key,"expected_revision":claim["revision"],"assignee":"reader"});
    assert_eq!(
        send(
            &operator,
            Some(&http.origin),
            &operator.binding,
            "requeue",
            &assignment
        )
        .status(),
        409
    );
    let submission = worker(
        json!({"op":"issue_submit","key":key,"expected_revision":claim["revision"],
        "lease_token":lease,"summary":"Worker evidence","evidence":[{"reference":"fixture","summary":"Independent review needed"}]}),
    );
    let approval = json!({"op":"issue_review","key":key,"expected_revision":submission["revision"],
        "submission_id":submission["submission"]["id"],"approved":true,"note":"Cannot review under matching name"});
    assert_eq!(
        send(
            &operator,
            Some(&http.origin),
            &operator.binding,
            "self-review",
            &approval
        )
        .status(),
        409
    );
    let done = json!({"op":"issue_transition","key":key,"expected_revision":submission["revision"],"state":"done"});
    assert_eq!(
        send(
            &operator,
            Some(&http.origin),
            &operator.binding,
            "premature-closure",
            &done
        )
        .status(),
        409
    );
    let unresolved = worker(json!({"op":"issue_get","key":key}));
    assert_eq!(unresolved["issue"]["state"], "in_review");
    assert!(unresolved["issue"]["review"].is_null());
    let replacement = http.replace_session("reader", OPERATOR, &operator.cookie);
    assert_eq!(
        send(
            &replacement,
            Some(&http.origin),
            &operator.binding,
            "note",
            &comment
        )
        .status(),
        401
    );
    assert_eq!(
        send(
            &operator,
            Some(&http.origin),
            &operator.binding,
            "note",
            &comment
        )
        .status(),
        401
    );
    board.ok(
        &["--as", "operator", "set-role", "reader", "board-viewer"],
        &format!("{ADMIN}\n"),
    );
    assert_eq!(
        send(
            &replacement,
            Some(&http.origin),
            &replacement.binding,
            "note",
            &comment
        )
        .status(),
        401
    );
    assert_eq!(http.read(&issue_path, &replacement).status(), 401);
}

#[test]
fn operator_manages_restricted_membership_without_widening_machine_or_observer_scope() {
    let board = Board::new();
    board.bootstrap();
    let (_old_server, old_http) = board.start();
    let old_admin = old_http.sign_in("operator", ADMIN);
    board.ok(
        &["--as", "operator", "create", "planner", "board-operator"],
        &format!("{ADMIN}\n{VIEWER}\n"),
    );
    assert_eq!(
        old_http.read("/api/human/accounts", &old_admin).status(),
        200
    );
    let mut store = Store::open(board.path().join("board.sqlite3")).unwrap();
    store
        .execute(
            "reader",
            serde_json::from_value(
                json!({"op":"agent_register","id":"scoped","name":"Scoped worker"}),
            )
            .unwrap(),
        )
        .unwrap();
    let worker_key = store
        .execute(
            "reader",
            serde_json::from_value(
                json!({"op":"api_key_create","agent":"scoped","label":"Synthetic scoped control"}),
            )
            .unwrap(),
        )
        .unwrap()["api_key"]
        .as_str()
        .unwrap()
        .to_owned();
    let private = json!({"op":"project_create_private_for","name":"Board operator private project","owner":"reader"});
    let send = |http: &Client, session: &BrowserSession, key: &str, value: &Value| {
        http.http
            .post(format!("{}/api/human/commands", http.origin))
            .header("Content-Type", "application/json")
            .header("Cookie", &session.cookie)
            .header("Origin", &http.origin)
            .header(BINDING, &session.binding)
            .header("Idempotency-Key", key)
            .send(value.to_string())
            .unwrap()
    };
    let old_login = old_http.sign_in("planner", VIEWER);
    assert_eq!(
        send(&old_http, &old_login, "private-create", &private).status(),
        400
    );
    let (_server, http) = board.start_configured(&["--human-dev-allow-http-loopback"], true);
    let operator = http.sign_in("planner", VIEWER);
    let reply = send(&http, &operator, "private-create", &private);
    let status = reply.status();
    let result = body(reply);
    assert_eq!(status, 200, "{result}");
    let project = result["key"].as_str().unwrap();
    assert_eq!(result["owner"], "reader");
    let replay = send(&http, &operator, "private-create", &private);
    assert_eq!(replay.status(), 200);
    assert_eq!(&replay.headers()["idempotent-replayed"], "true");
    assert_eq!(body(replay)["key"], project);
    let get = |token: &str, path: &str| {
        http.http
            .get(format!("{}{path}", http.origin))
            .header("Authorization", format!("Bearer {token}"))
            .call()
            .unwrap()
    };
    let scope = format!("/api/overview?project={project}");
    assert_eq!(get(&board.key, &scope).status(), 200);
    assert_eq!(get(&worker_key, &scope).status(), 404);
    let attempt = json!({"op":"issue_create","project":project,"title":"Restricted issue","kind":"task","assignee":"scoped"});
    assert_eq!(send(&http, &operator, "create", &attempt).status(), 400);
    let grant = json!({"op":"project_member_grant","project":project,"agent":"scoped"});
    assert_eq!(send(&http, &operator, "grant", &grant).status(), 200);
    assert_eq!(get(&worker_key, &scope).status(), 200);
    let receipt = send(&http, &operator, "create", &attempt);
    assert_eq!(receipt.status(), 200);
    assert_eq!(body(receipt)["assignee"], "scoped");
    let remove_owner = json!({"op":"project_member_revoke","project":project,"agent":"reader"});
    assert_eq!(
        send(&http, &operator, "remove-owner", &remove_owner).status(),
        400
    );
    let revoke = json!({"op":"project_member_revoke","project":project,"agent":"scoped"});
    assert_eq!(send(&http, &operator, "revoke", &revoke).status(), 200);
    assert_eq!(get(&worker_key, &scope).status(), 404);
    let state = body(http.read(&scope, &operator));
    assert_eq!(state["project_members"], json!([]));
    let activity = &state["activity"]["items"];
    assert_eq!(activity[0]["action"], "project_member_revoked");
    assert_eq!(activity[0]["actor"], "human:planner");
    assert_eq!(activity[1]["action"], "issue_created");
    assert_eq!(activity[2]["action"], "project_member_granted");
    assert_eq!(activity[3]["action"], "private_project_created");
    let machine = http
        .http
        .post(format!("{}/api/commands", http.origin))
        .header("Authorization", format!("Bearer {}", board.key))
        .header("Content-Type", "application/json")
        .send(private.to_string())
        .unwrap();
    assert_eq!(machine.status(), 422);
    let mixed = http
        .http
        .post(format!("{}/api/human/commands", http.origin))
        .header("Authorization", format!("Bearer {}", board.key))
        .header("Content-Type", "application/json")
        .header("Cookie", &operator.cookie)
        .header("Origin", &http.origin)
        .header(BINDING, &operator.binding)
        .send(grant.to_string())
        .unwrap();
    assert_eq!(mixed.status(), 403);
    assert_eq!(get(&worker_key, &scope).status(), 404);
}

#[test]
fn human_web_requires_explicit_browser_origin() {
    let board = Board::new();
    board.bootstrap();
    let first_line = |options: &[&str]| {
        let (output, write) = std::io::pipe().unwrap();
        let mut server = Server(
            board
                .cli()
                .args(["web", "--listen", "127.0.0.1:0"])
                .args(options)
                .stdout(write.try_clone().unwrap())
                .stderr(write)
                .spawn()
                .unwrap(),
        );
        let (send, recv) = mpsc::channel();
        std::thread::spawn(move || {
            let mut line = String::new();
            BufReader::new(output).read_line(&mut line).unwrap();
            let _ = send.send(line);
        });
        let result = recv.recv_timeout(Duration::from_secs(10)).unwrap();
        if !result.starts_with("Agent Workboard") {
            assert!(!server.0.wait().unwrap().success(), "{result}");
        }
        result
    };
    let default = first_line(&[]);
    assert!(
        default.contains("--human-origin") && !default.contains("Agent Workboard"),
        "{default}"
    );
    for origin in [
        "http://board.example.test",
        "https://localhost",
        "https://127.0.0.1",
        "https://127.1",
        "https://board.example.test/",
        "https://board.example.test:08443",
    ] {
        let result = first_line(&["--human-origin", origin]);
        assert!(
            !result.contains("Agent Workboard"),
            "accepted {origin}: {result}"
        );
    }
    for options in [
        &["--human-origin", "https://board.example.test"][..],
        &["--human-dev-allow-http-loopback"][..],
    ] {
        let result = first_line(options);
        assert!(result.contains("Agent Workboard"), "{result}");
    }
    let conflict = first_line(&[
        "--human-origin",
        "https://board.example.test",
        "--human-dev-allow-http-loopback",
    ]);
    assert!(conflict.contains("cannot be used with"), "{conflict}");

    let (_server, client) = board.start_with(&["--human-origin", "https://board.example.test"]);
    assert_eq!(client.login("operator", ADMIN).status(), 403);
    let proxied_login = client
        .http
        .post(format!("{}/api/human/login", client.origin))
        .header("Host", "board.example.test")
        .header("Origin", "https://board.example.test")
        .header("Content-Type", "application/json")
        .send(json!({"username":"operator","password":ADMIN}).to_string())
        .unwrap();
    assert_eq!(proxied_login.status(), 200);
}

#[test]
fn human_stale_binding_cannot_read_or_log_out_replacement() {
    let board = Board::new();
    board.bootstrap();
    let (_server, client) = board.start();
    let old = client.sign_in("operator", ADMIN);
    let replacement = client.replace_session("operator", ADMIN, &old.cookie);
    assert_ne!(old.binding, replacement.binding);
    assert!(!replacement.cookie.contains(&replacement.binding));
    for path in ["/api/human/session", "/api/human/accounts"] {
        assert_eq!(
            client
                .get_with(path, &replacement.cookie, Some(&old.binding))
                .status(),
            401,
            "stale tab must not read {path}"
        );
        assert_eq!(
            client
                .get_with(path, "", Some(&replacement.binding))
                .status(),
            401,
            "binding alone is not a credential"
        );
        assert_eq!(client.read(path, &old).status(), 401);
        assert_eq!(client.read(path, &replacement).status(), 200);
    }
    assert_eq!(
        client
            .get("/api/human/accounts", &replacement.cookie)
            .status(),
        401
    );
    for (cookie, binding) in [
        (&replacement.cookie, Some(old.binding.as_str())),
        (&replacement.cookie, None),
        (&old.cookie, Some(old.binding.as_str())),
    ] {
        let denied = client.logout(&client.origin, cookie, binding);
        assert_eq!(denied.status(), 401);
        assert!(denied.headers().get("Set-Cookie").is_none());
        assert_eq!(
            client.read("/api/human/accounts", &replacement).status(),
            200
        );
    }
    assert_eq!(
        client
            .logout(
                &client.origin,
                &replacement.cookie,
                Some(&replacement.binding)
            )
            .status(),
        204
    );
    assert_eq!(
        client.read("/api/human/accounts", &replacement).status(),
        401
    );
}

#[test]
fn named_viewer_signs_in_reads_the_existing_board_and_logs_out() {
    let board = Board::new();
    board.bootstrap();
    board.ok(
        &["create", "--as", "operator", "reader", "board-viewer"],
        &format!("{ADMIN}\n{VIEWER}\n"),
    );
    let (_server, client) = board.start();
    assert_eq!(client.get("/api/overview", "").status(), 401);
    assert_eq!(client.login("reader", "incorrect password").status(), 401);
    let session = client.sign_in("reader", VIEWER);
    let identity = body(client.read("/api/session", &session));
    assert_eq!(
        identity,
        json!({"human":{"username":"reader","role":"board_viewer"}})
    );
    let human = client.read("/api/overview?project=QA", &session);
    let agent = client
        .http
        .get(format!("{}/api/overview?project=QA", client.origin))
        .header("Authorization", format!("Bearer {}", board.key))
        .call()
        .unwrap();
    assert_eq!(human.status(), 200);
    assert_eq!(client.get("/api/overview", &session.cookie).status(), 401);
    assert_eq!(agent.status(), 200);
    let (human, agent) = (body(human), body(agent));
    assert_eq!(human["issues"], agent["issues"]);
    assert_eq!(human["issues"][0]["title"], "Synthetic issue");
    for path in [
        "/api/issues/QA-1",
        "/api/issues/QA-1/comments",
        "/api/issues/QA-1/events",
        "/api/activity?project=QA",
    ] {
        assert_eq!(client.read(path, &session).status(), 200, "{path}");
        assert_eq!(client.get(path, &session.cookie).status(), 401, "{path}");
    }
    for path in [
        "/api/admin/activity",
        "/api/schema",
        "/api/events/stream",
        "/api/human/activity",
        "/api/human/accounts",
    ] {
        assert!(
            matches!(client.read(path, &session).status().as_u16(), 401 | 403),
            "{path}"
        );
    }
    for op in [
        json!({"op":"agent_list"}),
        json!({"op":"issue_create","project":"QA","kind":"task","title":"must not appear"}),
        json!({"op":"api_key_list"}),
        json!({"op":"webhook_list"}),
    ] {
        assert_eq!(
            client
                .post("/api/commands", &client.origin, &session.cookie, op)
                .status(),
            401
        );
    }
    assert_eq!(
        body(client.read("/api/overview?project=QA", &session))["issues"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        client
            .logout(
                "https://different.invalid",
                &session.cookie,
                Some(&session.binding)
            )
            .status(),
        403
    );
    assert_eq!(client.read("/api/session", &session).status(), 200);
    let logout = client.logout(&client.origin, &session.cookie, Some(&session.binding));
    assert_eq!(logout.status(), 204);
    let replacement = client.sign_in("reader", VIEWER);
    assert_eq!(client.read("/api/session", &replacement).status(), 200);
    // A logout response delivered after sign-in must not replace its cookie.
    assert!(!logout.headers().contains_key("Set-Cookie"));
    assert_eq!(client.read("/api/session", &session).status(), 401);
}

#[test]
fn account_lifecycle_revokes_sessions_and_roles_are_not_hierarchical() {
    let board = Board::new();
    board.bootstrap();
    board.ok(
        &["create", "--as", "operator", "reader", "activity-reader"],
        &format!("{ADMIN}\n{VIEWER}\n"),
    );
    assert!(
        !board
            .account(&["list", "--as", "reader"], VIEWER)
            .status
            .success()
    );
    assert!(
        !board
            .account(
                &["list", "--as", "operator"],
                "Synthetic wrong admin phrase"
            )
            .status
            .success()
    );
    assert!(
        !board
            .account(&["disable", "--as", "operator", "operator"], ADMIN)
            .status
            .success()
    );
    assert!(
        !board
            .account(
                &["set-role", "--as", "operator", "operator", "board-viewer"],
                ADMIN
            )
            .status
            .success()
    );
    let (server, client) = board.start();
    let admin = client.sign_in("operator", ADMIN);
    let reader1 = client.sign_in("reader", VIEWER);
    let reader2 = client.sign_in("reader", VIEWER);
    assert_ne!(reader1, reader2);
    let roster = body(client.read("/api/human/accounts", &admin));
    assert_eq!(
        roster,
        json!({"accounts":[{"username":"operator","role":"account_admin","enabled":true},{"username":"reader","role":"activity_reader","enabled":true}]})
    );
    let metadata = body(client.read("/api/human/activity", &reader1));
    let events = metadata["events"].as_array().unwrap();
    assert!(
        events
            .iter()
            .any(|event| event["action"] == "issue_created" && event["actor"] == "reader")
    );
    assert!(events.iter().all(|event| event.get("data").is_none()));
    assert!(!metadata.to_string().contains("private fixture body"));
    assert!(!metadata.to_string().contains("synthetic fixture comment"));
    for (session, denied) in [
        (&admin, "/api/human/activity"),
        (&reader1, "/api/human/accounts"),
        (&reader1, "/api/overview"),
        (&admin, "/api/overview"),
        (&reader1, "/api/issues/QA-1"),
    ] {
        assert_eq!(client.read(denied, session).status(), 403);
    }
    for session in [&admin, &reader1] {
        assert_eq!(
            client
                .post(
                    "/api/commands",
                    &client.origin,
                    &session.cookie,
                    json!({"op":"project_list"})
                )
                .status(),
            401
        );
        assert_eq!(
            client
                .post(
                    "/api/human/accounts",
                    &client.origin,
                    &session.cookie,
                    json!({"username":"must-not-exist"})
                )
                .status(),
            405
        );
        assert_eq!(client.read("/api/events/stream", session).status(), 401);
    }
    board.ok(
        &["set-role", "--as", "operator", "reader", "board-viewer"],
        ADMIN,
    );
    for session in [&reader1, &reader2] {
        assert_eq!(client.read("/api/human/session", session).status(), 401);
        assert_eq!(client.read("/api/human/activity", session).status(), 401);
        assert_eq!(client.read("/api/human/accounts", session).status(), 401);
        assert_eq!(client.read("/api/overview", session).status(), 401);
    }
    let viewer = client.sign_in("reader", VIEWER);
    assert_eq!(client.read("/api/overview", &viewer).status(), 200);
    drop(server);
    let (_server, client) = board.start();
    assert_eq!(client.read("/api/overview", &viewer).status(), 200);
    const REPLACEMENT: &str = "Synthetic replacement phrase";
    board.ok(
        &["set-password", "--as", "operator", "reader"],
        &format!("{ADMIN}\n{REPLACEMENT}\n"),
    );
    assert_eq!(client.read("/api/overview", &viewer).status(), 401);
    assert_eq!(client.login("reader", VIEWER).status(), 401);
    let changed = client.sign_in("reader", REPLACEMENT);
    board.ok(&["disable", "--as", "operator", "reader"], ADMIN);
    assert_eq!(client.read("/api/overview", &changed).status(), 401);
    assert_eq!(client.login("reader", REPLACEMENT).status(), 401);
    board.ok(&["enable", "--as", "operator", "reader"], ADMIN);
    assert_eq!(client.read("/api/overview", &changed).status(), 401);
    let enabled = client.sign_in("reader", REPLACEMENT);
    board.ok(&["revoke-sessions", "--as", "operator", "reader"], ADMIN);
    assert_eq!(client.read("/api/overview", &enabled).status(), 401);
    assert_eq!(
        client.read("/api/human/accounts", &admin).status(),
        200,
        "unrelated account sessions stay valid"
    );
}

#[test]
fn offline_bootstrap_is_exclusive_private_and_never_exposed_over_http() {
    let board = Board::new();
    let fresh = board
        .cli()
        .args(["web", "--listen", "127.0.0.1:0"])
        .output()
        .unwrap();
    assert!(!fresh.status.success());
    assert!(!String::from_utf8_lossy(&fresh.stderr).contains("http://"));
    let results = std::thread::scope(|scope| {
        let a = scope.spawn(|| board.account(&["bootstrap", "first"], ADMIN));
        let b = scope.spawn(|| board.account(&["bootstrap", "second"], ADMIN));
        [a.join().unwrap(), b.join().unwrap()]
    });
    assert_eq!(results.iter().filter(|r| r.status.success()).count(), 1);
    let file = board.path().join("humans/accounts.sqlite3");
    let info = file.metadata().unwrap();
    assert_eq!(info.mode() & 0o777, 0o600);
    assert_eq!(info.nlink(), 1);
    let (name, verifier): (String, String) = board
        .db()
        .query_row("SELECT username,verifier FROM accounts", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .unwrap();
    assert!(verifier.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"));
    let verifier = argon2::PasswordHash::new(&verifier).unwrap();
    argon2::PasswordVerifier::verify_password(
        &argon2::Argon2::default(),
        ADMIN.as_bytes(),
        &verifier,
    )
    .unwrap();
    let (_server, client) = board.start();
    let response = client.post(
        "/api/human/bootstrap",
        &client.origin,
        "",
        json!({"username":"other","password":ADMIN}),
    );
    assert_eq!(response.status(), 404);
    assert!(response.headers().get("Set-Cookie").is_none());
    let session = client.sign_in(&name, ADMIN);
    let digest: Vec<u8> = board
        .db()
        .query_row("SELECT digest FROM sessions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(digest.len(), 32);
    let raw = fs::read(&file).unwrap();
    for secret in [ADMIN, session.cookie.split_once('=').unwrap().1] {
        assert!(
            !raw.windows(secret.len())
                .any(|window| window == secret.as_bytes())
        );
    }
    board
        .db()
        .execute("UPDATE sessions SET expires_at=unixepoch()", [])
        .unwrap();
    assert_eq!(client.read("/api/human/session", &session).status(), 401);
    assert_eq!(client.read("/api/human/accounts", &session).status(), 401);
    let sentinel = board.path().join("sentinel");
    fs::write(&sentinel, b"not an auth journal").unwrap();
    let sidecar = board.path().join("humans/accounts.sqlite3-journal");
    symlink(&sentinel, &sidecar).unwrap();
    assert!(
        !board
            .account(&["--as", &name, "list"], ADMIN)
            .status
            .success()
    );
    assert_eq!(fs::read(&sentinel).unwrap(), b"not an auth journal");
    fs::remove_file(sidecar).unwrap();
    fs::hard_link(&file, board.path().join("alias")).unwrap();
    assert!(
        !board
            .account(&["--as", &name, "list"], ADMIN)
            .status
            .success()
    );
}

#[test]
fn login_enforces_origin_host_body_and_rate_limits() {
    let board = Board::new();
    board.bootstrap();
    let (_server, client) = board.start();
    assert_eq!(
        client
            .post(
                "/api/human/login",
                "https://foreign.invalid",
                "",
                json!({"username":"operator","password":ADMIN})
            )
            .status(),
        403
    );
    let endpoint = format!("{}/api/human/login", client.origin);
    let request = |host: &str| {
        client
            .http
            .post(&endpoint)
            .header("Host", host)
            .header("Origin", &client.origin)
            .header("Content-Type", "application/json")
    };
    let rejection = request("foreign.invalid")
        .send(json!({"username":"operator","password":ADMIN}).to_string())
        .unwrap();
    assert_eq!(rejection.status(), 403);
    let rejection = request(client.origin.strip_prefix("http://").unwrap())
        .send(json!({"username":"operator","password":"a".repeat(4500)}).to_string())
        .unwrap();
    assert_eq!(rejection.status(), 413);
    let rejection = request(client.origin.strip_prefix("http://").unwrap())
        .send(json!({"username":"operator","password":{"unexpected":ADMIN}}).to_string())
        .unwrap();
    assert_eq!(rejection.status(), 422);
    assert!(!body(rejection).to_string().contains(ADMIN));
    let session = client.sign_in("operator", ADMIN);
    assert_eq!(client.read("/api/human/session", &session).status(), 200);
    let malformed = format!("{0}; {0}", session.cookie);
    assert_eq!(client.get("/api/human/session", &malformed).status(), 401);
    assert_eq!(
        client
            .post("/api/human/logout", &client.origin, &malformed, json!(null))
            .status(),
        400
    );
    let mut throttled = false;
    for _ in 0..20 {
        // Invalid sizes are rejected without running Argon2, so this tests
        // network admission without waiting for the KDF or refill interval.
        let response = client.login("operator", "too short");
        assert!(response.headers().get("Set-Cookie").is_none());
        match response.status().as_u16() {
            401 => (),
            429 => {
                assert_eq!(response.headers()["Retry-After"], "2");
                throttled = true;
                break;
            }
            status => panic!("unexpected login status {status}"),
        }
    }
    assert!(throttled);
    assert_eq!(
        board
            .db()
            .query_row("SELECT count(*) FROM sessions", [], |r| r.get::<_, u32>(0))
            .unwrap(),
        1
    );
}

#[test]
fn explicit_host_enrollment_is_single_use_and_separate_from_session_authority() {
    let board = Board::new();
    let code = agent_workboard::accounts::Accounts::issue_enrollment(&board.path().join("humans"))
        .unwrap();
    let (_server, client) = board.start();
    assert_eq!(
        body(client.get("/api/human/enrollment", "")),
        json!({"pending":true})
    );
    let request = json!({"code":code,"username":"operator","password":ADMIN});
    let denied = client.post(
        "/api/human/enroll",
        "https://other.invalid",
        "",
        request.clone(),
    );
    assert_eq!(denied.status(), 403);
    assert_eq!(
        body(client.get("/api/human/enrollment", "")),
        json!({"pending":true})
    );
    let created = client.post("/api/human/enroll", &client.origin, "", request.clone());
    assert_eq!(created.status(), 201);
    assert!(
        created.headers().get("Set-Cookie").is_none(),
        "enrollment alone grants no session"
    );
    assert_eq!(
        body(client.get("/api/human/enrollment", "")),
        json!({"pending":false})
    );
    let replay = client.post("/api/human/enroll", &client.origin, "", request);
    assert_eq!(replay.status(), 400);
    assert!(replay.headers().get("Set-Cookie").is_none());
    let session = client.sign_in("operator", ADMIN);
    assert_eq!(client.read("/api/human/accounts", &session).status(), 200);
    // This is a human-account administrator, not a board agent or activity reader.
    assert_eq!(client.read("/api/human/activity", &session).status(), 403);
    assert_eq!(
        client
            .logout(&client.origin, &session.cookie, Some(&session.binding))
            .status(),
        204
    );
    assert_eq!(client.read("/api/human/accounts", &session).status(), 401);
}
