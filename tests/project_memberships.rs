use serde_json::{Value, json};
use std::process::{Command, Output};
use tempfile::TempDir;

struct Board(TempDir);
impl Board {
    fn new() -> Self {
        let board = Self(tempfile::tempdir().unwrap());
        for id in ["owner", "reviewer", "outsider"] {
            board.ok(id, None, json!({"op":"agent_register","id":id,"name":id}));
        }
        board
    }

    fn cli(&self, actor: &str, token: Option<&str>, command: Value) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_soulsteads-workboard"));
        child.env_remove("WORKBOARD_API_KEY");
        child.env("WORKBOARD_ENABLE_PRIVATE_PROJECTS", "1");
        child.args([
            "--db",
            self.0.path().join("board.sqlite").to_str().unwrap(),
            "--actor",
            actor,
        ]);
        if let Some(token) = token {
            child.env("WORKBOARD_API_KEY", token);
        }
        child.args(["run", &command.to_string()]).output().unwrap()
    }

    fn ok(&self, actor: &str, token: Option<&str>, command: Value) -> Value {
        let out = self.cli(actor, token, command);
        assert!(
            out.status.success(),
            "stdout: {}; stderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["result"].clone()
    }

    fn key(&self, actor: &str) -> String {
        self.ok(
            "owner",
            None,
            json!({"op":"api_key_create","agent":actor,"label":"synthetic"}),
        )["api_key"]
            .as_str()
            .unwrap()
            .to_owned()
    }
}

#[test]
fn private_project_is_opt_in_and_bound_to_the_key_actor() {
    let board = Board::new();
    let owner = board.key("owner");
    let outsider = board.key("outsider");
    board.ok(
        "owner",
        None,
        json!({"op":"project_create","key":"OPEN","name":"Legacy"}),
    );
    let create = json!({"op":"project_create_private","name":"Private project"});
    assert!(!board.cli("owner", None, create.clone()).status.success());
    let project = board.ok("outsider", Some(&owner), create);
    let key = project["key"].as_str().unwrap();
    assert_eq!(project["owner"], "owner");
    assert_eq!(project["visibility"], "private");
    assert!(key.starts_with("private-"));
    assert!(
        !board
            .cli(
                "owner",
                Some(&outsider),
                json!({"op":"board","project":key})
            )
            .status
            .success()
    );
    assert_eq!(
        board.ok("owner", Some(&outsider), json!({"op":"project_list"})),
        json!([{"key":"OPEN","name":"Legacy","description":""}])
    );
    assert_eq!(
        board.ok(
            "outsider",
            Some(&owner),
            json!({"op":"board","project":key})
        )["project"],
        key
    );
}

fn reject(board: &Board, token: &str, command: Value, code: &str) {
    let out = board.cli("owner", Some(token), command);
    let response: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(!out.status.success(), "{response}");
    assert_eq!(response["error"]["code"], code, "{response}");
}

#[test]
fn activation_keeps_legacy_shared_filters_without_accepting_new_shared_content() {
    let board = Board::new();
    let owner = board.key("owner");
    let reader = board.key("outsider");
    board.ok(
        "owner",
        None,
        json!({"op":"project_create","key":"OPEN","name":"Open project"}),
    );
    let issue = board.ok(
        "owner",
        None,
        json!({"op":"issue_create","project":"OPEN","kind":"task","title":"Routine check"}),
    );
    board.ok(
        "owner",
        Some(&owner),
        json!({"op":"filter_save","name":"legacy","query":"project:OPEN routine"}),
    );
    let list = json!({"op":"filter_list"});
    let legacy = board.ok("owner", Some(&reader), list.clone());
    let search = json!({"op":"issue_search","saved":"legacy"});
    let legacy_result = board.ok("owner", Some(&reader), search.clone());
    assert_eq!(legacy_result["total"], 1);
    assert_eq!(legacy_result["items"][0]["issue"]["key"], issue["key"]);
    board.ok(
        "owner",
        Some(&owner),
        json!({"op":"project_create_private","name":"Synthetic project"}),
    );
    let events = json!({"op":"events"});
    let before = board.ok("owner", Some(&reader), events.clone());
    for command in [
        json!({"op":"filter_save","name":"fresh","query":"project:OPEN state:ready"}),
        json!({"op":"filter_save","name":"legacy","query":"state:ready"}),
    ] {
        reject(&board, &owner, command, "invalid");
    }
    assert_eq!(board.ok("owner", Some(&reader), list), legacy);
    assert_eq!(board.ok("owner", Some(&reader), search), legacy_result);
    assert_eq!(board.ok("owner", Some(&reader), events), before);
    board.ok(
        "owner",
        Some(&owner),
        json!({"op":"filter_delete","name":"legacy"}),
    );
    assert_eq!(
        board.ok("owner", Some(&reader), json!({"op":"filter_list"})),
        json!([])
    );
}

