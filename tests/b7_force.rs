// SPDX-License-Identifier: MIT OR Apache-2.0
//! B7: force points and their error codes.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use tsumugi::db;
use tsumugi::invariants;
use tsumugi::plan::{self, UpdateRequest};
use tsumugi::store::{StartOutcome, Store};

fn setup() -> (Store, PathBuf, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("t.db");
    let store = Store::new(db::connect(&db_path).unwrap());
    (store, db_path, dir)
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

fn set_defer(store: &Store, pid: i64, id: &str, value: Option<&str>) {
    let plan = plan::update(
        store,
        pid,
        id,
        UpdateRequest {
            defer_until: Some(value.map(str::to_string)),
            ..Default::default()
        },
        None,
        false,
    )
    .unwrap();
    plan::commit(store, &plan).unwrap();
}

const NOW: &str = "2032-01-01T00:00:00Z";

// B7-1-1: a not-ready start returns the reasons structurally.
#[test]
fn not_ready_reports_why() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let blocker = add(&store, pid, "blocker");
    let blocked = add(&store, pid, "blocked");
    store
        .add_blockers(pid, &blocked, std::slice::from_ref(&blocker))
        .unwrap();

    match store.start_task(pid, &blocked, false, None).unwrap() {
        StartOutcome::NotReady { why } => {
            assert_eq!(why.len(), 1);
            assert_eq!(why[0].code, "BLOCKED_BY");
            assert_eq!(why[0].task_id.as_deref(), Some(blocker.as_str()));
        }
        other => panic!("expected NotReady, got {other:?}"),
    }
}

// B7-1-3 / 3-2-6: the error codes for force.
#[test]
fn force_error_codes() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let blocker = add(&store, pid, "blocker");
    let blocked = add(&store, pid, "blocked");
    store
        .add_blockers(pid, &blocked, std::slice::from_ref(&blocker))
        .unwrap();

    // No reason.
    assert!(matches!(
        store.start_task(pid, &blocked, true, None).unwrap(),
        StartOutcome::ForceReasonRequired
    ));
    assert!(matches!(
        store.start_task(pid, &blocked, true, Some("   ")).unwrap(),
        StartOutcome::ForceReasonRequired
    ));

    // Force a done task.
    store.complete_task(pid, &blocker, false, None).unwrap();
    assert!(matches!(
        store.start_task(pid, &blocker, true, Some("nope")).unwrap(),
        StartOutcome::ForceOnTerminal { status } if status == "done"
    ));

    // Already in progress.
    store.start_task(pid, &blocked, false, None).unwrap();
    assert!(matches!(
        store.start_task(pid, &blocked, false, None).unwrap(),
        StartOutcome::AlreadyInProgress
    ));
}

// B7-2: force ignores blockers / manual / defer and records the reasons.
#[test]
fn force_starts_and_records() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let blocker = add(&store, pid, "blocker");
    let target = add(&store, pid, "target");
    store
        .add_blockers(pid, &target, std::slice::from_ref(&blocker))
        .unwrap();
    set_defer(&store, pid, &target, Some("2033-01-01T00:00:00Z"));

    assert!(matches!(
        store
            .start_task(pid, &target, true, Some("deadline"))
            .unwrap(),
        StartOutcome::Started(_)
    ));
    let info = store.forced_info(pid, &target).unwrap().unwrap();
    assert_eq!(info.reason, "deadline");
    assert!(!info.at.is_empty());
    let codes: Vec<&str> = info.why.iter().map(|(c, _)| c.as_str()).collect();
    assert!(codes.contains(&"BLOCKED_BY"), "{codes:?}");
    assert!(codes.contains(&"DEFERRED"), "{codes:?}");

    // Point 1: `why` is non-empty for a blocked in_progress task, so the
    // derived `forced_active` is meaningful.
    let why_in_progress = store.why_for(pid, &target, NOW).unwrap();
    assert!(
        !why_in_progress.is_empty(),
        "why must be non-empty for a blocked in_progress task"
    );
    // The force is active while a recorded reason is still unresolved.
    assert!(store.forced_active(pid, &target, NOW).unwrap());
    let why = store.why_for(pid, &target, NOW).unwrap();
    assert_eq!(why[0].code, "FORCED");
    assert_eq!(why[0].reason.as_deref(), Some("deadline"));

    // Resolve both reasons: the force is no longer active and FORCED is gone.
    set_defer(&store, pid, &target, None);
    store.complete_task(pid, &blocker, false, None).unwrap();
    assert!(!store.forced_active(pid, &target, NOW).unwrap());
    let why = store.why_for(pid, &target, NOW).unwrap();
    assert!(!why.iter().any(|r| r.code == "FORCED"), "{why:?}");
    // History is retained.
    assert_eq!(
        store.forced_info(pid, &target).unwrap().unwrap().reason,
        "deadline"
    );
}

