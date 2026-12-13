// SPDX-License-Identifier: MIT OR Apache-2.0
//! B5: `defer_until`, effective manual blocking in `ready`, `include_deferred`
//! and `include_parents`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use chrono::{Duration, SecondsFormat, Utc};
use rusqlite::Connection;
use tsumugi::db;
use tsumugi::invariants;
use tsumugi::plan::{self, UpdateRequest};
use tsumugi::store::Store;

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

fn add_child(store: &Store, pid: i64, title: &str, parent: &str) -> String {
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
            Some(parent),
            None,
            None,
        )
        .unwrap()
        .id
}

fn now_plus(secs: i64) -> String {
    (Utc::now() + Duration::seconds(secs)).to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn set_defer(store: &Store, pid: i64, id: &str, value: Option<&str>) {
    let req = UpdateRequest {
        defer_until: Some(value.map(str::to_string)),
        ..Default::default()
    };
    let plan = plan::update(store, pid, id, req, None, false).unwrap();
    plan::commit(store, &plan).unwrap();
}

fn defer_of(store: &Store, pid: i64, id: &str) -> Option<String> {
    store.get_task(pid, id).unwrap().unwrap().defer_until
}

fn ready_ids(store: &Store, pid: i64) -> Vec<String> {
    store
        .ready_tasks(pid, 1000)
        .unwrap()
        .into_iter()
        .map(|t| t.id)
        .collect()
}

// B5-1-1: a future defer hides the task; the boundary is `<= now`.
// Fixed timestamps + an explicit `now` keep this deterministic (no wall clock,
// so it cannot flake when a second ticks over mid-test).
#[test]
fn defer_boundary() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let past = add(&store, pid, "past");
    let future = add(&store, pid, "future");

    let now = "2026-01-01T00:00:00Z";
    set_defer(&store, pid, &past, Some("2025-12-31T23:59:59Z")); // now - 1s
    set_defer(&store, pid, &future, Some("2026-01-01T00:00:01Z")); // now + 1s

    let ready: Vec<String> = store
        .ready_rows_at(pid, 1000, false, false, now)
        .unwrap()
        .into_iter()
        .map(|row| row.task.id)
        .collect();
    assert!(ready.contains(&past), "now-1s is ready");
    assert!(!ready.contains(&future), "now+1s is not ready");
}

// B5-1-1 (exact): defer_until == now is ready (`<=`, not `<`). Deterministic
// because `ready_rows_at` takes `now` explicitly.
#[test]
fn defer_at_exact_now_is_ready() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = add(&store, pid, "a");
    let ts = "2030-01-01T00:00:00Z";
    set_defer(&store, pid, &a, Some(ts));

    let at = |now: &str| {
        store
            .ready_rows_at(pid, 100, false, false, now)
            .unwrap()
            .into_iter()
            .any(|r| r.task.id == a)
    };
    assert!(at(ts), "defer == now is ready (boundary is <=)");
    assert!(at("2030-01-01T00:00:01Z"), "now just after defer is ready");
    assert!(!at("2029-12-31T23:59:59Z"), "now before defer is not ready");
}

// B5-1-2: the defer branch of `ready` uses the partial index.
#[test]
fn ready_uses_defer_index() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = add(&store, pid, "a");
    set_defer(&store, pid, &a, Some(&now_plus(60)));

    let plan_text = store.ready_query_plan(pid).unwrap().join("\n");
    assert!(
        plan_text.contains("idx_tasks_defer"),
        "ready must use idx_tasks_defer:\n{plan_text}"
    );
}

// B5-1-3/4: only strict UTC `YYYY-MM-DDTHH:MM:SSZ` with year <= 9999 is accepted.
#[test]
fn defer_timestamp_validation() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = add(&store, pid, "a");

    let err = |value: &str| {
        plan::update(
            &store,
            pid,
            &a,
            UpdateRequest {
                defer_until: Some(Some(value.to_string())),
                ..Default::default()
            },
            None,
            true,
        )
        .unwrap_err()
        .to_string()
    };
    assert!(err("2026-01-01 00:00:00").contains("invalid timestamp"));
    assert!(err("2026-01-01T00:00:00+09:00").contains("invalid timestamp"));
    assert!(err("2026-01-01T00:00:00").contains("invalid timestamp"));
    assert!(err("10000-01-01T00:00:00Z").contains("invalid timestamp"));
    assert!(err("2026-02-30T00:00:00Z").contains("invalid timestamp"));

    set_defer(&store, pid, &a, Some("9999-12-31T23:59:59Z"));
    assert_eq!(
        defer_of(&store, pid, &a).as_deref(),
        Some("9999-12-31T23:59:59Z")
    );
}

