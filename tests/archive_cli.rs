// SPDX-License-Identifier: MIT OR Apache-2.0
//! `archive_task` / `unarchive_task` CLI: the optimistic-locked status change.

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

fn show(root: &str, db: &Path, id: &str) -> serde_json::Value {
    let (out, _err, code) = run(root, db, &["show", id]);
    assert_eq!(code, 0, "show {id} failed");
    serde_json::from_str(out.trim()).unwrap()
}

// Archive sets `archived` + `archived_reason=manual`, and `--json` returns the
// new version/status.
#[test]
fn archive_sets_manual_reason() {
    let (_dir, root, db) = setup();
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        add(&store, pid, "to archive");
    }
    let (out, err, code) = run(
        &root,
        &db,
        &["archive_task", "1", "--expected-version", "1", "--json"],
    );
    assert_eq!(code, 0, "stderr: {err}");
    let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v["id"], "1");
    assert_eq!(v["status"], "archived");
    assert_eq!(v["version"], 2);

    let task = show(&root, &db, "1");
    assert_eq!(task["status"], "archived");
    assert_eq!(task["archived_reason"], "manual");
}

// A stale version is a conflict (exit 2) and writes nothing.
#[test]
fn archive_conflict_writes_nothing() {
    let (_dir, root, db) = setup();
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        add(&store, pid, "race");
    }
    // First archive bumps the version.
    let (_out, _err, code) = run(
        &root,
        &db,
        &["archive_task", "1", "--expected-version", "1"],
    );
    assert_eq!(code, 0);
    // A second archive with the old version must conflict.
    let (out, _err, code) = run(
        &root,
        &db,
        &["archive_task", "1", "--expected-version", "1", "--json"],
    );
    assert_eq!(code, 2);
    let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v["error"]["code"], "VERSION_CONFLICT");
    assert_eq!(show(&root, &db, "1")["version"], 2);
}

#[test]
fn archive_dry_run_writes_nothing() {
    let (_dir, root, db) = setup();
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        add(&store, pid, "preview");
    }
    let (out, _err, code) = run(
        &root,
        &db,
        &[
            "archive_task",
            "1",
            "--expected-version",
            "1",
            "--dry-run",
            "--json",
        ],
    );
    assert_eq!(code, 0);
    let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v["dry_run"], true);
    assert_eq!(v["would"], "archived");
    let task = show(&root, &db, "1");
    assert_eq!(task["status"], "todo");
    assert_eq!(task["version"], 1);
}

// `t#` and zero-padded ids normalise.
#[test]
fn archive_accepts_t_hash_and_padding() {
    let (_dir, root, db) = setup();
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        add(&store, pid, "normalise");
    }
    let (_out, err, code) = run(
        &root,
        &db,
        &["archive_task", "t#001", "--expected-version", "1"],
    );
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(show(&root, &db, "1")["status"], "archived");
}

#[test]
fn unarchive_returns_to_todo() {
    let (_dir, root, db) = setup();
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        let id = add(&store, pid, "round trip");
        store
            .set_status(pid, &id, tsumugi::models::Status::Archived, false)
            .unwrap();
    }
    let (out, err, code) = run(
        &root,
        &db,
        &["unarchive_task", "1", "--expected-version", "2", "--json"],
    );
    assert_eq!(code, 0, "stderr: {err}");
    let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v["status"], "todo");
    assert_eq!(v["version"], 3);
    assert_eq!(show(&root, &db, "1")["status"], "todo");
}

#[test]
fn unarchive_missing_is_not_found() {
    let (_dir, root, db) = setup();
    {
        let store = Store::new(db::connect(&db).unwrap());
        store.ensure_project(&root, None).unwrap();
    }
    let (out, _err, code) = run(&root, &db, &["unarchive_task", "999", "--json"]);
    assert_eq!(code, 2);
    let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v["error"]["code"], "NOT_FOUND");
}

// Unarchive (archived -> todo) must clear `archived_reason`; leaving it set is
// the stale state that `ARCHIVED_REASON_WITHOUT_ARCHIVE` flags.
#[test]
fn unarchive_clears_archived_reason() {
    let (_dir, root, db) = setup();
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        add(&store, pid, "round trip");
    }
    let (_o, err, code) = run(
        &root,
        &db,
        &["archive_task", "1", "--expected-version", "1"],
    );
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(show(&root, &db, "1")["archived_reason"], "manual");

    let (_o, err, code) = run(
        &root,
        &db,
        &["unarchive_task", "1", "--expected-version", "2"],
    );
    assert_eq!(code, 0, "stderr: {err}");
    let task = show(&root, &db, "1");
    assert_eq!(task["status"], "todo");
    assert!(
        task["archived_reason"].is_null(),
        "unarchive must clear archived_reason: {task}"
    );
}