#[test]
fn agent_status_uses_the_committed_activation_state() {
    use agent_workboard::{Command, Store};

    let board = Board::new();
    let owner = board.key("owner");
    let path = board.0.path().join("board.sqlite");
    let mut store = Store::open(&path).unwrap();
    let command = Command::AgentSetActive {
        id: "reviewer".into(),
        active: false,
    };
    let (result, replayed) = store
        .execute_with_api_key(&owner, Some("status-change"), command.clone())
        .unwrap();
    assert_eq!(result["active"], false);
    assert!(!replayed);
    assert!(
        store
            .execute_with_api_key(&owner, Some("status-change"), command.clone())
            .unwrap()
            .1
    );
    assert_eq!(
        board.ok(
            "outsider",
            Some(&owner),
            json!({"op":"agent_set_active","id":"reviewer","active":true})
        )["active"],
        true,
    );

    // Activate through a separate connection. The pre-existing, default-off
    // store must consult the database state on each command, including retries.
    board.ok(
        "owner",
        Some(&owner),
        json!({"op":"project_create_private","name":"Synthetic project"}),
    );
    let enable = Command::AgentSetActive {
        id: "reviewer".into(),
        active: true,
    };
    assert_eq!(store.execute("owner", enable).unwrap()["active"], true);
    let before = board.ok("owner", None, json!({"op":"events"}));
    assert_eq!(
        store
            .execute_with_api_key(&owner, Some("status-change"), command.clone())
            .unwrap_err()
            .code(),
        "forbidden"
    );
    reject(
        &board,
        &owner,
        json!({"op":"agent_set_active","id":"reviewer","active":false}),
        "forbidden",
    );
    assert_eq!(board.ok("owner", None, json!({"op":"events"})), before);
    assert_eq!(store.execute("owner", command).unwrap()["active"], false);
}

#[test]
fn private_issue_access_follows_live_membership_and_independent_review() {
    let board = Board::new();
    let owner = board.key("owner");
    let reviewer = board.key("reviewer");
    let outsider = board.key("outsider");
    let project = board.ok(
        "outsider",
        Some(&owner),
        json!({"op":"project_create_private","name":"Private project"}),
    );
    let p = &project["key"];
    let grant = json!({"op":"project_member_grant","project":p,"agent":"reviewer"});
    reject(&board, &outsider, grant.clone(), "not_found");
    board.ok("outsider", Some(&owner), grant);
    assert_eq!(
        board.ok("outsider", Some(&reviewer), json!({"op":"project_list"}))[0]["key"],
        *p
    );
    reject(
        &board,
        &reviewer,
        json!({"op":"project_member_grant","project":p,"agent":"outsider"}),
        "not_found",
    );
    reject(
        &board,
        &owner,
        json!({"op":"issue_create","project":p,"kind":"task","title":"Private secret","assignee":"outsider"}),
        "invalid",
    );
    let issue = board.ok("outsider", Some(&owner), json!({"op":"issue_create","project":p,"kind":"task","title":"Private secret","assignee":"owner"}));
    let k = &issue["key"];
    assert_eq!(k, &json!(format!("{}-1", p.as_str().unwrap())));
    let get = json!({"op":"issue_get","key":k});
    reject(&board, &outsider, get.clone(), "not_found");
    assert!(!board.cli("owner", None, get.clone()).status.success());
    assert_eq!(
        board.ok("owner", Some(&reviewer), get.clone())["issue"]["title"],
        "Private secret"
    );
    assert_eq!(
        board.ok(
            "owner",
            Some(&outsider),
            json!({"op":"issue_list","filter":{"limit":1}})
        )["total"],
        0
    );
    assert_eq!(
        board.ok(
            "owner",
            Some(&reviewer),
            json!({"op":"issue_list","filter":{"project":p,"limit":1}})
        )["total"],
        1
    );
    assert_eq!(
        board.ok(
            "owner",
            Some(&outsider),
            json!({"op":"issue_search","query":"secret"})
        )["total"],
        0
    );
    reject(
        &board,
        &outsider,
        json!({"op":"issue_claim","project":p}),
        "not_found",
    );
    board.ok(
        "outsider",
        Some(&owner),
        json!({"op":"issue_transition","key":k,"expected_revision":1,"state":"ready"}),
    );
    let claimed = board.ok(
        "outsider",
        Some(&owner),
        json!({"op":"issue_claim","project":p,"key":k}),
    );
    let submitted = board.ok("outsider", Some(&owner), json!({"op":"issue_submit","key":k,"expected_revision":claimed["claimed"]["revision"],"lease_token":claimed["claimed"]["lease"]["token"],"summary":"Submitted private","evidence":[{"reference":"test","summary":"test"}]}));
    let review = json!({"op":"issue_review","key":k,"expected_revision":submitted["revision"],"submission_id":submitted["submission"]["id"],"approved":true,"note":"Reviewed private"});
    reject(&board, &owner, review.clone(), "conflict");
    assert_eq!(
        board.ok("owner", Some(&reviewer), review)["review"]["actor"],
        "reviewer"
    );
    board.ok(
        "outsider",
        Some(&owner),
        json!({"op":"project_member_revoke","project":p,"agent":"reviewer"}),
    );
    reject(&board, &reviewer, get, "not_found");
    assert_eq!(
        board.ok("owner", Some(&reviewer), json!({"op":"project_list"})),
        json!([])
    );
}

