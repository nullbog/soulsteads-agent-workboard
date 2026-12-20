use agent_workboard::{Command, Store};
use serde_json::{Value, json};

#[test]
fn artifact_is_optional_validated_and_bound_to_the_exact_submission() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("artifact.sqlite");
    let mut store = Store::open(&db).unwrap();
    for actor in ["worker", "reviewer"] {
        execute(
            &mut store,
            actor,
            json!({"op":"agent_register","id":actor,"name":actor}),
        )
        .unwrap();
    }
    execute(
        &mut store,
        "worker",
        json!({"op":"project_create","key":"RV","name":"Review"}),
    )
    .unwrap();
    let mut issue = execute(&mut store, "worker", json!({"op":"issue_create","project":"RV","kind":"task","title":"Artifact","assignee":"worker"})).unwrap();
    for state in ["ready", "in_progress"] {
        issue = execute(&mut store, "worker", json!({"op":"issue_transition","key":"RV-1","expected_revision":issue["revision"],"state":state})).unwrap();
    }
    let digest = "a".repeat(64);
    let file = json!({"path":"reports/output.json","sha256":digest});
    let manifest = json!({"version":1,"files":[file]});
    let submit = json!({"op":"issue_submit","key":"RV-1","expected_revision":issue["revision"],"summary":"Artifact attached","evidence":[{"reference":"fixture:output","summary":"Output"}]});
    let with_artifact = |artifact: Value| {
        let mut command = submit.clone();
        command["artifact"] = artifact;
        command
    };
    assert!(serde_json::from_value::<Command>(with_artifact(Value::Null)).is_err());
    assert!(
        serde_json::from_value::<Command>(with_artifact(
            json!({"version":1,"files":[file],"root":"/tmp"})
        ))
        .is_err()
    );
    let conn = rusqlite::Connection::open(&db).unwrap();
    let version = || {
        conn.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap()
    };
    let before = get(&mut store);
    let before_events = execute(&mut store, "worker", json!({"op":"events","key":"RV-1"})).unwrap();
    for invalid in [
        json!({"version":2,"files":[file]}),
        json!({"version":1,"files":[]}),
        json!({"version":1,"files":vec![&file; 33]}),
        json!({"version":1,"files":[file,file]}),
        json!({"version":1,"files":[{"path":"reports/output.json","sha256":"A".repeat(64)}]}),
        json!({"version":1,"files":[{"path":"reports/output.json","sha256":"abc"}]}),
    ]
    .into_iter()
    .chain(
        [
            "/abs".into(),
            "../outside".into(),
            "a/./b".into(),
            "a/../b".into(),
            "a//b".into(),
            "a/".into(),
            "C:/abs".into(),
            "a\\b".into(),
            "a/ b".into(),
            "a/\n".into(),
            "a\u{0085}b".into(),
            "a/".repeat(32) + "b",
            "é".repeat(121),
        ]
        .into_iter()
        .map(|path| json!({"version":1,"files":[{"path":path,"sha256":digest}]})),
    ) {
        assert_eq!(
            execute(&mut store, "worker", with_artifact(invalid))
                .unwrap_err()
                .code(),
            "invalid"
        );
    }
    assert_eq!(
        execute(&mut store, "reviewer", with_artifact(manifest.clone()))
            .unwrap_err()
            .code(),
        "conflict"
    );
    assert_eq!(get(&mut store), before);
    assert_eq!(
        execute(&mut store, "worker", json!({"op":"events","key":"RV-1"})).unwrap(),
        before_events
    );
    assert_eq!(version(), agent_workboard::schema::VERSION);

    let cmd: Command = serde_json::from_value(with_artifact(manifest.clone())).unwrap();
    let (submitted, replayed) = store
        .execute_idempotent("worker", Some("artifact"), cmd.clone())
        .unwrap();
    assert!(!replayed);
    assert_eq!(submitted["submission"]["artifact"], manifest);
    assert_eq!(submitted["submission"]["revision"], submitted["revision"]);
    assert_eq!(version(), agent_workboard::schema::ARTIFACT_VERSION);
    assert!(
        conn.execute(
            "UPDATE issues SET doc=json_remove(doc,'$.submission.artifact') WHERE id='RV-1'",
            []
        )
        .is_err()
    );
    drop(store);
    let mut store = Store::open(&db).unwrap();
    assert_eq!(
        store
            .execute_idempotent("worker", Some("artifact"), cmd)
            .unwrap(),
        (submitted.clone(), true)
    );
    let changed_manifest =
        json!({"version":1,"files":[{"path":"reports/output.json","sha256":"b".repeat(64)}]});
    let changed_cmd: Command =
        serde_json::from_value(with_artifact(changed_manifest.clone())).unwrap();
    assert_eq!(
        store
            .execute_idempotent("worker", Some("artifact"), changed_cmd)
            .unwrap_err()
            .code(),
        "conflict"
    );
    let review = |revision: &Value, submission_id: &Value, approved| json!({"op":"issue_review","key":"RV-1","expected_revision":revision,"submission_id":submission_id,"approved":approved,"note":"Independent inspection"});
    let approved = execute(
        &mut store,
        "reviewer",
        review(&submitted["revision"], &submitted["submission"]["id"], true),
    )
    .unwrap();
    assert_eq!(approved["submission"]["artifact"], manifest);
    let updated = execute(&mut store, "reviewer", json!({"op":"issue_update","key":"RV-1","expected_revision":approved["revision"],"acceptance_criteria":["Inspect corrected file"]})).unwrap();
    assert!(updated["submission"].is_null());
    assert!(updated["review"].is_null());
    let mut next = with_artifact(changed_manifest.clone());
    next["expected_revision"] = updated["revision"].clone();
    let corrected = execute(&mut store, "worker", next).unwrap();
    assert_ne!(corrected["submission"]["id"], submitted["submission"]["id"]);
    assert_eq!(corrected["submission"]["artifact"], changed_manifest);
    assert_eq!(
        execute(
            &mut store,
            "reviewer",
            review(&corrected["revision"], &submitted["submission"]["id"], true)
        )
        .unwrap_err()
        .code(),
        "conflict"
    );
    let approved = execute(
        &mut store,
        "reviewer",
        review(&corrected["revision"], &corrected["submission"]["id"], true),
    )
    .unwrap();
    let done = execute(&mut store, "reviewer", json!({"op":"issue_transition","key":"RV-1","expected_revision":approved["revision"],"state":"done"})).unwrap();
    assert_eq!(done["submission"]["artifact"], changed_manifest);
    let history = store.observation_issue("RV-1").unwrap();
    assert_eq!(history["issue"]["submission"], done["submission"]);
    assert!(
        history["activity"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["action"] == "evidence_submitted"
                && event["data"]["submission"] == submitted["submission"])
    );
}

