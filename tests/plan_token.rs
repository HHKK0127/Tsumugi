// SPDX-License-Identifier: MIT OR Apache-2.0
//! `--plan-token`: the dry-run prints a token over the plan, the project and
//! the versions it was built from. An apply that hands the token back must see
//! the same plan; a mismatch exits 2 and writes nothing. Omitting the token is
//! always safe (the write replans).

use std::path::{Path, PathBuf};
use std::process::Command;

use tsumugi::db;
use tsumugi::store::Store;

fn setup() -> (tempfile::TempDir, String, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_str().unwrap().to_string();
    let db = dir.path().join("t.db");
    (dir, root, db)
}

fn run(root: &str, db: &Path, args: &[&str]) -> (String, String, i32) {
    let mut full = vec!["--root", root];
    full.extend_from_slice(args);
    let out = Command::new(env!("CARGO_BIN_EXE_tsumugi"))
        .env("TSUMUGI_DB", db)
        .args(&full)
        .output()
        .unwrap();
    (
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
        out.status.code().unwrap_or(-1),
    )
}

fn add(store: &Store, pid: i64, title: &str) -> String {
    store
        .add_task(
            pid,
            title,
            None,
            None,
            None,
            None,
            None,
            &[],
            None,
            None,
            None,
        )
        .unwrap()
        .id
}

fn open(db: &Path) -> Store {
    Store::new(db::connect(db).unwrap())
}

/// Pull the `plan_token: <hex>` line out of a dry-run.
fn token_of(stdout: &str) -> String {
    stdout
        .lines()
        .find_map(|line| line.strip_prefix("plan_token: "))
        .unwrap_or_else(|| panic!("no plan_token in {stdout:?}"))
        .trim()
        .to_string()
}

// A matching token applies; a wrong one is PLAN_TOKEN_MISMATCH with no write.
#[test]
fn plan_token_matches_or_refuses() {
    let (_dir, root, db) = setup();

    let (dry, _err, code) = run(&root, &db, &["add_task", "hello", "--dry-run"]);
    assert_eq!(code, 0, "{dry}");
    let token = token_of(&dry);
    assert_eq!(token.len(), 64, "sha256 hex: {token}");

    // The token handed back is accepted; the apply writes once.
    let (_out, err, code) = run(&root, &db, &["add_task", "hello", "--plan-token", &token]);
    assert_eq!(code, 0, "{err}");
    {
        let store = open(&db);
        let pid = store.ensure_project(&root, None).unwrap();
        assert_eq!(
            store
                .list_rows(pid, &["todo".to_string()], "t", false, &[])
                .unwrap()
                .len(),
            1
        );
    }

    // The same input now collides with the duplicate guard; use a new title
    // with a stale token to prove a mismatch writes nothing.
    let bogus = "0".repeat(64);
    let (_out, err, code) = run(&root, &db, &["add_task", "second", "--plan-token", &bogus]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("PLAN_TOKEN_MISMATCH"), "{err}");
    assert!(
        err.contains("state or arguments changed"),
        "message should say both state and arguments: {err}"
    );
    {
        let store = open(&db);
        let pid = store.ensure_project(&root, None).unwrap();
        assert_eq!(
            store
                .list_rows(pid, &["todo".to_string()], "t", false, &[])
                .unwrap()
                .len(),
            1,
            "a mismatch must not write"
        );
    }

    // No token at all keeps the old behaviour.
    let (_out, err, code) = run(&root, &db, &["add_task", "no-token"]);
    assert_eq!(code, 0, "{err}");
    {
        let store = open(&db);
        let pid = store.ensure_project(&root, None).unwrap();
        assert_eq!(
            store
                .list_rows(pid, &["todo".to_string()], "t", false, &[])
                .unwrap()
                .len(),
            2
        );
    }
}

