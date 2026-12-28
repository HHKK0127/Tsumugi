// SPDX-License-Identifier: MIT OR Apache-2.0
//! 0.2.7: MCP dry-run returns `structuredContent.plan_token`; a write with a
//! matching `plan_token` succeeds, a mismatch is `PLAN_TOKEN_MISMATCH` with
//! zero writes, and omitting it keeps the old behaviour.

use std::collections::BTreeSet;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::json;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tsumugi")
}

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

fn tools_list(project: &Path, db: &Path, log: &Path) -> Vec<serde_json::Value> {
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
    for msg in [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize",
            "params":{"protocolVersion":"2025-11-25","capabilities":{},
                      "clientInfo":{"name":"t","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
    ] {
        writeln!(stdin, "{msg}").unwrap();
    }
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(line) {
            if value.get("id").and_then(|v| v.as_i64()) == Some(2) {
                return value["result"]["tools"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
            }
        }
    }
    Vec::new()
}

fn code(result: &serde_json::Value) -> String {
    result["structuredContent"]["error"]["code"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

fn token_of(result: &serde_json::Value) -> String {
    let token = result["structuredContent"]["plan_token"]
        .as_str()
        .unwrap_or_default();
    assert_eq!(
        token.len(),
        64,
        "dry-run must carry a sha256 token: {result}"
    );
    token.to_string()
}

fn setup() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let log = dir.path().join("errors.log");
    (dir, db, log)
}

fn add(dir: &Path, db: &Path, log: &Path, title: &str) -> String {
    let result = call_tool_result(dir, db, log, "add_task", json!({"title": title}));
    assert_ne!(result["isError"], true, "{result}");
    let conn = rusqlite::Connection::open(db).unwrap();
    conn.query_row(
        "SELECT t.id FROM tasks t JOIN projects p ON p.id = t.project_id
          WHERE p.root = ?1 AND t.title = ?2",
        rusqlite::params![dir.to_str().unwrap(), title],
        |row| row.get(0),
    )
    .unwrap()
}

fn status_of(dir: &Path, db: &Path, log: &Path, id: &str) -> String {
    let result = call_tool_result(dir, db, log, "get_task", json!({"task_id": id}));
    result["structuredContent"]["status"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

// Completeness: every tool whose input schema has `dry_run` also accepts
// `plan_token` (23 tools: 22 arg structs, AddTaskArgs serves add_task and
// add_subtask).
#[test]
fn every_dry_run_tool_accepts_plan_token() {
    let (dir, db, log) = setup();
    let tools = tools_list(dir.path(), &db, &log);
    let mut with_dry_run = BTreeSet::new();
    for tool in &tools {
        let name = tool["name"].as_str().unwrap_or_default().to_string();
        let properties = &tool["inputSchema"]["properties"];
        if properties.get("dry_run").is_some() {
            assert!(
                properties.get("plan_token").is_some(),
                "{name}: dry_run tool must accept plan_token in its schema: {properties}"
            );
            with_dry_run.insert(name);
        }
    }
    let expected: BTreeSet<String> = [
        "add_task",
        "add_subtask",
        "start_task",
        "complete_task",
        "archive_task",
        "unarchive_task",
        "restore_task",
        "purge_task",
        "update_task",
        "delete_task",
        "add_note",
        "compact_apply",
        "import_comments",
        "sync_comments",
        "hook_install",
        "auto_archive",
        "views",
        "export_markdown",
        "import_markdown",
        "merge_tasks",
        "unmerge",
        "uncompact",
        "use_project",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    assert_eq!(with_dry_run, expected, "dry_run tool list drifted");
}

// Dry-run token -> matching apply succeeds; a wrong token is refused with
// PLAN_TOKEN_MISMATCH and writes nothing; omitting the token still works.
#[test]
fn add_task_plan_token_roundtrip_and_mismatch() {
    let (dir, db, log) = setup();
    let dry = call_tool_result(
        dir.path(),
        &db,
        &log,
        "add_task",
        json!({"title": "alpha", "dry_run": true}),
    );
    assert_eq!(dry["isError"], false, "{dry}");
    let token = token_of(&dry);

    let wrong = call_tool_result(
        dir.path(),
        &db,
        &log,
        "add_task",
        json!({"title": "alpha", "plan_token": "0".repeat(64)}),
    );
    assert_eq!(code(&wrong), "PLAN_TOKEN_MISMATCH", "{wrong}");
    let wrong_text = wrong["content"][0]["text"].as_str().unwrap_or_default();
    assert!(
        wrong_text.contains("state or arguments changed"),
        "message should say both state and arguments: {wrong_text}"
    );
    let list = call_tool_result(dir.path(), &db, &log, "list_tasks", json!({"json": true}));
    let text = list["content"][0]["text"].as_str().unwrap_or_default();
    assert!(
        !text.contains("\"alpha\""),
        "mismatch must not write: {text}"
    );

    let ok = call_tool_result(
        dir.path(),
        &db,
        &log,
        "add_task",
        json!({"title": "alpha", "plan_token": token}),
    );
    assert_ne!(ok["isError"], true, "{ok}");

    // Omitting plan_token keeps the old write path.
    let plain = call_tool_result(dir.path(), &db, &log, "add_task", json!({"title": "beta"}));
    assert_ne!(plain["isError"], true, "{plain}");
    assert!(!add(dir.path(), &db, &log, "gamma").is_empty());
}

// The token also covers the inputs and the target's version: changing either
// after the dry-run is a mismatch, not a silent apply onto a newer state.
#[test]
fn plan_token_detects_input_and_state_drift() {
    let (dir, db, log) = setup();
    let id = add(dir.path(), &db, &log, "task");

    let dry = call_tool_result(
        dir.path(),
        &db,
        &log,
        "update_task",
        json!({"task_id": id, "title": "renamed", "dry_run": true}),
    );
    let token = token_of(&dry);

    // Bump the version so the reviewed state is no longer current.
    let note = call_tool_result(
        dir.path(),
        &db,
        &log,
        "add_note",
        json!({"task_id": id, "note": "moved on"}),
    );
    assert_ne!(note["isError"], true, "{note}");

    let stale = call_tool_result(
        dir.path(),
        &db,
        &log,
        "update_task",
        json!({"task_id": id, "title": "renamed", "plan_token": token}),
    );
    assert_eq!(code(&stale), "PLAN_TOKEN_MISMATCH", "{stale}");
    let after = call_tool_result(dir.path(), &db, &log, "get_task", json!({"task_id": id}));
    assert_eq!(after["structuredContent"]["title"], "task", "{after}");

    // A fresh dry-run yields a new token that applies.
    let fresh = call_tool_result(
        dir.path(),
        &db,
        &log,
        "update_task",
        json!({"task_id": id, "title": "renamed", "dry_run": true}),
    );
    let fresh_token = token_of(&fresh);
    assert_ne!(fresh_token, token);
    let ok = call_tool_result(
        dir.path(),
        &db,
        &log,
        "update_task",
        json!({"task_id": id, "title": "renamed", "plan_token": fresh_token}),
    );
    assert_ne!(ok["isError"], true, "{ok}");
    let after = call_tool_result(dir.path(), &db, &log, "get_task", json!({"task_id": id}));
    assert_eq!(after["structuredContent"]["title"], "renamed", "{after}");
}

// Representative plan-based / state-transition tools: dry-run tokens apply, a
// wrong token is refused with no state change.
#[test]
fn plan_token_covers_transitions_and_mutations() {
    let (dir, db, log) = setup();
    let call =
        |tool: &str, args: serde_json::Value| call_tool_result(dir.path(), &db, &log, tool, args);
    let id = add(dir.path(), &db, &log, "work");
    let bogus = "f".repeat(64);

    // start_task: wrong token leaves it todo; the dry-run token starts it.
    let dry = call("start_task", json!({"task_id": id, "dry_run": true}));
    let token = token_of(&dry);
    let bad = call("start_task", json!({"task_id": id, "plan_token": bogus}));
    assert_eq!(code(&bad), "PLAN_TOKEN_MISMATCH", "{bad}");
    assert_eq!(status_of(dir.path(), &db, &log, &id), "todo");
    let ok = call("start_task", json!({"task_id": id, "plan_token": token}));
    assert_ne!(ok["isError"], true, "{ok}");
    assert_eq!(status_of(dir.path(), &db, &log, &id), "in_progress");

    // complete_task.
    let dry = call("complete_task", json!({"task_ids": [id], "dry_run": true}));
    let token = token_of(&dry);
    let bad = call(
        "complete_task",
        json!({"task_ids": [id], "plan_token": bogus}),
    );
    assert_eq!(code(&bad), "PLAN_TOKEN_MISMATCH", "{bad}");
    assert_eq!(status_of(dir.path(), &db, &log, &id), "in_progress");
    let ok = call(
        "complete_task",
        json!({"task_ids": [id], "plan_token": token}),
    );
    assert_ne!(ok["isError"], true, "{ok}");

    // delete_task -> restore_task round trip.
    let dry = call("delete_task", json!({"task_ids": [id], "dry_run": true}));
    let token = token_of(&dry);
    let bad = call(
        "delete_task",
        json!({"task_ids": [id], "plan_token": bogus}),
    );
    assert_eq!(code(&bad), "PLAN_TOKEN_MISMATCH", "{bad}");
    let state = call("get_task", json!({"task_id": id}));
    assert!(
        state["structuredContent"]["deleted_at"].is_null(),
        "{state}"
    );
    let ok = call(
        "delete_task",
        json!({"task_ids": [id], "plan_token": token}),
    );
    assert_ne!(ok["isError"], true, "{ok}");

    let dry = call("restore_task", json!({"task_ids": [id], "dry_run": true}));
    let token = token_of(&dry);
    let bad = call(
        "restore_task",
        json!({"task_ids": [id], "plan_token": bogus}),
    );
    assert_eq!(code(&bad), "PLAN_TOKEN_MISMATCH", "{bad}");
    let ok = call(
        "restore_task",
        json!({"task_ids": [id], "plan_token": token}),
    );
    assert_ne!(ok["isError"], true, "{ok}");

    // merge_tasks.
    let other = add(dir.path(), &db, &log, "other");
    let dry = call(
        "merge_tasks",
        json!({"keep_id": id, "merge_ids": [other], "dry_run": true}),
    );
    let token = token_of(&dry);
    let bad = call(
        "merge_tasks",
        json!({"keep_id": id, "merge_ids": [other], "plan_token": bogus}),
    );
    assert_eq!(code(&bad), "PLAN_TOKEN_MISMATCH", "{bad}");
    assert_eq!(status_of(dir.path(), &db, &log, &other), "todo");
    let ok = call(
        "merge_tasks",
        json!({"keep_id": id, "merge_ids": [other], "plan_token": token}),
    );
    assert_ne!(ok["isError"], true, "{ok}");
    assert_eq!(status_of(dir.path(), &db, &log, &other), "merged");

    // views save: wrong token saves nothing.
    let dry = call(
        "views",
        json!({"action": "save", "name": "hi", "query": "status:todo", "dry_run": true}),
    );
    let token = token_of(&dry);
    let bad = call(
        "views",
        json!({"action": "save", "name": "hi", "query": "status:todo", "plan_token": bogus}),
    );
    assert_eq!(code(&bad), "PLAN_TOKEN_MISMATCH", "{bad}");
    let list = call("views", json!({"action": "list", "json": true}));
    let text = list["content"][0]["text"].as_str().unwrap_or_default();
    assert!(!text.contains("\"hi\""), "mismatch must not save: {text}");
    let ok = call(
        "views",
        json!({"action": "save", "name": "hi", "query": "status:todo", "plan_token": token}),
    );
    assert_ne!(ok["isError"], true, "{ok}");
}

// plan_token binds inputs the preview text does not print (status,
// description, note body, with_subtasks), and set_tags is a real update.
#[test]
fn plan_token_binds_unprinted_inputs_and_set_tags_apply() {
    let (dir, db, log) = setup();
    let call =
        |tool: &str, args: serde_json::Value| call_tool_result(dir.path(), &db, &log, tool, args);

    // add_task: status / description are not in the preview line, but are in
    // the token.
    let dry = call(
        "add_task",
        json!({"title": "a", "status": "todo", "dry_run": true}),
    );
    let token = token_of(&dry);
    let bad = call(
        "add_task",
        json!({"title": "a", "status": "done", "plan_token": token}),
    );
    assert_eq!(code(&bad), "PLAN_TOKEN_MISMATCH", "{bad}");
    let dry = call("add_task", json!({"title": "a", "dry_run": true}));
    let token = token_of(&dry);
    let bad = call(
        "add_task",
        json!({"title": "a", "description": "sneaked", "plan_token": token}),
    );
    assert_eq!(code(&bad), "PLAN_TOKEN_MISMATCH", "{bad}");
    let conn = rusqlite::Connection::open(&db).unwrap();
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM tasks", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 0, "a mismatch must not insert");

    // add_note: the body is bound, not just its length.
    let id = add(dir.path(), &db, &log, "a");
    let dry = call(
        "add_note",
        json!({"task_id": id, "note": "aaaa", "dry_run": true}),
    );
    let token = token_of(&dry);
    let bad = call(
        "add_note",
        json!({"task_id": id, "note": "bbbb", "plan_token": token}),
    );
    assert_eq!(code(&bad), "PLAN_TOKEN_MISMATCH", "{bad}");
    let ok = call(
        "add_note",
        json!({"task_id": id, "note": "aaaa", "plan_token": token}),
    );
    assert_ne!(ok["isError"], true, "{ok}");

    // update_task: set_tags applies (it used to be a no-op) and shows in the
    // preview diff.
    let dry = call(
        "update_task",
        json!({"task_id": id, "set_tags": ["Alpha", "#beta"], "dry_run": true}),
    );
    let text = dry["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(
        text.contains("tags:"),
        "dry run must show the tag change: {text}"
    );
    let token = token_of(&dry);
    let bad = call(
        "update_task",
        json!({"task_id": id, "set_tags": ["other"], "plan_token": token}),
    );
    assert_eq!(code(&bad), "PLAN_TOKEN_MISMATCH", "{bad}");
    let ok = call(
        "update_task",
        json!({"task_id": id, "set_tags": ["Alpha", "#beta"], "plan_token": token}),
    );
    assert_ne!(ok["isError"], true, "{ok}");
    let task = call("get_task", json!({"task_id": id}));
    assert_eq!(
        task["structuredContent"]["tags"],
        json!(["alpha", "beta"]),
        "{task}"
    );

    // update_task note: same length, different text is refused.
    let dry = call(
        "update_task",
        json!({"task_id": id, "note": "cccc", "dry_run": true}),
    );
    let token = token_of(&dry);
    let bad = call(
        "update_task",
        json!({"task_id": id, "note": "dddd", "plan_token": token}),
    );
    assert_eq!(code(&bad), "PLAN_TOKEN_MISMATCH", "{bad}");

    // complete_task with expected_version: with_subtasks is bound by the token.
    let version = call("get_task", json!({"task_id": id}))["structuredContent"]["version"]
        .as_i64()
        .unwrap();
    call("add_subtask", json!({"parent_id": id, "title": "child"}));
    let dry = call(
        "complete_task",
        json!({"task_ids": [id], "expected_version": version, "dry_run": true}),
    );
    let token = token_of(&dry);
    let bad = call(
        "complete_task",
        json!({
            "task_ids": [id],
            "expected_version": version,
            "with_subtasks": true,
            "plan_token": token
        }),
    );
    assert_eq!(code(&bad), "PLAN_TOKEN_MISMATCH", "{bad}");
    let after = call("get_task", json!({"task_id": id}));
    assert_eq!(after["structuredContent"]["status"], "todo", "{after}");
}

// archive_task with expected_version + with_subtasks used to ignore the
// subtasks flag; it now archives the descendants and the preview says so.
#[test]
fn archive_task_with_expected_version_archives_subtasks() {
    let (dir, db, log) = setup();
    let call =
        |tool: &str, args: serde_json::Value| call_tool_result(dir.path(), &db, &log, tool, args);
    let id = add(dir.path(), &db, &log, "parent");
    let child = call("add_subtask", json!({"parent_id": id, "title": "child"}));
    assert_ne!(child["isError"], true, "{child}");
    let version = call("get_task", json!({"task_id": id}))["structuredContent"]["version"]
        .as_i64()
        .unwrap();
    let dry = call(
        "archive_task",
        json!({
            "task_ids": [id],
            "expected_version": version,
            "with_subtasks": true,
            "dry_run": true
        }),
    );
    let text = dry["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(text.contains("subtasks"), "{text}");
    let token = token_of(&dry);
    let ok = call(
        "archive_task",
        json!({
            "task_ids": [id],
            "expected_version": version,
            "with_subtasks": true,
            "plan_token": token
        }),
    );
    assert_ne!(ok["isError"], true, "{ok}");
    let conn = rusqlite::Connection::open(&db).unwrap();
    let statuses: Vec<(String, String)> = conn
        .prepare("SELECT id, status FROM tasks WHERE id LIKE '1%' ORDER BY id")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(
        statuses,
        vec![
            ("1".to_string(), "archived".to_string()),
            ("1.1".to_string(), "archived".to_string())
        ]
    );
}