#[test]
fn submission_nesting_refusal_preserves_issue_events_and_retries_after_restart() {
    for idempotent in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("depth.sqlite");
        let mut store = Store::open(&db).unwrap();
        execute(
            &mut store,
            "worker",
            json!({"op":"agent_register","id":"worker","name":"Worker"}),
        )
        .unwrap();
        execute(
            &mut store,
            "worker",
            json!({"op":"project_create","key":"RV","name":"Review"}),
        )
        .unwrap();
        let mut metadata = json!({});
        for _ in 0..124 {
            metadata = json!({"n": metadata});
        }
        let mut issue = execute(&mut store, "worker", json!({"op":"issue_create","project":"RV","kind":"task","title":"Deep metadata","metadata":metadata,"assignee":"worker"})).unwrap();
        for state in ["ready", "in_progress"] {
            issue = execute(&mut store, "worker", json!({"op":"issue_transition","key":"RV-1","expected_revision":issue["revision"],"state":state})).unwrap();
        }
        let before = get(&mut store);
        let events = execute(&mut store, "worker", json!({"op":"events","key":"RV-1"})).unwrap();
        let command: Command = serde_json::from_value(json!({"op":"issue_submit","key":"RV-1","expected_revision":issue["revision"],"summary":"Done","evidence":[{"reference":"test://depth","summary":"Inspected"}]})).unwrap();
        let key = idempotent.then_some("deep-submit");
        for _ in 0..2 {
            let error = store
                .execute_idempotent("worker", key, command.clone())
                .unwrap_err();
            assert_eq!(error.code(), "invalid");
            assert_eq!(get(&mut store), before);
            assert_eq!(
                execute(&mut store, "worker", json!({"op":"events","key":"RV-1"})).unwrap(),
                events
            );
            execute(&mut store, "worker", json!({"op":"board","project":"RV"})).unwrap();
            execute(
                &mut store,
                "worker",
                json!({"op":"issue_list","filter":{"project":"RV"}}),
            )
            .unwrap();
            drop(store);
            store = Store::open(&db).unwrap();
        }
        // A failed admission does not poison an idempotency key. A smaller,
        // valid snapshot can use that same key after correcting the metadata.
        let updated = execute(&mut store, "worker", json!({"op":"issue_update","key":"RV-1","expected_revision":before["revision"],"metadata":{"bounded":true}})).unwrap();
        let corrected: Command = serde_json::from_value(json!({"op":"issue_submit","key":"RV-1","expected_revision":updated["revision"],"summary":"Done","evidence":[{"reference":"test://depth","summary":"Inspected"}]})).unwrap();
        let (submitted, replayed) = store
            .execute_idempotent("worker", key, corrected.clone())
            .unwrap();
        assert!(!replayed);
        assert_eq!(submitted["state"], "in_review");
        drop(store);
        let mut store = Store::open(&db).unwrap();
        assert_eq!(get(&mut store), submitted);
        if idempotent {
            let (repeated, replayed) = store.execute_idempotent("worker", key, corrected).unwrap();
            assert!(replayed);
            assert_eq!(repeated, submitted);
        }
    }
}