async fn request(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: &str,
    command: Value,
    replay: Option<&str>,
) -> axum::response::Response {
    use tower::ServiceExt;
    let mut req = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json");
    if let Some(key) = replay {
        req = req.header("idempotency-key", key);
    }
    app.clone()
        .oneshot(
            req.body(axum::body::Body::from(command.to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
}

async fn payload(response: axum::response::Response, status: u16) -> Value {
    let actual = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    assert_eq!(
        actual.as_u16(),
        status,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn http_agent_status_follows_the_database_activation_policy() {
    use agent_workboard::{Store, web};

    let board = Board::new();
    let owner = board.key("owner");
    let app = web::router(Store::open(board.0.path().join("board.sqlite")).unwrap());
    let disable = json!({"op":"agent_set_active","id":"reviewer","active":false});
    let before = request(&app, "POST", "/api/commands", &owner, disable.clone(), None).await;
    assert_eq!(payload(before, 200).await["active"], false);
    board.ok(
        "owner",
        Some(&owner),
        json!({"op":"project_create_private","name":"Synthetic project"}),
    );
    let enable = json!({"op":"agent_set_active","id":"reviewer","active":true});
    let after = request(&app, "POST", "/api/commands", &owner, enable, None).await;
    assert_eq!(payload(after, 403).await["error"]["code"], "forbidden");
}

#[tokio::test]
async fn authenticated_observers_and_replays_are_scoped_without_global_watermarks() {
    use agent_workboard::{Store, web};
    use futures_util::StreamExt;
    let board = Board::new();
    let owner = board.key("owner");
    let reviewer = board.key("reviewer");
    let outsider = board.key("outsider");
    board.ok(
        "owner",
        None,
        json!({"op":"project_create","key":"OPEN","name":"Legacy"}),
    );
    board.ok(
        "owner",
        None,
        json!({"op":"issue_create","project":"OPEN","kind":"task","title":"Search needle"}),
    );
    let search = json!({"op":"issue_search","query":"needle"});
    let before_search = board.ok("owner", Some(&outsider), search.clone());
    let db = board.0.path().join("board.sqlite");
    let legacy_cursor = Store::open(&db).unwrap().stream_cursor(None, None).unwrap();
    let app = web::router(Store::open(&db).unwrap().allow_private_project_creation());
    let create = json!({"op":"project_create_private","name":"Restricted name"});
    let project = payload(
        request(&app, "POST", "/api/commands", &owner, create, None).await,
        200,
    )
    .await;
    let p = project["key"].as_str().unwrap();
    let issue = board.ok(
        "owner",
        Some(&owner),
        json!({"op":"issue_create","project":p,"kind":"task","title":"Search needle needle"}),
    );
    let k = issue["key"].as_str().unwrap();
    let sprint = board.ok(
        "owner",
        Some(&owner),
        json!({"op":"sprint_create","project":p,"name":"Restricted sprint"}),
    );
    reject(
        &board,
        &outsider,
        json!({"op":"sprint_transition","id":sprint["id"],"state":"active"}),
        "not_found",
    );
    reject(
        &board,
        &outsider,
        json!({"op":"issue_create","project":"OPEN","kind":"task","title":"Outside","sprint":sprint["id"]}),
        "not_found",
    );
    reject(
        &board,
        &owner,
        json!({"op":"link_add","source":k,"target":"OPEN-1","kind":"relates_to"}),
        "invalid",
    );
    assert_eq!(board.ok("owner", Some(&outsider), search), before_search);
    assert!(!board.cli("owner", None, json!({"op":"webhook_create","project":p,"url":"https://example.com","label":"blocked"})).status.success());
    let scoped = format!("/api/overview?project={p}");
    let global = payload(
        request(&app, "GET", "/api/overview", &outsider, Value::Null, None).await,
        200,
    )
    .await;
    assert_eq!(global["projects"][0]["key"], "OPEN");
    assert_eq!(global["projects"].as_array().unwrap().len(), 1);
    payload(
        request(&app, "GET", &scoped, &outsider, Value::Null, None).await,
        404,
    )
    .await;
    let owner_view = payload(
        request(&app, "GET", &scoped, &owner, Value::Null, None).await,
        200,
    )
    .await;
    assert_eq!(owner_view["issues"][0]["key"], k);
    assert_eq!(owner_view["sprints"][0]["id"], sprint["id"]);
    board.ok(
        "owner",
        Some(&owner),
        json!({"op":"project_member_grant","project":p,"agent":"reviewer"}),
    );
    let comment = json!({"op":"comment_add","key":k,"body":"private comment body"});
    let receipt = payload(
        request(
            &app,
            "POST",
            "/api/commands",
            &reviewer,
            comment.clone(),
            Some("comment-1"),
        )
        .await,
        200,
    )
    .await;
    let replay = request(
        &app,
        "POST",
        "/api/commands",
        &reviewer,
        comment.clone(),
        Some("comment-1"),
    )
    .await;
    assert_eq!(replay.headers()["idempotent-replayed"], "true");
    assert_eq!(payload(replay, 200).await, receipt);
    assert_eq!(receipt["id"], 1);
    let local = Store::open(&db).unwrap();
    assert_eq!(local.stream_cursor(None, None).unwrap(), legacy_cursor);
    assert!(
        local
            .events_after(None, legacy_cursor, 100)
            .unwrap()
            .is_empty()
    );
    for tail in ["", "/comments", "/events"] {
        let path = format!("/api/issues/{k}{tail}");
        payload(
            request(&app, "GET", &path, &outsider, Value::Null, None).await,
            404,
        )
        .await;
        let detail = payload(
            request(&app, "GET", &path, &reviewer, Value::Null, None).await,
            200,
        )
        .await;
        assert!(detail.to_string().contains(k));
    }
    let path = format!("/api/events/stream?project={p}&after=0");
    payload(
        request(&app, "GET", &path, &outsider, Value::Null, None).await,
        404,
    )
    .await;
    let response = request(&app, "GET", &path, &reviewer, Value::Null, None).await;
    assert_eq!(response.status().as_u16(), 200);
    let mut stream = response.into_body().into_data_stream();
    let data = tokio::time::timeout(std::time::Duration::from_secs(2), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(String::from_utf8_lossy(&data).contains(k));
    board.ok(
        "owner",
        Some(&owner),
        json!({"op":"project_member_revoke","project":p,"agent":"reviewer"}),
    );
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(2), stream.next())
            .await
            .unwrap()
            .is_none()
    );
    let response = request(
        &app,
        "POST",
        "/api/commands",
        &reviewer,
        comment,
        Some("comment-1"),
    )
    .await;
    assert!(!response.headers().contains_key("idempotent-replayed"));
    payload(response, 404).await;
    let legacy_comment = board.ok(
        "owner",
        None,
        json!({"op":"comment_add","key":"OPEN-1","body":"ordinary"}),
    );
    assert_eq!(legacy_comment["id"], 1);
}

#[test]
fn keyed_mcp_resources_do_not_inherit_local_actor_access() {
    use agent_workboard::{Store, mcp::Server};
    let board = Board::new();
    let owner = board.key("owner");
    let outsider = board.key("outsider");
    let p = board.ok(
        "owner",
        Some(&owner),
        json!({"op":"project_create_private","name":"MCP private"}),
    )["key"]
        .as_str()
        .unwrap()
        .to_owned();
    let issue = board.ok(
        "owner",
        Some(&owner),
        json!({"op":"issue_create","project":p,"kind":"bug","title":"MCP protected"}),
    );
    let db = board.0.path().join("board.sqlite");
    for (token, admitted) in [(Some(owner), true), (Some(outsider), false), (None, false)] {
        let mut mcp = Server::new(Store::open(&db).unwrap(), "owner".into()).with_api_key(token);
        let init = mcp.handle(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1"}}})).unwrap();
        assert!(init.get("result").is_some(), "{init}");
        for uri in [
            format!("workboard://issues/{}", issue["key"].as_str().unwrap()),
            format!("workboard://projects/{p}/board"),
        ] {
            let read = mcp
                .handle(
                    json!({"jsonrpc":"2.0","id":2,"method":"resources/read","params":{"uri":uri}}),
                )
                .unwrap();
            assert_eq!(read.get("result").is_some(), admitted, "{read}");
        }
    }
}

#[test]
fn private_creation_is_disabled_by_default_without_downgrading_existing_projects() {
    use agent_workboard::{Command as Op, Error, Store, schema};
    let board = Board::new();
    let owner = board.key("owner");
    let db = board.0.path().join("board.sqlite");
    let command: Op =
        serde_json::from_value(json!({"op":"project_create_private","name":"Protected"})).unwrap();
    let mut default = Store::open(&db).unwrap();
    assert!(matches!(
        default.execute_with_api_key(&owner, None, command.clone()),
        Err(Error::Invalid(_))
    ));
    let db_file = rusqlite::Connection::open(&db).unwrap();
    let version = || {
        db_file
            .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap()
    };
    assert_eq!(version(), schema::VERSION);
    let project = board.ok(
        "owner",
        Some(&owner),
        json!({"op":"project_create_private","name":"Protected"}),
    );
    assert_eq!(version(), schema::PRIVATE_PROJECT_VERSION);
    let board_read: Op =
        serde_json::from_value(json!({"op":"board","project":project["key"]})).unwrap();
    assert!(
        default
            .execute_with_api_key(&owner, None, board_read.clone())
            .is_ok()
    );
    assert!(matches!(
        default.execute("owner", board_read),
        Err(Error::NotFound(_))
    ));
}

#[test]
fn unavailable_filters_do_not_confirm_restricted_identifiers() {
    let board = Board::new();
    let owner = board.key("owner");
    let outsider = board.key("outsider");
    board.ok(
        "owner",
        None,
        json!({"op":"project_create","key":"OPEN","name":"Public"}),
    );
    let project = board.ok(
        "owner",
        Some(&owner),
        json!({"op":"project_create_private","name":"Reserved"}),
    );
    let sprint = board.ok(
        "owner",
        Some(&owner),
        json!({"op":"sprint_create","project":project["key"],"name":"Reserved sprint"}),
    );
    for p in [
        project["key"].as_str().unwrap(),
        "private-00000000000000000000000000000000",
    ] {
        reject(
            &board,
            &outsider,
            json!({"op":"issue_list","filter":{"project":p}}),
            "not_found",
        );
        reject(
            &board,
            &outsider,
            json!({"op":"issue_search","query":format!("project:{p}")}),
            "not_found",
        );
    }
    for id in [
        sprint["id"].as_str().unwrap(),
        "00000000-0000-0000-0000-000000000000",
    ] {
        let snapshot = board.ok(
            "outsider",
            Some(&outsider),
            json!({"op":"board","project":"OPEN","sprint":id}),
        );
        assert_eq!(snapshot["total"], 0);
    }
}