// B7-2-5: a second force overwrites the reason and re-snapshots the why.
#[test]
fn force_twice_overwrites() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let blocker = add(&store, pid, "blocker");
    let target = add(&store, pid, "target");
    store
        .add_blockers(pid, &target, std::slice::from_ref(&blocker))
        .unwrap();
    store.start_task(pid, &target, true, Some("first")).unwrap();
    store
        .start_task(pid, &target, true, Some("second"))
        .unwrap();
    assert_eq!(
        store.forced_info(pid, &target).unwrap().unwrap().reason,
        "second"
    );
}

// B7-4: the forced invariants.
#[test]
fn forced_invariants() {
    let (store, db_path, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let blocker = add(&store, pid, "blocker");
    let target = add(&store, pid, "target");
    store
        .add_blockers(pid, &target, std::slice::from_ref(&blocker))
        .unwrap();
    store.start_task(pid, &target, true, Some("go")).unwrap();
    // Resolve the blocker so the force goes stale (warn).
    store.complete_task(pid, &blocker, false, None).unwrap();

    let violations = invariants::run_all(&rusqlite::Connection::open(&db_path).unwrap()).unwrap();
    let stale = violations.iter().find(|v| v.check == "FORCED_STALE");
    assert_eq!(
        stale.map(|v| v.severity),
        Some(invariants::Severity::Warn),
        "{violations:?}"
    );
    assert!(
        !violations
            .iter()
            .any(|v| v.check == "FORCED_WITHOUT_REASON" || v.check == "FORCED_ON_TERMINAL"),
        "{violations:?}"
    );

    // A terminal forced task is caught if forced_at is not cleared.
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute(
            "UPDATE tasks SET status = 'done', forced_at = '2026-01-01T00:00:00Z'
              WHERE project_id = ?1 AND id = ?2",
            rusqlite::params![pid, target],
        )
        .unwrap();
    }
    let violations = invariants::run_all(&rusqlite::Connection::open(&db_path).unwrap()).unwrap();
    assert!(
        violations.iter().any(|v| v.check == "FORCED_ON_TERMINAL"),
        "{violations:?}"
    );
}

// B7-3-3 / 3-1-2: over MCP, NOT_READY carries details.why and `ready
// --include-forced` shows the forced task.
fn call_tool_raw(
    project: &Path,
    db: &Path,
    log: &Path,
    tool: &str,
    args: serde_json::Value,
) -> serde_json::Value {
    let mut child = Command::new(env!("CARGO_BIN_EXE_tsumugi"))
        .env("TSUMUGI_DB", db)
        .env("TSUMUGI_ERROR_LOG", log)
        .current_dir(project)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    writeln!(
        stdin,
        "{}",
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize",
            "params":{"protocolVersion":"2025-11-25","capabilities":{},
                      "clientInfo":{"name":"t","version":"1"}}})
    )
    .unwrap();
    writeln!(
        stdin,
        "{}",
        serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"})
    )
    .unwrap();
    writeln!(
        stdin,
        "{}",
        serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call",
            "params":{"name":tool,"arguments":args}})
    )
    .unwrap();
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