fn execute(
    store: &mut Store,
    actor: &str,
    command: Value,
) -> Result<Value, agent_workboard::Error> {
    store.execute(actor, serde_json::from_value::<Command>(command).unwrap())
}
fn get(store: &mut Store) -> Value {
    execute(store, "worker", json!({"op":"issue_get","key":"RV-1"})).unwrap()["issue"].clone()
}

#[test]
fn rejected_or_changed_evidence_cannot_authorize_closure_and_retry_is_stable() {
    let tmp = tempfile::tempdir().unwrap();
    let mut s = Store::open(tmp.path().join("review.sqlite")).unwrap();
    for actor in ["worker", "reviewer"] {
        execute(
            &mut s,
            actor,
            json!({"op":"agent_register","id":actor,"name":actor}),
        )
        .unwrap();
    }
    execute(
        &mut s,
        "worker",
        json!({"op":"project_create","key":"RV","name":"Review"}),
    )
    .unwrap();
    execute(&mut s, "worker", json!({"op":"issue_create","project":"RV","kind":"task","title":"Original","assignee":"worker"})).unwrap();
    for state in ["ready", "in_progress"] {
        let i = get(&mut s);
        execute(&mut s, "worker", json!({"op":"issue_transition","key":"RV-1","expected_revision":i["revision"],"state":state})).unwrap();
    }
    for approve in [false, true] {
        let i = get(&mut s);
        let command: Command = serde_json::from_value(json!({"op":"issue_submit","key":"RV-1","expected_revision":i["revision"],"summary":"Receipt","evidence":[{"reference":"test://receipt","summary":"Actual result"}]})).unwrap();
        let key = format!("submit-{approve}");
        let (submitted, replayed) = s
            .execute_idempotent("worker", Some(&key), command.clone())
            .unwrap();
        assert!(!replayed);
        let (repeated, replayed) = s.execute_idempotent("worker", Some(&key), command).unwrap();
        assert!(replayed);
        assert_eq!(submitted, repeated);
        assert!(execute(&mut s, "reviewer", json!({"op":"issue_review","key":"RV-1","expected_revision":submitted["revision"],"submission_id":"outdated","approved":true,"note":"Wrong submission"})).is_err());
        let reviewed = execute(&mut s, "reviewer", json!({"op":"issue_review","key":"RV-1","expected_revision":submitted["revision"],"submission_id":submitted["submission"]["id"],"approved":approve,"note":"Inspected receipt"})).unwrap();
        if !approve {
            assert!(execute(&mut s, "worker", json!({"op":"issue_transition","key":"RV-1","expected_revision":reviewed["revision"],"state":"done"})).is_err());
        }
        let changed = execute(&mut s, "worker", json!({"op":"issue_update","key":"RV-1","expected_revision":reviewed["revision"],"title":format!("Changed acceptance context ({approve})")})).unwrap();
        assert_eq!(changed["state"], "in_progress");
        assert!(changed["submission"].is_null() && changed["review"].is_null());
        assert!(execute(&mut s, "worker", json!({"op":"issue_transition","key":"RV-1","expected_revision":changed["revision"],"state":"done"})).is_err());
    }
}

