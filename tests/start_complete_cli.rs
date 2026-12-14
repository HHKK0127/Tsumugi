// SPDX-License-Identifier: MIT OR Apache-2.0
//! `start_task` / `complete_task` CLI: optimistic lock, NOT_READY, dry-run.
//!
//! These are the sidebar's write path, so the contract tested here is the one
//! the plugin depends on: exit 2 on a conflict/refusal, one JSON object with
//! `version` and `status` on success, and no write on `--dry-run`.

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

// The happy path, and a stale version refused with exit 2 and no write.
#[test]
fn start_task_locks_the_version() {
    let (_dir, root, db) = setup();
    let id;
    {
        let store = open(&db);
        let pid = store.ensure_project(&root, None).unwrap();
        id = add(&store, pid, "clickable");
    }

    let (out, err, code) = run(
        &root,
        &db,
        &["start_task", &id, "--expected-version", "1", "--json"],
    );
    assert_eq!(code, 0, "stderr: {err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["id"], id);
    assert_eq!(v["status"], "in_progress");
    assert_eq!(v["version"], 2);

    // The same stale version must not start twice.
    let (out, _err, code) = run(
        &root,
        &db,
        &["start_task", &id, "--expected-version", "1", "--json"],
    );
    assert_eq!(code, 2);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["error"]["code"], "VERSION_CONFLICT");
    assert_eq!(v["error"]["details"]["expected"], 1);
    assert_eq!(v["error"]["details"]["actual"], 2);

    let store = open(&db);
    let pid = store.ensure_project(&root, None).unwrap();
    let task = store.get_task(pid, &id).unwrap().unwrap();
    assert_eq!(task.status, "in_progress");
    assert_eq!(task.version, 2, "a conflict must not bump the version");
}

// A blocked task is refused with the first `why` code, never forced.
#[test]
fn start_task_blocked_is_not_ready() {
    let (_dir, root, db) = setup();
    let blocked;
    let version;
    {
        let store = open(&db);
        let pid = store.ensure_project(&root, None).unwrap();
        let blocker = add(&store, pid, "blocker");
        blocked = add(&store, pid, "blocked");
        store
            .add_blockers(pid, &blocked, std::slice::from_ref(&blocker))
            .unwrap();
        version = store.get_task(pid, &blocked).unwrap().unwrap().version;
    }

    let version_text = version.to_string();
    let (out, _err, code) = run(
        &root,
        &db,
        &[
            "start_task",
            &blocked,
            "--expected-version",
            &version_text,
            "--json",
        ],
    );
    assert_eq!(code, 2);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["error"]["code"], "NOT_READY");
    assert_eq!(v["error"]["details"]["why"][0]["code"], "BLOCKED_BY");

    let store = open(&db);
    let pid = store.ensure_project(&root, None).unwrap();
    let task = store.get_task(pid, &blocked).unwrap().unwrap();
    assert_eq!(task.version, version, "a refusal must not write");
}

// `--dry-run` returns the verdict and writes nothing.
#[test]
fn start_task_dry_run_writes_nothing() {
    let (_dir, root, db) = setup();
    let id;
    {
        let store = open(&db);
        let pid = store.ensure_project(&root, None).unwrap();
        id = add(&store, pid, "dry");
    }

    let (out, _err, code) = run(
        &root,
        &db,
        &[
            "start_task",
            &id,
            "--expected-version",
            "1",
            "--dry-run",
            "--json",
        ],
    );
    assert_eq!(code, 0);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["dry_run"], true);
    assert_eq!(v["would"], "in_progress");

    let store = open(&db);
    let pid = store.ensure_project(&root, None).unwrap();
    let task = store.get_task(pid, &id).unwrap().unwrap();
    assert_eq!(task.status, "todo");
    assert_eq!(task.version, 1);
}

#[test]
fn complete_task_locks_the_version() {
    let (_dir, root, db) = setup();
    let id;
    {
        let store = open(&db);
        let pid = store.ensure_project(&root, None).unwrap();
        id = add(&store, pid, "finish me");
        store.start_task(pid, &id, false, None).unwrap();
    }

    let (out, err, code) = run(
        &root,
        &db,
        &["complete_task", &id, "--expected-version", "2", "--json"],
    );
    assert_eq!(code, 0, "stderr: {err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["status"], "done");
    assert_eq!(v["version"], 3);

    let (out, _err, code) = run(
        &root,
        &db,
        &["complete_task", &id, "--expected-version", "2", "--json"],
    );
    assert_eq!(code, 2);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["error"]["code"], "VERSION_CONFLICT");
}

#[test]
fn complete_task_missing_is_not_found() {
    let (_dir, root, db) = setup();
    {
        let store = open(&db);
        store.ensure_project(&root, None).unwrap();
    }
    let (out, _err, code) = run(&root, &db, &["complete_task", "999", "--json"]);
    assert_eq!(code, 2);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["error"]["code"], "NOT_FOUND");
}

#[test]
fn complete_task_dry_run_writes_nothing() {
    let (_dir, root, db) = setup();
    let id;
    {
        let store = open(&db);
        let pid = store.ensure_project(&root, None).unwrap();
        id = add(&store, pid, "dry complete");
    }

    let (out, _err, code) = run(
        &root,
        &db,
        &[
            "complete_task",
            &id,
            "--expected-version",
            "1",
            "--dry-run",
            "--json",
        ],
    );
    assert_eq!(code, 0);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["dry_run"], true);
    assert_eq!(v["would"], "done");

    let store = open(&db);
    let pid = store.ensure_project(&root, None).unwrap();
    let task = store.get_task(pid, &id).unwrap().unwrap();
    assert_eq!(task.status, "todo");
    assert_eq!(task.version, 1);
}

// `complete_task --commit` records `commit: <sha>` in a note (reason first); an
// invalid sha is a VALIDATION error and writes nothing.
#[test]
fn complete_task_commit_records_a_note() {
    let (_dir, root, db) = setup();
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        add(&store, pid, "work");
    }
    let (out, _err, code) = run(
        &root,
        &db,
        &[
            "complete_task",
            "1",
            "--reason",
            "done",
            "--commit",
            "abc1234",
            "--json",
        ],
    );
    assert_eq!(code, 0, "{out}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["commits"][0], "abc1234", "{out}");

    let (out, _err, code) = run(&root, &db, &["show", "1"]);
    assert_eq!(code, 0, "{out}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["notes"][0]["body"], "done\ncommit: abc1234", "{out}");

    // A bad sha is VALIDATION and completes nothing.
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        add(&store, pid, "other");
    }
    let (_out, err, code) = run(&root, &db, &["complete_task", "2", "--commit", "ABC1234"]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("VALIDATION"), "{err}");
    let (out, _err, _code) = run(&root, &db, &["show", "2"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["status"], "todo", "must not complete: {out}");
    assert!(v["notes"].as_array().unwrap().is_empty(), "{out}");
}
