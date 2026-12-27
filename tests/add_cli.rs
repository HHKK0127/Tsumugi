// SPDX-License-Identifier: MIT OR Apache-2.0
//! `add_task` / `add_note` CLI: the write twins of the MCP tools.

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

fn run(root: &str, db: &Path, args: &[&str]) -> (String, i32) {
    let mut full = vec!["--root", root];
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

fn run_err(root: &str, db: &Path, args: &[&str]) -> (String, i32) {
    let mut full = vec!["--root", root];
    full.extend_from_slice(args);
    let out = Command::new(env!("CARGO_BIN_EXE_tsumugi"))
        .env("TSUMUGI_DB", db)
        .args(&full)
        .output()
        .unwrap();
    (
        String::from_utf8_lossy(&out.stderr).to_string(),
        out.status.code().unwrap_or(-1),
    )
}

fn count(db: &Path, root: &str) -> i64 {
    let store = Store::new(db::connect(db).unwrap());
    let pid = store.ensure_project(root, None).unwrap();
    store.stats(pid).unwrap().total
}

// `--json` returns id / display_id / version, and `show` finds the task.
#[test]
fn add_task_json_then_show() {
    let (_dir, root, db) = setup();
    let (out, code) = run(
        &root,
        &db,
        &[
            "add_task",
            "a new task",
            "--priority",
            "high",
            "--tag",
            "alpha",
            "--json",
        ],
    );
    assert_eq!(code, 0, "{out}");
    let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v["id"], "1");
    assert_eq!(v["display_id"], "#001");
    assert_eq!(v["version"], 1);

    let (shown, code) = run(&root, &db, &["show", "1"]);
    assert_eq!(code, 0);
    let task: serde_json::Value = serde_json::from_str(shown.trim()).unwrap();
    assert_eq!(task["title"], "a new task");
    assert_eq!(task["priority"], "high");
    assert_eq!(task["tags"], serde_json::json!(["alpha"]));
}

// `--dry-run` writes nothing.
#[test]
fn add_task_dry_run_writes_nothing() {
    let (_dir, root, db) = setup();
    {
        let store = Store::new(db::connect(&db).unwrap());
        store.ensure_project(&root, None).unwrap();
    }
    let (out, code) = run(&root, &db, &["add_task", "preview", "--dry-run", "--json"]);
    assert_eq!(code, 0);
    let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v["dry_run"], true);
    assert_eq!(count(&db, &root), 0, "a dry run must not write");
}

// An unknown priority is a validation error (exit 2), and nothing is written.
#[test]
fn add_task_rejects_bad_priority() {
    let (_dir, root, db) = setup();
    let (err, code) = run_err(
        &root,
        &db,
        &["add_task", "bad priority", "--priority", "nope"],
    );
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("VALIDATION"), "{err}");
    assert_eq!(count(&db, &root), 0);
}

// The duplicate guard mirrors the MCP tool.
#[test]
fn add_task_refuses_duplicate_title() {
    let (_dir, root, db) = setup();
    let (_, code) = run(&root, &db, &["add_task", "same title"]);
    assert_eq!(code, 0);
    let (err, code) = run_err(&root, &db, &["add_task", "same title"]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("DUPLICATE"), "{err}");
    assert_eq!(count(&db, &root), 1);
}

// `add_note` appends a note, bumps the version, and normalises the id.
#[test]
fn add_note_appends_and_normalises_the_id() {
    let (_dir, root, db) = setup();
    let (_, code) = run(&root, &db, &["add_task", "note target"]);
    assert_eq!(code, 0);

    // A zero-padded, `t#`-prefixed id must resolve.
    let (out, code) = run(
        &root,
        &db,
        &["add_note", "t#001", "the note body", "--json"],
    );
    assert_eq!(code, 0, "{out}");
    let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v["id"], "1");
    assert_eq!(v["display_id"], "#001");
    assert_eq!(v["version"], 2, "add_note bumps the version");

    let (shown, _) = run(&root, &db, &["show", "1"]);
    let task: serde_json::Value = serde_json::from_str(shown.trim()).unwrap();
    assert_eq!(task["notes"][0]["body"], "the note body");
}