#[test]
fn evidence_review_closure_preserve_history_and_reject_stale_workers() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("review.sqlite");
    let mut s = Store::open(&db).unwrap();
    for actor in ["worker", "reviewer"] {
        execute(
            &mut s,
            actor,
            json!({"op":"agent_register","id":actor,"name":actor}),
        )
        .unwrap();
    }
    execute(
        &mut s,
        "worker",
        json!({"op":"project_create","key":"RV","name":"Review"}),
    )
    .unwrap();
    execute(&mut s,"worker",json!({"op":"issue_create","project":"RV","kind":"task","title":"Bounded work","acceptance_criteria":["Inspect result"]})).unwrap();
    execute(
        &mut s,
        "worker",
        json!({"op":"issue_transition","key":"RV-1","expected_revision":1,"state":"ready"}),
    )
    .unwrap();
    let i =
        execute(&mut s, "worker", json!({"op":"issue_claim","project":"RV"})).unwrap()["claimed"]
            .clone();
    let token = i["lease"]["token"].clone();
    assert!(execute(&mut s,"worker",json!({"op":"issue_transition","key":"RV-1","expected_revision":i["revision"],"lease_token":token,"state":"done"})).is_err());
    assert!(execute(&mut s,"worker",json!({"op":"issue_submit","key":"RV-1","expected_revision":i["revision"],"lease_token":"old","summary":"Done","evidence":[{"reference":"test://result","summary":"Inspected"}]})).is_err());
    assert!(execute(&mut s,"worker",json!({"op":"issue_submit","key":"RV-1","expected_revision":i["revision"],"lease_token":token,"summary":"Done","evidence":[]})).is_err());
    let submitted = execute(&mut s,"worker",json!({"op":"issue_submit","key":"RV-1","expected_revision":i["revision"],"lease_token":token,"summary":"Done","evidence":[{"reference":"test://result","summary":"Result receipt"}]})).unwrap();
    assert_eq!(submitted["state"], "in_review");
    assert!(submitted["lease"].is_null());
    let review = json!({"op":"issue_review","key":"RV-1","expected_revision":submitted["revision"],"submission_id":submitted["submission"]["id"],"approved":true,"note":"Independently inspected result receipt"});
    assert!(execute(&mut s, "worker", review.clone()).is_err());
    let accepted = execute(&mut s, "reviewer", review).unwrap();
    assert_eq!(accepted["review"]["external_outcome_verified"], false);
    assert!(execute(&mut s,"worker",json!({"op":"issue_transition","key":"RV-1","expected_revision":accepted["revision"],"lease_token":token,"state":"done"})).is_err());
    execute(&mut s,"reviewer",json!({"op":"issue_transition","key":"RV-1","expected_revision":accepted["revision"],"state":"done"})).unwrap();
    drop(s);
    let mut s = Store::open(&db).unwrap();
    let closed = get(&mut s);
    assert_eq!(closed["state"], "done");
    assert_eq!(closed["submission"]["actor"], "worker");
    assert_eq!(closed["review"]["actor"], "reviewer");
    assert_eq!(
        closed["submission"]["issue_snapshot"]["acceptance_criteria"][0],
        "Inspect result"
    );
    let reopened = execute(&mut s,"worker",json!({"op":"issue_transition","key":"RV-1","expected_revision":closed["revision"],"state":"backlog"})).unwrap();
    assert!(reopened["submission"].is_null());
    assert!(reopened["review"].is_null());
    let events = execute(&mut s, "worker", json!({"op":"events","key":"RV-1"})).unwrap();
    assert!(
        events
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["action"] == "review_recorded")
    );
}
