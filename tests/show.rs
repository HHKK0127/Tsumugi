// SPDX-License-Identifier: MIT OR Apache-2.0
//! `show`: the full task JSON, and a `version` that `update_task` accepts.

use std::path::{Path, PathBuf};
use std::process::Command;

use tsumugi::db;
use tsumugi::plan::{self, UpdateRequest};
use tsumugi::store::Store;

fn setup() -> (tempfile::TempDir, String, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_str().unwrap().to_string();
    let db = dir.path().join("t.db");
    (dir, root, db)
}

fn run(root: &str, db: &Path, args: &[&str]) -> (String, i32) {
    let mut full = vec!["--root", root, "show"];
    full.extend_from_slice(args);
    let out = Command::new(env!("CARGO_BIN_EXE_tsumugi"))
        .env("TSUMUGI_DB", db)
        .args(&full)
        .output()
        .unwrap();
    (
        String::from_utf8_lossy(&out.stdout).to_string(),
        out.status.code().unwrap_or(-1),
    )
}

#[test]
fn show_returns_notes_sources_and_version() {
    let (_dir, root, db) = setup();
    let id;
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        let task = store
            .add_task(
                pid,
                "a task with detail",
                None,
                None,
                None,
                None,
                None,
                &[],
                None,
                Some("first note"),
                Some(("src.rs", 10, "todo", "hash")),
            )
            .unwrap();
        id = task.id;
    }
    let (out, code) = run(&root, &db, &[&id]);
    assert_eq!(code, 0);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["id"], id);
    assert_eq!(v["version"], 1);
    assert_eq!(v["status"], "todo");
    assert_eq!(v["notes"][0]["body"], "first note");
    assert_eq!(v["sources"][0]["file"], "src.rs");
    assert_eq!(v["sources"][0]["line"], 10);
    assert!(!v["activity"].as_array().unwrap().is_empty());
}

#[test]
fn show_accepts_t_hash_prefix() {
    let (_dir, root, db) = setup();
    let id;
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        id = store
            .add_task(
                pid,
                "t# spelling",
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
            .id;
    }
    let (bare, code_bare) = run(&root, &db, &[&id]);
    let (prefixed, code_prefixed) = run(&root, &db, &[&format!("t#{id}")]);
    assert_eq!(code_bare, 0);
    assert_eq!(code_prefixed, 0);
    assert_eq!(bare, prefixed, "t#<id> must resolve exactly like <id>");
}

#[test]
fn show_reports_source_ref_from_first_note() {
    let (_dir, root, db) = setup();
    let id;
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        id = store
            .add_task(
                pid,
                "migrated",
                None,
                None,
                None,
                None,
                None,
                &[],
                None,
                Some("ai-todo:#239\n\nbody"),
                None,
            )
            .unwrap()
            .id;
    }
    let (out, code) = run(&root, &db, &[&id]);
    assert_eq!(code, 0);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["source_ref"], "ai-todo:#239");
}

#[test]
fn show_source_ref_is_null_without_a_marker() {
    let (_dir, root, db) = setup();
    let id;
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        id = store
            .add_task(
                pid,
                "plain",
                None,
                None,
                None,
                None,
                None,
                &[],
                None,
                Some("note"),
                None,
            )
            .unwrap()
            .id;
    }
    let (out, code) = run(&root, &db, &[&id]);
    assert_eq!(code, 0);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(v["source_ref"].is_null());
}

#[test]
fn show_missing_is_not_found() {
    let (_dir, root, db) = setup();
    {
        let store = Store::new(db::connect(&db).unwrap());
        store.ensure_project(&root, None).unwrap();
    }
    let (_, code) = run(&root, &db, &["nope"]);
    assert_eq!(code, 2, "a missing id must be NOT_FOUND");
}

// The `version` from `show` is the `expected_version` `update_task` accepts.
#[test]
fn version_feeds_expected_version() {
    let (_dir, root, db) = setup();
    let store = Store::new(db::connect(&db).unwrap());
    let pid = store.ensure_project(&root, None).unwrap();
    let task = store
        .add_task(
            pid,
            "a task",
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
        .unwrap();
    let shown = store.get_task(pid, &task.id).unwrap().unwrap().version;

    let ok = UpdateRequest {
        title: Some("renamed".to_string()),
        expected_version: Some(shown),
        ..Default::default()
    };
    assert!(
        plan::update(&store, pid, &task.id, ok, None, true).is_ok(),
        "the shown version must be accepted"
    );

    let stale = UpdateRequest {
        title: Some("renamed".to_string()),
        expected_version: Some(shown + 1),
        ..Default::default()
    };
    assert!(
        plan::update(&store, pid, &task.id, stale, None, true).is_err(),
        "a stale version must conflict"
    );
}

// `show` reports when an `in_progress` task started; both fields are null for
// any other status.
#[test]
fn show_reports_in_progress_elapsed() {
    let (_dir, root, db) = setup();
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        store
            .add_task(
                pid,
                "t",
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
            .unwrap();
    }
    // todo: both null.
    let (out, code) = run(&root, &db, &["1"]);
    assert_eq!(code, 0, "{out}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(v["in_progress_since"].is_null(), "{out}");
    assert!(v["elapsed_seconds"].is_null(), "{out}");

    // in_progress: a timestamp and a non-negative number.
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        store
            .start_task_versioned(pid, "1", false, None, None)
            .unwrap();
    }
    let (out, code) = run(&root, &db, &["1"]);
    assert_eq!(code, 0, "{out}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(v["in_progress_since"].is_string(), "{out}");
    assert!(v["elapsed_seconds"].is_number(), "{out}");
    assert!(v["elapsed_seconds"].as_i64().unwrap() >= 0, "{out}");
}
