//! B8: the critical path.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use tsumugi::db;
use tsumugi::invariants;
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

/// `t[i]` depends on `t[i+1]`, so `t[n-1] -> ... -> t[0]` is the chain.
fn chain(store: &Store, pid: i64, n: usize) -> Vec<String> {
    let ids: Vec<String> = (0..n).map(|i| add(store, pid, &format!("t{i}"))).collect();
    for i in 0..n - 1 {
        store
            .add_blockers(pid, &ids[i], std::slice::from_ref(&ids[i + 1]))
            .unwrap();
    }
    ids
}

// B8-5-1: a 10-chain has length 10.
#[test]
fn straight_chain() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    chain(&store, pid, 10);
    let cp = store.critical_path(pid).unwrap();
    assert_eq!(
        cp.length,
        10,
        "{:?}",
        cp.path.iter().map(|t| &t.id).collect::<Vec<_>>()
    );
    assert!(!cp.truncated);
    assert!(cp.reason.is_none());
}

// B8-5-2: equal-length paths are broken by the lexicographically smallest
// id_sort sequence.
#[test]
fn diamond_tie_break() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = add(&store, pid, "a"); // 1
    let b = add(&store, pid, "b"); // 2
    let c = add(&store, pid, "c"); // 3
    let d = add(&store, pid, "d"); // 4
    store
        .add_blockers(pid, &b, std::slice::from_ref(&a))
        .unwrap();
    store
        .add_blockers(pid, &c, std::slice::from_ref(&a))
        .unwrap();
    store
        .add_blockers(pid, &d, std::slice::from_ref(&b))
        .unwrap();
    store
        .add_blockers(pid, &d, std::slice::from_ref(&c))
        .unwrap();

    let cp = store.critical_path(pid).unwrap();
    let ids: Vec<String> = cp.path.iter().map(|t| t.id.clone()).collect();
    // a -> b -> d wins over a -> c -> d.
    assert_eq!(ids, vec![a, b, d], "{ids:?}");
    assert_eq!(cp.length, 3);
}

// B8-5-3: a done task is excluded but the edge passes through it.
#[test]
fn terminal_is_passed_through() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = add(&store, pid, "a");
    let b = add(&store, pid, "b");
    let c = add(&store, pid, "c");
    // c depends on b depends on a.
    store
        .add_blockers(pid, &b, std::slice::from_ref(&a))
        .unwrap();
    store
        .add_blockers(pid, &c, std::slice::from_ref(&b))
        .unwrap();
    store.complete_task(pid, &b, false, None).unwrap();

    let cp = store.critical_path(pid).unwrap();
    let ids: Vec<String> = cp.path.iter().map(|t| t.id.clone()).collect();
    assert_eq!(ids, vec![a, c], "b is excluded, a -> c remains");
    assert_eq!(cp.length, 2);
}

// B8-5-4: a 20-chain truncates.
#[test]
fn deep_chain_truncates() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    chain(&store, pid, 20);
    let cp = store.critical_path(pid).unwrap();
    assert!(cp.truncated, "a 20-chain must truncate");
}

// B8-5-5: an empty project is EMPTY; a single task is SINGLE.
#[test]
fn empty_and_single() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let cp = store.critical_path(pid).unwrap();
    assert_eq!(cp.length, 0);
    assert_eq!(cp.reason, Some("EMPTY"));

    add(&store, pid, "only");
    let cp = store.critical_path(pid).unwrap();
    assert_eq!(cp.length, 0);
    assert_eq!(cp.reason, Some("SINGLE"));
}

// B8-3 / B8-4: the JSON output, structuredContent, and invariants.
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
fn mcp_json_matches_structured_and_invariants_hold() {
    let (store, db_path, dir) = setup();
    let root = dir.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    let pid = store.ensure_project(root.to_str().unwrap(), None).unwrap();
    let log = dir.path().join("errors.log");
    chain(&store, pid, 5);
    drop(store);

    let response = call_tool_raw(
        &root,
        &db_path,
        &log,
        "critical_path",
        serde_json::json!({"json": true}),
    );
    let result = &response["result"];
    let text = result["content"][0]["text"].as_str().unwrap();
    let from_text: serde_json::Value = serde_json::from_str(text).unwrap();
    let structured = result["structuredContent"].clone();
    assert_eq!(
        from_text, structured,
        "json and structuredContent must match"
    );
    assert_eq!(from_text["length"], 5, "{from_text}");
    assert_eq!(from_text["truncated"], false);
    assert_eq!(from_text["path"].as_array().unwrap().len(), 5);

    // Non-JSON always prints `truncated:`.
    let response = call_tool_raw(
        &root,
        &db_path,
        &log,
        "critical_path",
        serde_json::json!({}),
    );
    let text = response["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("truncated: false"), "{text}");
    assert!(text.contains("length: 5"), "{text}");

    let violations = invariants::run_all(&rusqlite::Connection::open(&db_path).unwrap()).unwrap();
    assert!(
        !violations
            .iter()
            .any(|v| v.check == "CRITICAL_PATH_DANGLING"
                || v.check == "CRITICAL_PATH_DISCONNECTED"),
        "{violations:?}"
    );
}