// The token covers the target's version, so a write between the dry-run and
// the apply is caught as PLAN_TOKEN_MISMATCH (not silently applied).
#[test]
fn plan_token_detects_a_version_change() {
    let (_dir, root, db) = setup();
    let id = {
        let store = open(&db);
        let pid = store.ensure_project(&root, None).unwrap();
        add(&store, pid, "task")
    };

    let (dry, _err, code) = run(&root, &db, &["complete_task", &id, "--dry-run"]);
    assert_eq!(code, 0, "{dry}");
    let token = token_of(&dry);

    // Bump the version by adding a note before the apply.
    let (_out, err, code) = run(&root, &db, &["add_note", &id, "moved on"]);
    assert_eq!(code, 0, "{err}");

    let (_out, err, code) = run(&root, &db, &["complete_task", &id, "--plan-token", &token]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("PLAN_TOKEN_MISMATCH"), "{err}");
    {
        let store = open(&db);
        let pid = store.ensure_project(&root, None).unwrap();
        let task = store.get_task(pid, &id).unwrap().unwrap();
        assert_eq!(task.status, "todo", "a mismatch must not complete");
    }
}

// `--json` carries the token too, so an agent can pipe it straight back.
#[test]
fn plan_token_is_in_the_json_dry_run() {
    let (_dir, root, db) = setup();
    let (dry, err, code) = run(&root, &db, &["add_task", "json", "--dry-run", "--json"]);
    assert_eq!(code, 0, "{err}");
    let value: serde_json::Value = serde_json::from_str(&dry).unwrap();
    let token = value["plan_token"].as_str().unwrap();
    assert_eq!(token.len(), 64, "{dry}");

    let (_out, err, code) = run(&root, &db, &["add_task", "json", "--plan-token", token]);
    assert_eq!(code, 0, "{err}");
}

// The CLI token covers the inputs that the rendered plan does not print:
// the note body, the force reason, and `--force` on add_subtask.
#[test]
fn plan_token_binds_unprinted_cli_inputs() {
    let (_dir, root, db) = setup();
    let id = {
        let store = open(&db);
        let pid = store.ensure_project(&root, None).unwrap();
        add(&store, pid, "task")
    };

    // Note body: same length, different text.
    let (dry, _err, code) = run(
        &root,
        &db,
        &["update_task", &id, "--note", "aaaa", "--dry-run"],
    );
    assert_eq!(code, 0, "{dry}");
    let token = token_of(&dry);
    let (_out, err, code) = run(
        &root,
        &db,
        &["update_task", &id, "--note", "bbbb", "--plan-token", &token],
    );
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("PLAN_TOKEN_MISMATCH"), "{err}");
    let (_out, err, code) = run(
        &root,
        &db,
        &["update_task", &id, "--note", "aaaa", "--plan-token", &token],
    );
    assert_eq!(code, 0, "{err}");

    // start_task: the force reason is part of the request.
    let (dry, _err, code) = run(
        &root,
        &db,
        &[
            "start_task",
            &id,
            "--expected-version",
            "2",
            "--force",
            "--reason",
            "why A",
            "--dry-run",
        ],
    );
    assert_eq!(code, 0, "{dry}");
    let token = token_of(&dry);
    let (_out, err, code) = run(
        &root,
        &db,
        &[
            "start_task",
            &id,
            "--expected-version",
            "2",
            "--force",
            "--reason",
            "why B",
            "--plan-token",
            &token,
        ],
    );
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("PLAN_TOKEN_MISMATCH"), "{err}");

    // add_subtask: `--force` is part of the request even when the title is new.
    let (dry, _err, code) = run(
        &root,
        &db,
        &["add_subtask", &id, "child", "--force", "--dry-run"],
    );
    assert_eq!(code, 0, "{dry}");
    let token = token_of(&dry);
    let (_out, err, code) = run(
        &root,
        &db,
        &["add_subtask", &id, "child", "--plan-token", &token],
    );
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("PLAN_TOKEN_MISMATCH"), "{err}");
}
