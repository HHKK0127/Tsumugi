// SPDX-License-Identifier: MIT OR Apache-2.0
//! M5: the MCP `json: true` output contract.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use tsumugi::errors::{ErrorCode, Logger, RecordInput};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tsumugi")
}

/// The full `result` object (so tests can read `structuredContent`).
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
    let init = serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": "2025-11-25", "capabilities": {},
                   "clientInfo": {"name": "t", "version": "1"}}
    });
    let call = serde_json::json!({
        "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": {"name": tool, "arguments": args}
    });
    writeln!(stdin, "{init}").unwrap();
    writeln!(
        stdin,
        "{}",
        serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"})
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

fn call_tool(project: &Path, db: &Path, log: &Path, tool: &str, args: serde_json::Value) -> String {
    call_tool_result(project, db, log, tool, args)["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

fn run_cli(cwd: &Path, envs: &[(&str, &str)], args: &[&str]) -> String {
    let mut cmd = Command::new(bin());
    cmd.current_dir(cwd).args(args);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    String::from_utf8_lossy(&out.stdout).trim_end().to_string()
}

fn setup() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let log = dir.path().join("errors.log");
    (dir, db, log)
}

// ready: `json:true` returns the M5 envelope; default stays Markdown.
#[test]
fn ready_json_and_default() {
    let (dir, db, log) = setup();
    for title in ["a", "b"] {
        call_tool(
            dir.path(),
            &db,
            &log,
            "add_task",
            serde_json::json!({"title": title}),
        );
    }
    let json = call_tool(
        dir.path(),
        &db,
        &log,
        "ready",
        serde_json::json!({"json": true}),
    );
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value["v"], 1);
    assert_eq!(value["total"], 2);
    assert_eq!(value["truncated"], false);
    let keys: Vec<&str> = value["records"][0]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(keys[0], "id");
    assert!(keys.contains(&"title"));

    let default = call_tool(dir.path(), &db, &log, "ready", serde_json::json!({}));
    assert!(default.contains("## Ready"), "{default}");
}

// stats / errors: json envelopes.
#[test]
fn stats_and_errors_json() {
    let (dir, db, log) = setup();
    call_tool(
        dir.path(),
        &db,
        &log,
        "add_task",
        serde_json::json!({"title": "a"}),
    );
    call_tool(
        dir.path(),
        &db,
        &log,
        "update_task",
        serde_json::json!({"task_id": "1", "status": "nope", "dry_run": true}),
    );

    let stats = call_tool(
        dir.path(),
        &db,
        &log,
        "stats",
        serde_json::json!({"json": true}),
    );
    let value: serde_json::Value = serde_json::from_str(&stats).unwrap();
    assert_eq!(value["v"], 1);
    assert!(value["total"].as_u64().unwrap() >= 1);

    let errors = call_tool(
        dir.path(),
        &db,
        &log,
        "errors",
        serde_json::json!({"json": true}),
    );
    let value: serde_json::Value = serde_json::from_str(&errors).unwrap();
    assert_eq!(value["v"], 1);
    assert_eq!(value["total"], 1);
    assert_eq!(value["records"][0]["code"], "VALIDATION");
}

// M5-11: MCP `json:true` equals CLI `--json` for the same explicit args.
#[test]
fn mcp_json_matches_cli_json() {
    let (dir, db, log) = setup();
    // One error record so `errors` has something to show.
    Logger::with_path(&log).record(RecordInput {
        tool: "merge_tasks",
        code: ErrorCode::VersionConflict,
        message: "conflict on #12",
        task_id: Some("12"),
        args: Some(r#"{"keep_id":"12"}"#),
        args_truncated: false,
        project_root: None,
        backtrace: None,
        schema_version: 7,
    });
    let envs = [
        ("TSUMUGI_DB", db.to_str().unwrap()),
        ("TSUMUGI_ERROR_LOG", log.to_str().unwrap()),
    ];
    let cli = run_cli(dir.path(), &envs, &["errors", "--json", "--limit", "50"]);
    let mcp = call_tool(
        dir.path(),
        &db,
        &log,
        "errors",
        serde_json::json!({"json": true, "limit": 50}),
    );
    assert_eq!(cli, mcp, "CLI --json and MCP json:true must match");
    assert!(cli.contains("\"code\":\"VERSION_CONFLICT\""), "{cli}");
}

// 1-2: `json:true` wins over the deprecated `format:"json"`.
#[test]
fn json_wins_over_format_json() {
    let (dir, db, log) = setup();
    call_tool(
        dir.path(),
        &db,
        &log,
        "add_task",
        serde_json::json!({"title": "a"}),
    );

    // Both set: the M5 envelope (v/records) wins, not the legacy shape.
    let out = call_tool(
        dir.path(),
        &db,
        &log,
        "list_tasks",
        serde_json::json!({"json": true, "format": "json"}),
    );
    let value: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(value["v"], 1, "{out}");
    assert!(value.get("records").is_some(), "{out}");
    assert!(
        value.get("tasks").is_none(),
        "legacy shape must not win: {out}"
    );

    // Only the deprecated flag: the legacy shape is still produced.
    let legacy = call_tool(
        dir.path(),
        &db,
        &log,
        "list_tasks",
        serde_json::json!({"format": "json"}),
    );
    let value: serde_json::Value = serde_json::from_str(&legacy).unwrap();
    assert!(value.get("tasks").is_some(), "{legacy}");
    assert!(value.get("records").is_none(), "{legacy}");
}

// A. `get_active_tasks` marks a cut title, and `max_title` defaults to none.
#[test]
fn get_active_tasks_max_title_marks_truncation() {
    let (dir, db, log) = setup();
    // Longer than the default 120, so the default itself truncates.
    let long = "x".repeat(200);
    call_tool(
        dir.path(),
        &db,
        &log,
        "add_task",
        serde_json::json!({"title": long}),
    );

    // The markdown one-line summary ends with an ellipsis.
    let md = call_tool(
        dir.path(),
        &db,
        &log,
        "get_active_tasks",
        serde_json::json!({"max_title": 10}),
    );
    assert!(md.contains('…'), "markdown summary must show the cut: {md}");

    // The structured row carries `title_truncated: true`.
    let json = call_tool(
        dir.path(),
        &db,
        &log,
        "get_active_tasks",
        serde_json::json!({"format": "json", "max_title": 10}),
    );
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    let title = value["tasks"][0]["title"].as_str().unwrap();
    assert_eq!(title.chars().count(), 10, "{json}");
    assert!(title.ends_with('…'), "{json}");
    assert_eq!(value["tasks"][0]["title_truncated"], true, "{json}");

    // The default is 120 (same as `list --max-title`): a 200-char title is cut
    // and flagged.
    let out = call_tool(
        dir.path(),
        &db,
        &log,
        "get_active_tasks",
        serde_json::json!({"format": "json"}),
    );
    let value: serde_json::Value = serde_json::from_str(&out).unwrap();
    let title = value["tasks"][0]["title"].as_str().unwrap();
    assert_eq!(title.chars().count(), 120, "{out}");
    assert!(title.ends_with('…'), "{out}");
    assert_eq!(value["tasks"][0]["title_truncated"], true, "{out}");

    // `max_title: 0` is unlimited: no cut, no flag.
    let out = call_tool(
        dir.path(),
        &db,
        &log,
        "get_active_tasks",
        serde_json::json!({"format": "json", "max_title": 0}),
    );
    let value: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        value["tasks"][0]["title"].as_str().unwrap().chars().count(),
        200,
        "{out}"
    );
    assert!(value["tasks"][0].get("title_truncated").is_none(), "{out}");
}

// update_task with no fields is a true no-op: the version must not move.
#[test]
fn update_task_noop_does_not_bump_version() {
    let (dir, db, log) = setup();
    call_tool(
        dir.path(),
        &db,
        &log,
        "add_task",
        serde_json::json!({"title": "t"}),
    );
    let version = |db: &Path| -> i64 {
        rusqlite::Connection::open(db)
            .unwrap()
            .query_row("SELECT version FROM tasks WHERE id = '1'", [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(version(&db), 1);
    let out = call_tool(
        dir.path(),
        &db,
        &log,
        "update_task",
        serde_json::json!({"task_id": "1"}),
    );
    assert!(out.contains("0 field(s) changed"), "{out}");
    assert_eq!(version(&db), 1, "a no-op update must not bump the version");
}

// update_task(note) delegates to add_note: it writes a note and bumps the
// version exactly once, instead of being silently ignored.
#[test]
fn update_task_note_is_applied() {
    let (dir, db, log) = setup();
    call_tool(
        dir.path(),
        &db,
        &log,
        "add_task",
        serde_json::json!({"title": "t"}),
    );
    let snapshot = |db: &Path| -> (i64, i64) {
        let conn = rusqlite::Connection::open(db).unwrap();
        (
            conn.query_row("SELECT version FROM tasks WHERE id = '1'", [], |r| r.get(0))
                .unwrap(),
            conn.query_row("SELECT COUNT(*) FROM notes WHERE task_id = '1'", [], |r| {
                r.get(0)
            })
            .unwrap(),
        )
    };
    let out = call_tool(
        dir.path(),
        &db,
        &log,
        "update_task",
        serde_json::json!({"task_id": "1", "note": "hello"}),
    );
    assert!(out.contains("note added"), "{out}");
    assert_eq!(snapshot(&db).1, 1, "the note must be written");
    assert_eq!(snapshot(&db).0, 2, "note-only bumps the version once");

    // An empty note is rejected, not silently ignored.
    let out = call_tool(
        dir.path(),
        &db,
        &log,
        "update_task",
        serde_json::json!({"task_id": "1", "note": "   "}),
    );
    assert!(out.contains("VALIDATION"), "{out}");
    assert_eq!(snapshot(&db).1, 1, "the empty note must not be written");
    assert_eq!(snapshot(&db).0, 2);
}

// 3: mutations return the new version in structuredContent (single id flat,
// many ids as {tasks,count}); a dry run returns none.
#[test]
fn mutations_return_the_new_version() {
    let (dir, db, log) = setup();
    let call =
        |tool: &str, args: serde_json::Value| call_tool_result(dir.path(), &db, &log, tool, args);
    call("add_task", serde_json::json!({"title": "a"}));
    call("add_task", serde_json::json!({"title": "b"}));

    // Single id: a flat record.
    let sc = call("start_task", serde_json::json!({"task_id": "1"}))["structuredContent"].clone();
    assert_eq!(sc["id"], "1", "{sc}");
    assert_eq!(sc["display_id"], "#001", "{sc}");
    assert_eq!(sc["version"], 2, "{sc}");
    assert_eq!(sc["status"], "in_progress", "{sc}");

    // Many ids: {tasks, count}.
    let sc =
        call("archive_task", serde_json::json!({"task_ids": ["2"]}))["structuredContent"].clone();
    assert_eq!(sc["count"], 1, "{sc}");
    assert_eq!(sc["tasks"][0]["id"], "2", "{sc}");
    assert_eq!(sc["tasks"][0]["version"], 2, "{sc}");
    assert_eq!(sc["tasks"][0]["status"], "archived", "{sc}");

    // A dry run reports no version (nothing changed).
    let result = call(
        "archive_task",
        serde_json::json!({"task_ids": ["2"], "dry_run": true}),
    );
    assert!(result.get("structuredContent").is_none(), "{result}");
}

// The multi-id records must be unambiguous: merge says which row survives,
// delete/restore expose `deleted`, and purge reports the count (the rows are
// gone, so `tasks` is empty).
#[test]
fn mutation_details_are_unambiguous() {
    let (dir, db, log) = setup();
    let call =
        |tool: &str, args: serde_json::Value| call_tool_result(dir.path(), &db, &log, tool, args);
    for title in ["a", "b", "c"] {
        call("add_task", serde_json::json!({"title": title}));
    }

    let sc = call(
        "merge_tasks",
        serde_json::json!({"keep_id": "1", "merge_ids": ["2"]}),
    )["structuredContent"]
        .clone();
    assert_eq!(sc["tasks"][0]["role"], "keep", "{sc}");
    assert_eq!(sc["tasks"][1]["role"], "source", "{sc}");
    assert_eq!(sc["tasks"][1]["status"], "merged", "{sc}");

    let sc =
        call("delete_task", serde_json::json!({"task_ids": ["3"]}))["structuredContent"].clone();
    assert_eq!(sc["tasks"][0]["deleted"], true, "{sc}");
    assert_eq!(sc["tasks"][0]["status"], "todo", "{sc}");

    let sc =
        call("restore_task", serde_json::json!({"task_ids": ["3"]}))["structuredContent"].clone();
    assert_eq!(sc["tasks"][0]["deleted"], false, "{sc}");

    let sc = call(
        "purge_task",
        serde_json::json!({"task_ids": ["3"], "force": true}),
    )["structuredContent"]
        .clone();
    assert_eq!(sc["count"], 1, "{sc}");
    assert_eq!(sc["tasks"].as_array().unwrap().len(), 0, "{sc}");
}

// Every error goes through `error_result_details`, and the dry-run and
// production paths return the same code.
#[test]
fn error_codes_are_uniform() {
    let (dir, db, log) = setup();
    let code = |tool: &str, args: serde_json::Value| -> String {
        let result = call_tool_result(dir.path(), &db, &log, tool, args);
        result["structuredContent"]["error"]["code"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    };
    // start_task NOT_FOUND: dry-run and production agree.
    assert_eq!(
        code("start_task", serde_json::json!({"task_id": "999"})),
        "NOT_FOUND"
    );
    assert_eq!(
        code(
            "start_task",
            serde_json::json!({"task_id": "999", "dry_run": true})
        ),
        "NOT_FOUND"
    );
    // add_subtask without a parent is VALIDATION.
    assert_eq!(
        code("add_subtask", serde_json::json!({"title": "s"})),
        "VALIDATION"
    );
    // An empty note is VALIDATION, not a bare string.
    call_tool(
        dir.path(),
        &db,
        &log,
        "add_task",
        serde_json::json!({"title": "t"}),
    );
    assert_eq!(
        code(
            "add_note",
            serde_json::json!({"task_id": "1", "note": "   "})
        ),
        "VALIDATION"
    );
}

// add_subtask must not drop arguments: `blocks` creates an edge, `force`
// bypasses the duplicate guard, and a missing parent returns the same code on
// the dry-run and write paths.
#[test]
fn add_subtask_applies_all_arguments() {
    let (dir, db, log) = setup();
    let call =
        |tool: &str, args: serde_json::Value| call_tool_result(dir.path(), &db, &log, tool, args);
    let code = |result: serde_json::Value| -> String {
        result["structuredContent"]["error"]["code"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    };
    call("add_task", serde_json::json!({"title": "parent"}));
    call("add_task", serde_json::json!({"title": "blocker"}));

    // blocks -> an edge is created.
    call(
        "add_subtask",
        serde_json::json!({"title": "child", "parent_id": "1", "blocks": ["2"]}),
    );
    let edges: i64 = rusqlite::Connection::open(&db)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM task_blockers WHERE task_id = '1.1' AND blocker_id = '2'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(edges, 1, "the block edge must be created");

    // Duplicate title: DUPLICATE without force, created with force.
    let dup = call(
        "add_subtask",
        serde_json::json!({"title": "child", "parent_id": "1"}),
    );
    assert_eq!(code(dup), "DUPLICATE");
    let forced = call(
        "add_subtask",
        serde_json::json!({"title": "child", "parent_id": "1", "force": true}),
    );
    assert!(
        forced.get("structuredContent").is_none()
            || forced["structuredContent"].get("error").is_none(),
        "force must add anyway: {forced}"
    );

    // Missing parent: NOT_FOUND on both paths.
    assert_eq!(
        code(call(
            "add_subtask",
            serde_json::json!({"title": "x", "parent_id": "999"})
        )),
        "NOT_FOUND"
    );
    assert_eq!(
        code(call(
            "add_subtask",
            serde_json::json!({"title": "x", "parent_id": "999", "dry_run": true})
        )),
        "NOT_FOUND"
    );
}

// get_task must return exactly the CLI `show` record, so the MCP and CLI
// surfaces cannot drift.
#[test]
fn get_task_matches_show() {
    let (dir, db, log) = setup();
    call_tool(
        dir.path(),
        &db,
        &log,
        "add_task",
        serde_json::json!({"title": "hello"}),
    );
    call_tool(
        dir.path(),
        &db,
        &log,
        "add_note",
        serde_json::json!({"task_id": "1", "note": "a note"}),
    );

    let mcp = call_tool_result(
        dir.path(),
        &db,
        &log,
        "get_task",
        serde_json::json!({"task_id": "1"}),
    );
    let mcp_json = mcp["structuredContent"].clone();

    let out = Command::new(bin())
        .current_dir(dir.path())
        .env("TSUMUGI_DB", &db)
        .env("TSUMUGI_ERROR_LOG", &log)
        .args(["show", "1"])
        .output()
        .unwrap();
    let cli_json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();

    assert_eq!(mcp_json, cli_json, "get_task must equal `show`");
}

// add_note returns the new note id and version in structuredContent.
#[test]
fn add_note_returns_note_id_and_version() {
    let (dir, db, log) = setup();
    let call =
        |tool: &str, args: serde_json::Value| call_tool_result(dir.path(), &db, &log, tool, args);
    call("add_task", serde_json::json!({"title": "t"}));
    let sc = call(
        "add_note",
        serde_json::json!({"task_id": "1", "note": "hi"}),
    )["structuredContent"]
        .clone();
    assert_eq!(sc["id"], "1", "{sc}");
    assert_eq!(sc["note_id"], 1, "{sc}");
    assert_eq!(sc["version"], 2, "{sc}");
}

// add_task(quiet=true) returns a single line.
#[test]
fn add_task_quiet_returns_one_line() {
    let (dir, db, log) = setup();
    let out = call_tool(
        dir.path(),
        &db,
        &log,
        "add_task",
        serde_json::json!({"title": "a", "quiet": true}),
    );
    assert!(!out.contains('\n'), "quiet must be one line: {out:?}");
    assert!(out.contains("#001"), "{out}");
}

// project_info on an empty project points at projects that do have tasks.
#[test]
fn project_info_guides_when_empty() {
    let (dir, db, log) = setup();
    call_tool(
        dir.path(),
        &db,
        &log,
        "add_task",
        serde_json::json!({"title": "a"}),
    );
    let empty = dir.path().join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    let out = call_tool(
        dir.path(),
        &db,
        &log,
        "project_info",
        serde_json::json!({"project": empty.to_str().unwrap()}),
    );
    assert!(out.contains("No tasks here"), "{out}");
    assert!(out.contains("use_project"), "{out}");
}

// update_task's plan-time errors carry an explicit code, so the commit_error
// fallback (INTERNAL) is reserved for unexpected errors. A missing task is
// NOT_FOUND, not a guessed VALIDATION.
#[test]
fn update_task_plan_errors_carry_codes() {
    let (dir, db, log) = setup();
    let code = |tool: &str, args: serde_json::Value| -> String {
        call_tool_result(dir.path(), &db, &log, tool, args)["structuredContent"]["error"]["code"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    };
    call_tool(
        dir.path(),
        &db,
        &log,
        "add_task",
        serde_json::json!({"title": "blocker"}),
    );
    call_tool(
        dir.path(),
        &db,
        &log,
        "add_task",
        serde_json::json!({"title": "blocked", "blocks": ["1"]}),
    );

    assert_eq!(
        code(
            "update_task",
            serde_json::json!({"task_id": "999", "title": "x"})
        ),
        "NOT_FOUND"
    );
    assert_eq!(
        code(
            "update_task",
            serde_json::json!({"task_id": "1", "status": "nope"})
        ),
        "VALIDATION"
    );
    assert_eq!(
        code(
            "update_task",
            serde_json::json!({"task_id": "2", "status": "in_progress"})
        ),
        "NOT_READY"
    );
}

// update_task parent_id is three-state over MCP: set, detach, and it rejects a
// cycle and a missing parent.
#[test]
fn update_task_parent_id_three_states() {
    let (dir, db, log) = setup();
    let call =
        |tool: &str, args: serde_json::Value| call_tool_result(dir.path(), &db, &log, tool, args);
    call("add_task", serde_json::json!({"title": "a"}));
    call("add_task", serde_json::json!({"title": "b"}));

    call(
        "update_task",
        serde_json::json!({"task_id": "2", "parent_id": "1"}),
    );
    assert_eq!(
        call("get_task", serde_json::json!({"task_id": "2"}))["structuredContent"]["parent_id"],
        "1"
    );

    let code = |tool: &str, args: serde_json::Value| -> String {
        call(tool, args)["structuredContent"]["error"]["code"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    };
    assert_eq!(
        code(
            "update_task",
            serde_json::json!({"task_id": "1", "parent_id": "2"})
        ),
        "CYCLE"
    );
    assert_eq!(
        code(
            "update_task",
            serde_json::json!({"task_id": "1", "parent_id": "999"})
        ),
        "NOT_FOUND"
    );

    call(
        "update_task",
        serde_json::json!({"task_id": "2", "parent_id": null}),
    );
    assert!(
        call("get_task", serde_json::json!({"task_id": "2"}))["structuredContent"]["parent_id"]
            .is_null()
    );
}
