// SPDX-License-Identifier: MIT OR Apache-2.0
//! 0.2.7: the MCP dry-run paths validate before they build a preview, so an
//! invalid priority / status / view query fails with the same VALIDATION code
//! on both the dry-run and the real write, and a dry-run never previews an
//! operation the gate would refuse.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::json;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tsumugi")
}

/// The full JSON-RPC `result` object (plus `isError` / structuredContent).
fn call_tool_result(
    project: &Path,
    db: &Path,
    log: &Path,
    tool: &str,
    args: serde_json::Value,
) -> serde_json::Value {
    let mut child = Command::new(bin())
        .env("TSUMUGI_DB", db)
        .env("TSUMUGI_ERROR_LOG", log)
        .current_dir(project)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let init = json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": "2025-11-25", "capabilities": {},
                   "clientInfo": {"name": "t", "version": "1"}}
    });
    let call = json!({
        "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": {"name": tool, "arguments": args}
    });
    writeln!(stdin, "{init}").unwrap();
    writeln!(
        stdin,
        "{}",
        json!({"jsonrpc":"2.0","method":"notifications/initialized"})
    )
    .unwrap();
    writeln!(stdin, "{call}").unwrap();
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(line) {
            if value.get("id").and_then(|v| v.as_i64()) == Some(2) {
                return value["result"].clone();
            }
        }
    }
    serde_json::Value::Null
}

