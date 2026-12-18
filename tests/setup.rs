use serde_json::{Value, json};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn cli(db: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_soulsteads-workboard"));
    command
        .env_remove("WORKBOARD_API_KEY")
        .env_remove("WORKBOARD_ACTOR")
        .arg("--db")
        .arg(db);
    command
}

fn parse(output: Output) -> Value {
    assert!(output.status.success());
    serde_json::from_slice(&output.stdout).expect("valid JSON")
}

#[test]
fn setup_is_private_and_does_not_modify_an_existing_board() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("board.sqlite3");
    let first = parse(cli(&db).arg("setup").output().unwrap());
    assert_eq!(first["created"], true);
    assert_eq!(first["project"], "LOCAL");
    assert_eq!(
        std::fs::metadata(&db).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let key = first["api_key"].as_str().expect("key");
    assert!(!key.is_empty());
    let result = parse(
        cli(&db)
            .env("WORKBOARD_API_KEY", key)
            .arg("run")
            .arg(
                json!({"op":"issue_create","project":"LOCAL","kind":"task","title":"First task"})
                    .to_string(),
            )
            .output()
            .unwrap(),
    );
    assert_eq!(result["ok"], true);

    let before = std::fs::read(&db).unwrap();
    let again = parse(cli(&db).arg("setup").output().unwrap());
    assert_eq!(again["created"], false);
    assert!(again.get("api_key").is_none());
    assert_eq!(std::fs::read(&db).unwrap(), before);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn setup_requires_local_operator_mode_and_does_not_follow_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("board.sqlite3");
    assert!(
        !cli(&db)
            .env("WORKBOARD_API_KEY", "not-a-real-key")
            .arg("setup")
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(!db.exists());
    symlink(dir.path().join("missing"), &db).unwrap();
    assert!(!cli(&db).arg("setup").output().unwrap().status.success());
    assert!(!dir.path().join("missing").exists());
}

#[test]
fn concurrent_setup_issues_exactly_one_key() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("board.sqlite3");
    let start = || {
        cli(&db)
            .arg("setup")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let children = [start(), start()];
    let results = children.map(|child| parse(child.wait_with_output().unwrap()));
    assert_eq!(
        results
            .iter()
            .filter(|result| result["created"] == true)
            .count(),
        1
    );
    assert_eq!(
        results
            .iter()
            .filter(|result| result.get("api_key").is_some())
            .count(),
        1
    );
}
