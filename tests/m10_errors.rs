// SPDX-License-Identifier: MIT OR Apache-2.0
//! M10: the persistent error log.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use tsumugi::errors::{self, ErrorCode, Logger, RecordInput};

fn logger(dir: &Path) -> Logger {
    Logger::with_path(dir.join("errors.log"))
}

fn input<'a>(tool: &'a str, code: ErrorCode, message: &'a str) -> RecordInput<'a> {
    RecordInput {
        tool,
        code,
        message,
        task_id: None,
        args: None,
        args_truncated: false,
        project_root: None,
        backtrace: None,
        schema_version: 7,
    }
}

fn raw_lines(logger: &Logger) -> Vec<String> {
    std::fs::read_to_string(logger.path())
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

// M10-1: every code is written with its code and tool.
#[test]
fn every_code_is_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let logger = logger(dir.path());
    let codes = [
        ErrorCode::Blocked,
        ErrorCode::WipLimit,
        ErrorCode::VersionConflict,
        ErrorCode::Sql,
        ErrorCode::Io,
        ErrorCode::Panic,
        ErrorCode::Internal,
    ];
    for code in codes {
        logger.record(input("merge_tasks", code, "boom"));
    }
    let records = logger.read(None, None, 100).unwrap();
    assert_eq!(records.len(), codes.len());
    for record in &records {
        assert_eq!(record.tool, "merge_tasks");
        assert!(
            codes.iter().any(|c| c.as_str() == record.code),
            "{}",
            record.code
        );
    }
}

// M10-2: a panic is recorded as PANIC before the process unwinds.
#[test]
fn panic_is_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let logger = logger(dir.path());
    // Install only if no other test has (the hook is process-global).
    errors::install_panic_hook(logger.clone());
    let caught = std::panic::catch_unwind(|| panic!("kaboom"));
    assert!(caught.is_err());
    let records = logger.read(None, Some("PANIC"), 10).unwrap();
    assert_eq!(records.len(), 1, "panic must be logged");
    assert!(records[0].message.contains("kaboom"));
}

// M10-3: the log is a file, so a read-only DB still records errors.
#[test]
fn records_while_db_is_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    std::fs::write(&db, b"not a real db").unwrap();
    let mut perms = std::fs::metadata(&db).unwrap().permissions();
    perms.set_readonly(true);
    std::fs::set_permissions(&db, perms).unwrap();

    let logger = logger(dir.path());
    logger.record(input("sync_comments", ErrorCode::Io, "disk on fire"));
    assert_eq!(raw_lines(&logger).len(), 1);
}

// M10-4: repeated failures are never deduplicated.
#[test]
fn repeats_are_not_thinned() {
    let dir = tempfile::tempdir().unwrap();
    let logger = logger(dir.path());
    for _ in 0..7 {
        logger.record(input("complete_task", ErrorCode::Blocked, "blocked by #2"));
    }
    assert_eq!(logger.read(None, None, 100).unwrap().len(), 7);
}

// M10-5: a long message is cut to 500 chars + `…`, and the line stays small.
#[test]
fn long_message_is_truncated() {
    let dir = tempfile::tempdir().unwrap();
    let logger = logger(dir.path());
    let huge = "x".repeat(1000);
    let big_bt = "y".repeat(5000);
    logger.record(RecordInput {
        tool: "x",
        code: ErrorCode::Io,
        message: &huge,
        task_id: None,
        args: None,
        args_truncated: false,
        project_root: None,
        backtrace: Some(&big_bt),
        schema_version: 7,
    });
    let lines = raw_lines(&logger);
    assert_eq!(lines.len(), 1);
    assert!(
        lines[0].len() <= 3500,
        "record was {} bytes",
        lines[0].len()
    );
    let record: errors::ErrorRecord = serde_json::from_str(&lines[0]).unwrap();
    assert_eq!(record.message.chars().count(), 501, "500 chars + ellipsis");
    assert!(record.message.ends_with('…'));
}

// M10-6: `--clear` empties the log and appends resume.
#[test]
fn clear_then_append() {
    let dir = tempfile::tempdir().unwrap();
    let logger = logger(dir.path());
    logger.record(input("a", ErrorCode::Internal, "one"));
    logger.clear().unwrap();
    assert!(logger.read(None, None, 100).unwrap().is_empty());
    logger.record(input("b", ErrorCode::Internal, "two"));
    assert_eq!(logger.read(None, None, 100).unwrap().len(), 1);
}