#[test]
fn add_note_dry_run_writes_nothing() {
    let (_dir, root, db) = setup();
    let (_, code) = run(&root, &db, &["add_task", "note target"]);
    assert_eq!(code, 0);

    let (out, code) = run(
        &root,
        &db,
        &["add_note", "1", "preview", "--dry-run", "--json"],
    );
    assert_eq!(code, 0);
    let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v["dry_run"], true);
    assert_eq!(v["body_len"], 7);

    let (shown, _) = run(&root, &db, &["show", "1"]);
    let task: serde_json::Value = serde_json::from_str(shown.trim()).unwrap();
    assert_eq!(task["version"], 1, "a dry run must not bump the version");
    assert!(task["notes"].as_array().unwrap().is_empty());
}

#[test]
fn add_note_missing_is_not_found() {
    let (_dir, root, db) = setup();
    {
        let store = Store::new(db::connect(&db).unwrap());
        store.ensure_project(&root, None).unwrap();
    }
    let (err, code) = run_err(&root, &db, &["add_note", "999", "body"]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("NOT_FOUND"), "{err}");
}

// `add_subtask` applies every argument (the CLI twin of the MCP tool): the
// parent, and blocks / description / note / priority / tags.
#[test]
fn add_subtask_applies_all_arguments() {
    let (_dir, root, db) = setup();
    for title in ["parent", "blocker"] {
        let (out, code) = run(&root, &db, &["add_task", title, "--json"]);
        assert_eq!(code, 0, "{out}");
    }
    let (out, code) = run(
        &root,
        &db,
        &[
            "add_subtask",
            "1",
            "child",
            "--priority",
            "high",
            "--tag",
            "esm",
            "--blocks",
            "2",
            "--description",
            "d",
            "--note",
            "n",
            "--json",
        ],
    );
    assert_eq!(code, 0, "{out}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["display_id"], "#001.001", "{out}");

    let (out, code) = run(&root, &db, &["show", "1.1"]);
    assert_eq!(code, 0, "{out}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["parent_id"], "1", "{out}");
    assert_eq!(v["priority"], "high", "{out}");
    assert_eq!(v["description"], "d", "{out}");
    assert_eq!(v["tags"][0], "esm", "{out}");
    assert_eq!(v["notes"][0]["body"], "n", "{out}");
    assert_eq!(v["blocked"], true, "{out}");

    let (err, code) = run_err(&root, &db, &["add_subtask", "999", "x"]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("NOT_FOUND"), "{err}");
    let (err, code) = run_err(&root, &db, &["add_subtask", "1", "child"]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("DUPLICATE"), "{err}");
}

// `update_task` CLI: the parent three-state (set / detach / omit) and the cycle
// guard.
#[test]
fn update_task_cli_parent_three_states() {
    let (_dir, root, db) = setup();
    for title in ["a", "b"] {
        let (out, code) = run(&root, &db, &["add_task", title, "--json"]);
        assert_eq!(code, 0, "{out}");
    }
    let (out, code) = run(
        &root,
        &db,
        &["update_task", "2", "--parent-id", "1", "--json"],
    );
    assert_eq!(code, 0, "{out}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["id"], "2", "{out}");

    let (err, code) = run_err(&root, &db, &["update_task", "1", "--parent-id", "2"]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("CYCLE"), "{err}");

    // Omitting --parent-id leaves the parent alone.
    let (out, code) = run(
        &root,
        &db,
        &["update_task", "2", "--title", "renamed", "--json"],
    );
    assert_eq!(code, 0, "{out}");
    let (out, code) = run(&root, &db, &["show", "2"]);
    assert_eq!(code, 0, "{out}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["parent_id"], "1", "omit must not detach: {out}");
    assert_eq!(v["title"], "renamed", "{out}");

    // --no-parent detaches.
    let (out, code) = run(&root, &db, &["update_task", "2", "--no-parent", "--json"]);
    assert_eq!(code, 0, "{out}");
    let (out, _code) = run(&root, &db, &["show", "2"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(v["parent_id"].is_null(), "{out}");
}

// `--parent-id` with `--no-parent` (and `--defer-until` with `--no-defer`) is
// OUTPUT_MODE_CONFLICT, not a silent precedence.
#[test]
fn update_task_cli_conflicting_flags() {
    let (_dir, root, db) = setup();
    let (out, code) = run(&root, &db, &["add_task", "a", "--json"]);
    assert_eq!(code, 0, "{out}");
    let (err, code) = run_err(
        &root,
        &db,
        &["update_task", "1", "--parent-id", "1", "--no-parent"],
    );
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("OUTPUT_MODE_CONFLICT"), "{err}");
    let (err, code) = run_err(
        &root,
        &db,
        &[
            "update_task",
            "1",
            "--defer-until",
            "2030-01-01T00:00:00Z",
            "--no-defer",
        ],
    );
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("OUTPUT_MODE_CONFLICT"), "{err}");
}

// `update_task --set-tag` replaces the tag set: the dry run shows the change,
// the apply is not a no-op, and a different tag set with the same token is a
// PLAN_TOKEN_MISMATCH.
#[test]
fn update_task_cli_set_tags_applies() {
    let (_dir, root, db) = setup();
    let (out, code) = run(&root, &db, &["add_task", "a", "--tag", "old", "--json"]);
    assert_eq!(code, 0, "{out}");
    let (dry, code) = run(
        &root,
        &db,
        &["update_task", "1", "--set-tag", "Alpha", "--dry-run"],
    );
    assert_eq!(code, 0, "{dry}");
    assert!(
        dry.contains("tags:"),
        "dry run must show the tag change: {dry}"
    );
    let token = dry
        .lines()
        .find_map(|line| line.strip_prefix("plan_token: "))
        .unwrap()
        .trim()
        .to_string();
    let (err, code) = run_err(
        &root,
        &db,
        &[
            "update_task",
            "1",
            "--set-tag",
            "beta",
            "--plan-token",
            &token,
        ],
    );
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("PLAN_TOKEN_MISMATCH"), "{err}");
    let (out, code) = run(
        &root,
        &db,
        &[
            "update_task",
            "1",
            "--set-tag",
            "Alpha",
            "--plan-token",
            &token,
        ],
    );
    assert_eq!(code, 0, "{out}");
    let (show, _) = run(&root, &db, &["show", "1"]);
    let v: serde_json::Value = serde_json::from_str(&show).unwrap();
    assert_eq!(v["tags"], serde_json::json!(["alpha"]), "{show}");
}

// 0.2.8 A: the CLI add_subtask dry run validates blockers before previewing,
// matching the write's NOT_FOUND.
#[test]
fn add_subtask_cli_dry_run_validates_blocks() {
    let (_dir, root, db) = setup();
    let (out, code) = run(&root, &db, &["add_task", "parent", "--json"]);
    assert_eq!(code, 0, "{out}");
    let (err, code) = run_err(
        &root,
        &db,
        &["add_subtask", "1", "child", "--blocks", "999", "--dry-run"],
    );
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("NOT_FOUND"), "{err}");
    let (err, code) = run_err(
        &root,
        &db,
        &["add_subtask", "1", "child", "--blocks", "999"],
    );
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("NOT_FOUND"), "{err}");
}

// 0.3.0 review feedback: the CLI add_task twin accepts --assignee and binds it
// into the dry-run plan_token.
#[test]
fn add_task_assignee_applies_and_is_bound_to_the_plan_token() {
    let (_dir, root, db) = setup();
    let (out, code) = run(
        &root,
        &db,
        &[
            "add_task",
            "assigned task",
            "--assignee",
            "agent:main",
            "--json",
        ],
    );
    assert_eq!(code, 0, "{out}");
    let (shown, code) = run(&root, &db, &["show", "1"]);
    assert_eq!(code, 0, "{shown}");
    let task: serde_json::Value = serde_json::from_str(shown.trim()).unwrap();
    assert_eq!(task["assignee"], "agent:main", "{shown}");

    let (dry, code) = run(
        &root,
        &db,
        &[
            "add_task",
            "second",
            "--assignee",
            "agent:a",
            "--dry-run",
            "--json",
        ],
    );
    assert_eq!(code, 0, "{dry}");
    let value: serde_json::Value = serde_json::from_str(dry.trim()).unwrap();
    assert_eq!(value["assignee"], "agent:a", "{dry}");
    let token = value["plan_token"].as_str().unwrap().to_string();
    let (err, code) = run_err(
        &root,
        &db,
        &[
            "add_task",
            "second",
            "--assignee",
            "agent:b",
            "--plan-token",
            &token,
        ],
    );
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("PLAN_TOKEN_MISMATCH"), "{err}");
}