// B5-2: the three states are distinct. Omitted leaves the value alone (checked
// by updating another field at the same time).
#[test]
fn defer_three_states() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = add(&store, pid, "a");
    let ts = now_plus(3600);

    set_defer(&store, pid, &a, Some(&ts));
    assert_eq!(defer_of(&store, pid, &a).as_deref(), Some(ts.as_str()));

    // omitted: change the title, leave defer alone
    let plan = plan::update(
        &store,
        pid,
        &a,
        UpdateRequest {
            title: Some("renamed".into()),
            defer_until: None,
            ..Default::default()
        },
        None,
        false,
    )
    .unwrap();
    plan::commit(&store, &plan).unwrap();
    let task = store.get_task(pid, &a).unwrap().unwrap();
    assert_eq!(task.title, "renamed");
    assert_eq!(
        task.defer_until.as_deref(),
        Some(ts.as_str()),
        "omitted = no change"
    );

    set_defer(&store, pid, &a, None);
    assert_eq!(defer_of(&store, pid, &a), None);
}

// B5-2: setting defer on a done task is allowed (inert); clearing always works.
#[test]
fn defer_on_done_is_allowed() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = add(&store, pid, "a");
    store.complete_task(pid, &a, false, None).unwrap();
    let ts = now_plus(60);
    set_defer(&store, pid, &a, Some(&ts));
    assert_eq!(defer_of(&store, pid, &a).as_deref(), Some(ts.as_str()));
    set_defer(&store, pid, &a, None);
    assert_eq!(defer_of(&store, pid, &a), None);
}

// B5-3: an effective manual block (own or inherited) keeps a `todo` task out
// of `ready`, even without a blocker edge (drift).
#[test]
fn effective_manual_block_excludes_ready() {
    let (store, db_path, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let p = add(&store, pid, "p");
    let c = add_child(&store, pid, "c", &p);
    let other = add(&store, pid, "other");

    // Force drift: the parent is manually blocked but the child is still todo.
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "UPDATE tasks SET blocked_manual = 1 WHERE project_id = ?1 AND id = ?2",
            rusqlite::params![pid, p],
        )
        .unwrap();
    }

    let ready = ready_ids(&store, pid);
    assert!(ready.contains(&other));
    assert!(!ready.contains(&p), "manual-blocked parent is not ready");
    assert!(!ready.contains(&c), "child inherits the manual block");
}

// B5-4: `include_deferred` returns deferred tasks and flags them.
#[test]
fn include_deferred() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = add(&store, pid, "a");
    let b = add(&store, pid, "b");
    set_defer(&store, pid, &a, Some(&now_plus(3600)));

    let default = store.ready_rows(pid, 100, false).unwrap();
    assert_eq!(
        default
            .iter()
            .map(|r| r.task.id.clone())
            .collect::<Vec<_>>(),
        vec![b.clone()]
    );

    let all = store.ready_rows(pid, 100, true).unwrap();
    assert_eq!(all.len(), 2);
    assert!(all.iter().find(|r| r.task.id == a).unwrap().deferred);
    assert!(!all.iter().find(|r| r.task.id == b).unwrap().deferred);
}

// B5-6: DEFER_FORMAT (error) and DEFER_ON_DELETED (warn).
#[test]
fn defer_invariants() {
    let (store, db_path, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = add(&store, pid, "a");
    let d = add(&store, pid, "d");
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "UPDATE tasks SET defer_until = 'tomorrow' WHERE project_id = ?1 AND id = ?2",
            rusqlite::params![pid, a],
        )
        .unwrap();
        conn.execute(
            "UPDATE tasks SET deleted_at = '2026-01-01T00:00:00Z',
                              defer_until = '2026-01-01T00:00:00Z'
              WHERE project_id = ?1 AND id = ?2",
            rusqlite::params![pid, d],
        )
        .unwrap();
    }
    let violations = invariants::run_all(&Connection::open(&db_path).unwrap()).unwrap();
    let find = |code: &str| violations.iter().find(|v| v.check == code);
    assert_eq!(
        find("DEFER_FORMAT").map(|v| v.severity),
        Some(invariants::Severity::Error)
    );
    assert_eq!(
        find("DEFER_ON_DELETED").map(|v| v.severity),
        Some(invariants::Severity::Warn),
        "DEFER_ON_DELETED is a warning"
    );
    assert!(!violations
        .iter()
        .any(|v| v.severity == invariants::Severity::Error && v.check == "DEFER_ON_DELETED"));
}