// M10-7: a failing log write does not panic and writes nothing.
#[test]
fn log_write_failure_is_swallowed() {
    let dir = tempfile::tempdir().unwrap();
    // The parent "directory" is a regular file, so create_dir_all fails.
    let blocker = dir.path().join("blocker");
    std::fs::write(&blocker, b"x").unwrap();
    let logger = Logger::with_path(blocker.join("errors.log"));
    logger.record(input("a", ErrorCode::Internal, "ignored"));
    assert!(!blocker.join("errors.log").exists());
}

// M10-8: retention keeps the newest 5000 records.
#[test]
fn retention_keeps_newest_5000() {
    let dir = tempfile::tempdir().unwrap();
    let logger = logger(dir.path());
    let at = tsumugi::models::now_iso();
    let mut body = String::new();
    for i in 0..6000 {
        body.push_str(&format!(
            "{{\"at\":\"{at}\",\"actor\":\"t\",\"tool\":\"x\",\"code\":\"INTERNAL\",\"message\":\"m{i}\",\"task_id\":null,\"backtrace\":null,\"sigv\":1,\"schema_version\":7}}\n"
        ));
    }
    std::fs::write(logger.path(), body).unwrap();

    logger.retain().unwrap();
    let lines = raw_lines(&logger);
    assert_eq!(lines.len(), 5000, "keep the newest 5000");
    let first: errors::ErrorRecord = serde_json::from_str(&lines[0]).unwrap();
    assert_eq!(first.message, "m1000", "the oldest 1000 are dropped");
}

// M10-9: 8 threads × 100 records = 800 intact lines.
#[test]
fn concurrent_writes_do_not_interleave() {
    let dir = tempfile::tempdir().unwrap();
    let logger = logger(dir.path());
    std::thread::scope(|scope| {
        for t in 0..8 {
            let logger = logger.clone();
            scope.spawn(move || {
                for i in 0..100 {
                    logger.record(input("x", ErrorCode::Internal, &format!("t{t}-{i}")));
                }
            });
        }
    });
    let lines = raw_lines(&logger);
    assert_eq!(lines.len(), 800, "no lost or merged lines");
    let broken = lines
        .iter()
        .filter(|l| serde_json::from_str::<errors::ErrorRecord>(l).is_err())
        .count();
    assert_eq!(broken, 0, "every line must be valid JSON");
}

// M10-12: `read` filters by code and time, newest first.
#[test]
fn read_filters_code_and_since() {
    let dir = tempfile::tempdir().unwrap();
    let logger = logger(dir.path());
    let now = tsumugi::models::now_iso();
    let old = (tsumugi::models::utc_now() - chrono::Duration::hours(5))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let line = |at: &str, code: &str, msg: &str| {
        format!(
            "{{\"at\":\"{at}\",\"actor\":\"t\",\"tool\":\"x\",\"code\":\"{code}\",\"message\":\"{msg}\",\"task_id\":null,\"backtrace\":null,\"sigv\":1,\"schema_version\":7}}"
        )
    };
    let body = format!(
        "{}\n{}\n{}\n",
        line(&old, "BLOCKED", "old blocked"),
        line(&now, "BLOCKED", "new blocked"),
        line(&now, "VALIDATION", "validation"),
    );
    std::fs::write(logger.path(), body).unwrap();

    let records = logger.read(Some("1h"), Some("BLOCKED"), 50).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].message, "new blocked");

    let all = logger.read(Some("24h"), None, 50).unwrap();
    assert_eq!(all.len(), 3, "old record is within 24h");
    assert_eq!(all[0].message, "validation", "newest first");
}

// ---------------------------------------------------------------------- //
// dispatcher integration (spawns the MCP server)
// ---------------------------------------------------------------------- //

fn call_tool(project: &Path, db: &Path, log: &Path, tool: &str, args: serde_json::Value) -> String {
    let bin = env!("CARGO_BIN_EXE_tsumugi");
    let mut child = Command::new(bin)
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
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if value.get("id").and_then(|v| v.as_i64()) == Some(2) {
            return value["result"]["content"][0]["text"]
                .as_str()
                .unwrap_or_default()
                .to_string();
        }
    }
    String::new()
}

/// Full JSON-RPC response for a tools/call (including protocol errors).
fn call_tool_response(
    project: &Path,
    db: &Path,
    log: &Path,
    tool: &str,
    args: serde_json::Value,
) -> serde_json::Value {
    let bin = env!("CARGO_BIN_EXE_tsumugi");
    let mut child = Command::new(bin)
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
                return value;
            }
        }
    }
    serde_json::Value::Null
}