#[test]
fn mcp_not_ready_details_and_include_forced() {
    let (store, db_path, dir) = setup();
    let root = dir.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    let pid = store.ensure_project(root.to_str().unwrap(), None).unwrap();
    let log = dir.path().join("errors.log");
    let blocker = add(&store, pid, "blocker");
    let blocked = add(&store, pid, "blocked");
    store
        .add_blockers(pid, &blocked, std::slice::from_ref(&blocker))
        .unwrap();
    drop(store);

    // NOT_READY: the structured envelope carries details.why.
    let response = call_tool_raw(
        &root,
        &db_path,
        &log,
        "start_task",
        serde_json::json!({"task_id": "2"}),
    );
    let result = &response["result"];
    assert_eq!(result["isError"], true, "{response}");
    let structured = &result["structuredContent"]["error"];
    assert_eq!(structured["code"], "NOT_READY", "{response}");
    assert_eq!(structured["details"]["why"][0]["code"], "BLOCKED_BY");
    assert_eq!(structured["details"]["why"][0]["task_id"], "1");

    // Force it, then `ready --include-forced` shows it with forced: true.
    let response = call_tool_raw(
        &root,
        &db_path,
        &log,
        "start_task",
        serde_json::json!({"task_id": "2", "force": true, "reason": "ship it"}),
    );
    assert_ne!(response["result"]["isError"], true, "{response}");

    let response = call_tool_raw(
        &root,
        &db_path,
        &log,
        "ready",
        serde_json::json!({"json": true, "include_forced": true}),
    );
    let text = response["result"]["content"][0]["text"].as_str().unwrap();
    let value: serde_json::Value = serde_json::from_str(text).unwrap();
    assert_eq!(value["forced_count"], 1, "{value}");
    assert_eq!(value["records"][0]["id"], "2");
    assert_eq!(value["records"][0]["forced"], true, "{value}");

    // Default ready does not include it.
    let response = call_tool_raw(
        &root,
        &db_path,
        &log,
        "ready",
        serde_json::json!({"json": true}),
    );
    let text = response["result"]["content"][0]["text"].as_str().unwrap();
    let value: serde_json::Value = serde_json::from_str(text).unwrap();
    // Only the blocker is ready; the forced task is not in the default set.
    assert_eq!(value["total"], 1, "{value}");
    assert_eq!(value["records"][0]["id"], "1", "{value}");
}

// Point 3: the `why` element schema {code, task_id?, reason?} is identical in
// the NOT_READY structuredContent and in `list_tasks --why --json`.
#[test]
fn why_schema_shared_between_json_and_structured() {
    let (store, db_path, dir) = setup();
    let root = dir.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    let pid = store.ensure_project(root.to_str().unwrap(), None).unwrap();
    let log = dir.path().join("errors.log");
    let blocker = add(&store, pid, "blocker");
    let blocked = add(&store, pid, "blocked");
    store
        .add_blockers(pid, &blocked, std::slice::from_ref(&blocker))
        .unwrap();
    drop(store);

    let response = call_tool_raw(
        &root,
        &db_path,
        &log,
        "start_task",
        serde_json::json!({"task_id": "2"}),
    );
    let structured_why = response["result"]["structuredContent"]["error"]["details"]["why"].clone();

    let response = call_tool_raw(
        &root,
        &db_path,
        &log,
        "list_tasks",
        serde_json::json!({"json": true, "why": true}),
    );
    let text = response["result"]["content"][0]["text"].as_str().unwrap();
    let value: serde_json::Value = serde_json::from_str(text).unwrap();
    let json_why = value["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "2")
        .unwrap()["why"]
        .clone();

    assert_eq!(structured_why, json_why, "why must have the same shape");
    assert_eq!(structured_why[0]["code"], "BLOCKED_BY");
    assert_eq!(structured_why[0]["task_id"], "1");
    // The only permitted keys are code / task_id / reason.
    for entry in structured_why.as_array().unwrap() {
        for key in entry.as_object().unwrap().keys() {
            assert!(
                matches!(key.as_str(), "code" | "task_id" | "reason"),
                "unexpected why key: {key}"
            );
        }
    }
}

// Point 3: the FORCED entry carries `reason` in both surfaces.
#[test]
fn forced_why_has_reason_field() {
    let (store, db_path, dir) = setup();
    let root = dir.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    let pid = store.ensure_project(root.to_str().unwrap(), None).unwrap();
    let log = dir.path().join("errors.log");
    let blocker = add(&store, pid, "blocker");
    let target = add(&store, pid, "target");
    store
        .add_blockers(pid, &target, std::slice::from_ref(&blocker))
        .unwrap();
    drop(store);

    call_tool_raw(
        &root,
        &db_path,
        &log,
        "start_task",
        serde_json::json!({"task_id": "2", "force": true, "reason": "deadline"}),
    );
    let response = call_tool_raw(
        &root,
        &db_path,
        &log,
        "list_tasks",
        serde_json::json!({"json": true, "why": true, "include_done": true}),
    );
    let text = response["result"]["content"][0]["text"].as_str().unwrap();
    let value: serde_json::Value = serde_json::from_str(text).unwrap();
    let target = value["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "2")
        .unwrap();
    assert_eq!(target["why"][0]["code"], "FORCED", "{target}");
    assert_eq!(target["why"][0]["reason"], "deadline", "{target}");
}