fn error_code(result: &serde_json::Value) -> String {
    result["structuredContent"]["error"]["code"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

fn setup() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let log = dir.path().join("errors.log");
    (dir, db, log)
}

// An invalid priority / status on add_task fails the same way in dry-run and
// in the real write (VALIDATION), and the dry-run writes nothing.
#[test]
fn add_task_dry_run_validates_priority_and_status() {
    let (dir, db, log) = setup();
    for (field, value) in [("priority", "nope"), ("status", "nope")] {
        let mut args = json!({"title": "x"});
        args[field] = json!(value);

        let mut dry = args.clone();
        dry["dry_run"] = json!(true);
        let dry_result = call_tool_result(dir.path(), &db, &log, "add_task", dry);
        assert_eq!(dry_result["isError"], true, "{dry_result}");
        assert_eq!(error_code(&dry_result), "VALIDATION", "{dry_result}");

        let real_result = call_tool_result(dir.path(), &db, &log, "add_task", args);
        assert_eq!(real_result["isError"], true, "{real_result}");
        assert_eq!(error_code(&real_result), "VALIDATION", "{real_result}");
    }

    // Nothing was created by any of the refused calls.
    let list = call_tool_result(dir.path(), &db, &log, "list_tasks", json!({"json": true}));
    let text = list["content"][0]["text"].as_str().unwrap_or_default();
    assert!(!text.contains("\"title\":\"x\""), "{text}");
}

// The same gate applies to add_subtask's preview.
#[test]
fn add_subtask_dry_run_validates_priority_and_status() {
    let (dir, db, log) = setup();
    let parent = call_tool_result(
        dir.path(),
        &db,
        &log,
        "add_task",
        json!({"title": "parent"}),
    );
    assert_ne!(parent["isError"], true, "{parent}");

    for (field, value) in [("priority", "nope"), ("status", "nope")] {
        let mut args = json!({"title": "child", "parent_id": "1"});
        args[field] = json!(value);
        let mut dry = args.clone();
        dry["dry_run"] = json!(true);
        let dry_result = call_tool_result(dir.path(), &db, &log, "add_subtask", dry);
        assert_eq!(error_code(&dry_result), "VALIDATION", "{dry_result}");
        let real_result = call_tool_result(dir.path(), &db, &log, "add_subtask", args);
        assert_eq!(error_code(&real_result), "VALIDATION", "{real_result}");
    }
}

// `views save` rejects a broken query before the dry-run preview too.
#[test]
fn views_save_dry_run_validates_the_query() {
    let (dir, db, log) = setup();
    let dry = call_tool_result(
        dir.path(),
        &db,
        &log,
        "views",
        json!({"action": "save", "name": "bad", "query": "stat:todo", "dry_run": true}),
    );
    assert_eq!(dry["isError"], true, "{dry}");
    assert_eq!(error_code(&dry), "VALIDATION", "{dry}");

    let real = call_tool_result(
        dir.path(),
        &db,
        &log,
        "views",
        json!({"action": "save", "name": "bad", "query": "stat:todo"}),
    );
    assert_eq!(error_code(&real), "VALIDATION", "{real}");

    let list = call_tool_result(
        dir.path(),
        &db,
        &log,
        "views",
        json!({"action": "list", "json": true}),
    );
    let text = list["content"][0]["text"].as_str().unwrap_or_default();
    assert!(
        !text.contains("bad"),
        "a rejected view must not be saved: {text}"
    );
}

// add_note: an empty note is VALIDATION on the preview as well as the write.
#[test]
fn add_note_dry_run_validates_the_body() {
    let (dir, db, log) = setup();
    call_tool_result(dir.path(), &db, &log, "add_task", json!({"title": "t"}));
    for dry in [false, true] {
        let result = call_tool_result(
            dir.path(),
            &db,
            &log,
            "add_note",
            json!({"task_id": "1", "note": "  ", "dry_run": dry}),
        );
        assert_eq!(error_code(&result), "VALIDATION", "{result}");
    }
}

// 0.2.8 A: add_task / add_subtask validate the parent and blockers before the
// dry-run preview, with the same codes as the write.
#[test]
fn add_tools_dry_run_validate_parent_and_blockers() {
    let (dir, db, log) = setup();
    let call =
        |tool: &str, args: serde_json::Value| call_tool_result(dir.path(), &db, &log, tool, args);
    let parent = call("add_task", json!({"title": "p"}));
    assert_ne!(parent["isError"], true, "{parent}");
    let blocker = call("add_task", json!({"title": "b"}));
    assert_ne!(blocker["isError"], true, "{blocker}");
    let dead = call("add_task", json!({"title": "d"}));
    assert_ne!(dead["isError"], true, "{dead}");
    let _ = call("delete_task", json!({"task_ids": ["3"]}));

    // Missing parent: NOT_FOUND on both paths.
    for dry in [true, false] {
        let r = call(
            "add_task",
            json!({"title": "child", "parent_id": "999", "dry_run": dry}),
        );
        assert_eq!(error_code(&r), "NOT_FOUND", "parent dry={dry}: {r}");
    }
    // Missing blocker: NOT_FOUND on both paths.
    for dry in [true, false] {
        let r = call(
            "add_task",
            json!({"title": "blocked", "blocks": ["999"], "dry_run": dry}),
        );
        assert_eq!(error_code(&r), "NOT_FOUND", "blocker dry={dry}: {r}");
    }
    // Deleted blocker: VALIDATION on both paths.
    for dry in [true, false] {
        let r = call(
            "add_task",
            json!({"title": "blocked", "blocks": ["3"], "dry_run": dry}),
        );
        assert_eq!(error_code(&r), "VALIDATION", "dead blocker dry={dry}: {r}");
    }
    // add_subtask's blockers are validated too.
    for dry in [true, false] {
        let r = call(
            "add_subtask",
            json!({"title": "sub", "parent_id": "1", "blocks": ["999"], "dry_run": dry}),
        );
        assert_eq!(error_code(&r), "NOT_FOUND", "subtask dry={dry}: {r}");
    }
    // Self-block by the id the new task would get: VALIDATION on both paths.
    for dry in [true, false] {
        let r = call(
            "add_task",
            json!({"title": "self", "blocks": ["4"], "dry_run": dry}),
        );
        assert_eq!(error_code(&r), "VALIDATION", "self-block dry={dry}: {r}");
    }
    // A valid blocker still passes the dry run and the write.
    let dry = call(
        "add_task",
        json!({"title": "ok", "blocks": ["2"], "dry_run": true}),
    );
    assert_ne!(dry["isError"], true, "{dry}");
    let real = call("add_task", json!({"title": "ok", "blocks": ["2"]}));
    assert_ne!(real["isError"], true, "{real}");
}

// 0.2.8 B: sync_comments maps plan failures (git diff/scan/config) to
// VALIDATION and store/IO failures at commit to INTERNAL.
#[test]
fn sync_comments_error_classification() {
    let (dir, db, log) = setup();
    // Not a git repository: the plan's git diff fails -> VALIDATION.
    let plan_err = call_tool_result(
        dir.path(),
        &db,
        &log,
        "sync_comments",
        json!({"dry_run": true}),
    );
    assert_eq!(error_code(&plan_err), "VALIDATION", "{plan_err}");

    // A valid plan with `full: true` scanning a TODO file, then make the store
    // reject the insert (simulating a disk/DB failure at commit) -> INTERNAL.
    std::fs::write(dir.path().join("a.rs"), "// TODO: make it fail\n").unwrap();
    let dry = call_tool_result(
        dir.path(),
        &db,
        &log,
        "sync_comments",
        json!({"full": true, "dry_run": true}),
    );
    assert_ne!(dry["isError"], true, "{dry}");
    let token = dry["structuredContent"]["plan_token"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert_eq!(token.len(), 64, "{dry}");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER fail_insert BEFORE INSERT ON tasks
         BEGIN SELECT RAISE(ABORT, 'simulated disk failure'); END;",
    )
    .unwrap();
    let commit_err = call_tool_result(
        dir.path(),
        &db,
        &log,
        "sync_comments",
        json!({"full": true, "apply": true, "plan_token": token}),
    );
    assert_eq!(error_code(&commit_err), "INTERNAL", "{commit_err}");
}