// 0.2.12 stage 2: a CodedError's explicit code is logged from
// structuredContent.error.code, not guessed by classifying the message.
// `update_task status=in_progress` on a blocked task is NOT_READY with a
// message containing "blocked by", which classify would call BLOCKED.
#[test]
fn coded_error_logs_its_structured_code() {
    let project = tempfile::tempdir().unwrap();
    let db = project.path().join("t.db");
    let log = project.path().join("errors.log");
    call_tool(
        project.path(),
        &db,
        &log,
        "add_task",
        serde_json::json!({"title": "blocker"}),
    );
    call_tool(
        project.path(),
        &db,
        &log,
        "add_task",
        serde_json::json!({"title": "blocked", "blocks": ["1"]}),
    );
    let err = call_tool(
        project.path(),
        &db,
        &log,
        "update_task",
        serde_json::json!({"task_id": "2", "status": "in_progress"}),
    );
    assert!(err.contains("NOT_READY"), "{err}");

    let records = Logger::with_path(&log).read(None, None, 10).unwrap();
    assert_eq!(records.len(), 1, "one failed call is logged once");
    assert_eq!(records[0].tool, "update_task");
    assert_eq!(records[0].code, "NOT_READY");
    assert!(
        records[0].message.contains("blocked by"),
        "message classification would have said BLOCKED: {}",
        records[0].message
    );
}

// 0.2.12 stage 2: protocol errors (McpError) keep the old message-classify
// path, since they have no structuredContent.error.code.
#[test]
fn mcp_protocol_error_still_classifies_the_message() {
    let project = tempfile::tempdir().unwrap();
    let db = project.path().join("t.db");
    let log = project.path().join("errors.log");
    let response = call_tool_response(
        project.path(),
        &db,
        &log,
        "list_tasks",
        serde_json::json!({"__unknown__": true}),
    );
    let message = response["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(message.starts_with("INVALID_PARAMS:"), "{response}");

    let records = Logger::with_path(&log).read(None, None, 10).unwrap();
    assert_eq!(records.len(), 1, "the protocol error is logged once");
    assert_eq!(records[0].tool, "list_tasks");
    assert_eq!(
        records[0].code,
        ErrorCode::classify(&message).as_str(),
        "McpError must keep message classification: {message}"
    );
}

// M10-10: a dry-run validation error is recorded.
#[test]
fn dry_run_validation_error_is_recorded() {
    let project = tempfile::tempdir().unwrap();
    let db = project.path().join("t.db");
    let log = project.path().join("errors.log");
    let created = call_tool(
        project.path(),
        &db,
        &log,
        "add_task",
        serde_json::json!({"title": "x"}),
    );
    assert!(created.contains("#1"), "{created}");

    let err = call_tool(
        project.path(),
        &db,
        &log,
        "update_task",
        serde_json::json!({"task_id": "1", "status": "nonsense", "dry_run": true}),
    );
    assert!(err.contains("unknown status"), "{err}");

    let records = Logger::with_path(&log).read(None, None, 10).unwrap();
    assert_eq!(records.len(), 1, "the dry-run error must be logged");
    assert_eq!(records[0].tool, "update_task");
    assert_eq!(records[0].code, "VALIDATION");
    assert_eq!(records[0].task_id.as_deref(), Some("1"));
}

// M10-11: a successful call writes nothing.
#[test]
fn success_writes_nothing() {
    let project = tempfile::tempdir().unwrap();
    let db = project.path().join("t.db");
    let log = project.path().join("errors.log");
    let out = call_tool(
        project.path(),
        &db,
        &log,
        "add_task",
        serde_json::json!({"title": "fine"}),
    );
    assert!(out.contains("#1"), "{out}");
    assert!(!log.exists(), "no log file on success");
}

// M10-13: the MCP `errors` tool works (without --clear).
#[test]
fn mcp_errors_tool_reads() {
    let project = tempfile::tempdir().unwrap();
    let db = project.path().join("t.db");
    let log = project.path().join("errors.log");
    call_tool(
        project.path(),
        &db,
        &log,
        "add_task",
        serde_json::json!({"title": "x"}),
    );
    call_tool(
        project.path(),
        &db,
        &log,
        "update_task",
        serde_json::json!({"task_id": "1", "status": "bogus", "dry_run": true}),
    );
    let out = call_tool(
        project.path(),
        &db,
        &log,
        "errors",
        serde_json::json!({"code": "VALIDATION"}),
    );
    assert!(out.contains("VALIDATION"), "{out}");
    assert!(out.contains("update_task"), "{out}");
}

// The `errors` view carries the project root (the human line includes it).
#[test]
fn errors_reports_the_project() {
    let dir = tempfile::tempdir().unwrap();
    let logger = logger(dir.path());
    let mut record = input("start_task", ErrorCode::NotFound, "task \"9\" not found");
    record.project_root = Some("/proj/x");
    logger.record(record);
    let records = logger.read(None, None, 10).unwrap();
    let human = errors::render_human(&records);
    assert!(human.contains("/proj/x"), "{human}");
}