// B6-3 (was B5-7): the effective defer is inherited from ancestors, so a
// deferred parent also defers its child.
#[test]
fn defer_is_inherited() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let p = add(&store, pid, "p");
    let c = add_child(&store, pid, "c", &p);
    set_defer(&store, pid, &p, Some(&now_plus(3600)));

    let ready = ready_ids(&store, pid);
    assert!(!ready.contains(&p), "parent is deferred");
    assert!(!ready.contains(&c), "child inherits the ancestor defer");
}

// B5-6: soft delete clears `defer_until`, so DEFER_ON_DELETED stays quiet.
#[test]
fn soft_delete_clears_defer() {
    let (store, db_path, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = add(&store, pid, "a");
    set_defer(&store, pid, &a, Some(&now_plus(3600)));
    store.soft_delete_task(pid, &a, false).unwrap();
    assert_eq!(defer_of(&store, pid, &a), None, "delete clears defer");
    let violations = invariants::run_all(&Connection::open(&db_path).unwrap()).unwrap();
    assert!(
        !violations.iter().any(|v| v.check == "DEFER_ON_DELETED"),
        "no DEFER_ON_DELETED after a clean delete: {violations:?}"
    );
}

// B5-5: `include_parents` context and separate counts, via the MCP tool.
fn call_tool(project: &Path, db: &Path, log: &Path, tool: &str, args: serde_json::Value) -> String {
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
                return value["result"]["content"][0]["text"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
            }
        }
    }
    String::new()
}

/// A fixture where `g -> c -> leaf`, `g` and `c` are `in_progress` (so they
/// are not ready but do not block the leaf), and an extra `x` is ready.
/// `leaf` is the first ready task by `id_sort`, so with `limit: 1` its
/// ancestors become context. Returns (dir, db, log).
fn parent_context_fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let (store, db_path, dir) = setup();
    let root = dir.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    let pid = store.ensure_project(root.to_str().unwrap(), None).unwrap();
    let g = add(&store, pid, "g");
    let c = add_child(&store, pid, "c", &g);
    add_child(&store, pid, "leaf", &c);
    let x = add(&store, pid, "x");
    store.start_task(pid, &g, false, None).unwrap();
    store.start_task(pid, &c, false, None).unwrap();
    store.start_task(pid, &x, false, None).unwrap();
    let log = dir.path().join("errors.log");
    drop(store);
    (dir, db_path, log)
}

#[test]
fn include_parents_counts_and_order() {
    let (dir, db_path, log) = parent_context_fixture();
    let root = dir.path().join("proj");

    let json = call_tool(
        &root,
        &db_path,
        &log,
        "ready",
        serde_json::json!({"json": true, "include_parents": true, "limit": 1}),
    );
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    // Body: leaf only. Context: g and c (2), not limited.
    assert_eq!(value["total"], 1, "{json}");
    assert_eq!(value["truncated"], false);
    assert_eq!(value["context_count"], 2, "{json}");

    let records = value["records"].as_array().unwrap();
    assert_eq!(records.len(), 3);
    assert_eq!(records[0]["context_only"], true);
    assert_eq!(records[1]["context_only"], true);
    assert_eq!(records[2]["id"], "1.1.1");
    assert!(records[2].get("context_only").is_none(), "body has no flag");
}

// B5-5-6: `--limit` applies to the body only; context is never cut.
#[test]
fn include_parents_limit_only_trims_body() {
    let (dir, db_path, log) = parent_context_fixture();
    let root = dir.path().join("proj");
    let json = call_tool(
        &root,
        &db_path,
        &log,
        "ready",
        serde_json::json!({"json": true, "include_parents": true, "limit": 1}),
    );
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value["total"], 1);
    assert_eq!(value["context_count"], 2, "context is not limited: {json}");
}

// B5-4 (MCP): `include_deferred` marks deferred rows in the JSON envelope.
#[test]
fn include_deferred_over_mcp() {
    let (dir, db_path, log) = parent_context_fixture();
    let root = dir.path().join("proj");
    // Defer the leaf (id 1.1.1) into the future; make x ready again so there
    // is a non-deferred row to compare against.
    call_tool(
        &root,
        &db_path,
        &log,
        "update_task",
        serde_json::json!({"task_id":"2","status":"todo"}),
    );
    call_tool(
        &root,
        &db_path,
        &log,
        "update_task",
        serde_json::json!({"task_id":"1.1.1","defer_until": now_plus(3600)}),
    );
    let json = call_tool(
        &root,
        &db_path,
        &log,
        "ready",
        serde_json::json!({"json": true, "include_deferred": true}),
    );
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    let records = value["records"].as_array().unwrap();
    let leaf = records.iter().find(|r| r["id"] == "1.1.1").unwrap();
    assert_eq!(leaf["deferred"], true, "{json}");
    let x = records.iter().find(|r| r["id"] == "2").unwrap();
    assert_eq!(x["deferred"], false, "{json}");
}
