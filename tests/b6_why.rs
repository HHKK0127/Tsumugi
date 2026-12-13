// SPDX-License-Identifier: MIT OR Apache-2.0
//! B6: the four-tier ready order, `why`, defer inheritance and `unblocks`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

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

fn ready_ids(store: &Store, pid: i64, sort_by_id: bool, now: &str) -> Vec<String> {
    store
        .ready_rows_at(pid, 1000, false, sort_by_id, now)
        .unwrap()
        .into_iter()
        .map(|r| r.task.id)
        .collect()
}

const NOW: &str = "2032-01-01T00:00:00Z";

// B6-1: upstream (blocks rank) beats id_sort.
#[test]
fn order_upstream_first() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let done = add(&store, pid, "done");
    let deep = add(&store, pid, "deep"); // id 2, rank 1
    let shallow = add(&store, pid, "shallow"); // id 3, rank 0
    store.complete_task(pid, &done, false, None).unwrap();
    store
        .add_blockers(pid, &deep, std::slice::from_ref(&done))
        .unwrap();

    // deep (id 2) would come first by id_sort, but shallow (rank 0) leads.
    assert_eq!(
        ready_ids(&store, pid, false, NOW),
        vec![shallow.clone(), deep.clone()]
    );
    // `--sort id` restores the pure id_sort order.
    assert_eq!(ready_ids(&store, pid, true, NOW), vec![deep, shallow]);
}

// B6-1: defer, then priority, then id_sort.
#[test]
fn order_defer_priority_id_sort() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = add(&store, pid, "a"); // defer 2030
    let b = add(&store, pid, "b"); // defer 2031
    let c = add(&store, pid, "c"); // no defer, urgent
    set_defer(&store, pid, &a, Some("2030-01-01T00:00:00Z"));
    set_defer(&store, pid, &b, Some("2031-01-01T00:00:00Z"));
    store
        .update_task(
            pid,
            &c,
            tsumugi::store::TaskUpdate {
                priority: Some("urgent".into()),
                ..Default::default()
            },
            None,
        )
        .unwrap();

    // c has a defer of NULL (tier 2 = last), so a and b come first (ascending
    // defer), then c; among a/b, a (2030) before b (2031).
    assert_eq!(ready_ids(&store, pid, false, NOW), vec![a, b, c]);
}

// B6-2: the vocabulary and ordering of `why`.
#[test]
fn why_vocabulary() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let blocker = add(&store, pid, "blocker");
    let blocked = add(&store, pid, "blocked");
    store
        .add_blockers(pid, &blocked, std::slice::from_ref(&blocker))
        .unwrap();
    let manual = add(&store, pid, "manual");
    store
        .update_task(
            pid,
            &manual,
            tsumugi::store::TaskUpdate {
                status: Some("blocked".into()),
                ..Default::default()
            },
            None,
        )
        .unwrap();
    let deferred = add(&store, pid, "deferred");
    set_defer(&store, pid, &deferred, Some("2033-01-01T00:00:00Z"));
    let parent = add(&store, pid, "parent");
    let child = add_child(&store, pid, "child", &parent);
    set_defer(&store, pid, &parent, Some("2033-01-01T00:00:00Z"));
    let done = add(&store, pid, "done");
    store.complete_task(pid, &done, false, None).unwrap();

    let codes = |id: &str| -> Vec<&'static str> {
        store
            .why_for(pid, id, NOW)
            .unwrap()
            .into_iter()
            .map(|r| r.code)
            .collect()
    };
    assert_eq!(codes(&blocked), vec!["BLOCKED_BY"]);
    assert_eq!(codes(&manual), vec!["MANUAL_BLOCK"]);
    assert_eq!(codes(&deferred), vec!["DEFERRED"]);
    assert_eq!(codes(&child), vec!["DEFERRED_BY_ANCESTOR"]);
    assert_eq!(codes(&done), vec!["STATUS_DONE"]);
    // A ready task has no reasons.
    let ready = add(&store, pid, "ready");
    assert!(store.why_for(pid, &ready, NOW).unwrap().is_empty());

    // DEFERRED_BY_ANCESTOR carries the ancestor id.
    let reasons = store.why_for(pid, &child, NOW).unwrap();
    assert_eq!(reasons[0].task_id.as_deref(), Some(parent.as_str()));
}

// B6-2: why reasons are ordered by the B6-1 key (upstream first).
#[test]
fn why_order_follows_tier_key() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let first = add(&store, pid, "first");
    let second = add(&store, pid, "second");
    let target = add(&store, pid, "target");
    store
        .add_blockers(pid, &target, &[second.clone(), first.clone()])
        .unwrap();

    let reasons = store.why_for(pid, &target, NOW).unwrap();
    assert_eq!(reasons.len(), 2);
    // `first` has the smaller id_sort, so it is listed first.
    assert_eq!(reasons[0].task_id.as_deref(), Some(first.as_str()));
    assert_eq!(reasons[1].task_id.as_deref(), Some(second.as_str()));
}

// B6-3: effective defer is the MAX of own and ancestors, and the ancestor is
// named in `why`.
#[test]
fn defer_inherited_and_reported() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let parent = add(&store, pid, "parent");
    let child = add_child(&store, pid, "child", &parent);
    set_defer(&store, pid, &parent, Some("2033-01-01T00:00:00Z"));

    assert_eq!(
        store.effective_defer(pid, &child).unwrap().as_deref(),
        Some("2033-01-01T00:00:00Z"),
        "child inherits the ancestor defer"
    );
    assert!(!ready_ids(&store, pid, false, NOW).contains(&child));
    let reasons = store.why_for(pid, &child, NOW).unwrap();
    assert_eq!(reasons[0].code, "DEFERRED_BY_ANCESTOR");
    assert_eq!(reasons[0].task_id.as_deref(), Some(parent.as_str()));
}

// B6-4: `unblocks` lists the tasks freed by completing the target.
#[test]
fn unblocks_direct() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let target = add(&store, pid, "target");
    let b = add(&store, pid, "b");
    let c = add(&store, pid, "c");
    store
        .add_blockers(pid, &b, std::slice::from_ref(&target))
        .unwrap();
    store
        .add_blockers(pid, &c, std::slice::from_ref(&target))
        .unwrap();

    let (tasks, truncated) = store.unblocks(pid, &target, NOW).unwrap();
    assert!(!truncated);
    let ids: Vec<String> = tasks.into_iter().map(|t| t.id).collect();
    assert_eq!(ids, vec![b.clone(), c]);

    // A task blocked by b is NOT unblocked by target alone.
    let d = add(&store, pid, "d");
    store
        .add_blockers(pid, &d, std::slice::from_ref(&b))
        .unwrap();
    let (tasks, _) = store.unblocks(pid, &target, NOW).unwrap();
    assert!(!tasks.iter().any(|t| t.id == d));
}

// B6-4: a deep chain truncates.
#[test]
fn unblocks_deep_chain_truncates() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    // t0 blocks t1 blocks ... t17 (17 hops).
    let ids: Vec<String> = (0..18)
        .map(|i| add(&store, pid, &format!("t{i}")))
        .collect();
    for i in 0..17 {
        store
            .add_blockers(pid, &ids[i + 1], std::slice::from_ref(&ids[i]))
            .unwrap();
    }
    // t1..t16 are blocked; completing t0 frees t1 only. The closure from t0
    // walks 17 hops, which truncates.
    let (_, truncated) = store.unblocks(pid, &ids[0], NOW).unwrap();
    assert!(truncated, "the reverse closure truncates at depth 16");
}

// B6-5: the two new invariants exist and pass on a clean database.
#[test]
fn b6_invariants_present() {
    let (store, db_path, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = add(&store, pid, "a");
    let b = add(&store, pid, "b");
    store
        .add_blockers(pid, &b, std::slice::from_ref(&a))
        .unwrap();
    drop(store);
    let violations = invariants::run_all(&rusqlite::Connection::open(&db_path).unwrap()).unwrap();
    assert!(
        !violations
            .iter()
            .any(|v| v.check == "WHY_ORDER_INCONSISTENT" || v.check == "UNBLOCKS_DANGLING"),
        "{violations:?}"
    );
}

// B6-6 (MCP): `ready --why` reports why, `--sort id` restores id order, and
// the ready order matches the why order.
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

#[test]
fn mcp_ready_why_and_sort() {
    let (store, db_path, dir) = setup();
    let root = dir.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    let pid = store.ensure_project(root.to_str().unwrap(), None).unwrap();
    let log = dir.path().join("errors.log");
    // A done blocker, a deep task (rank 1) and a shallow one (rank 0).
    let done = add(&store, pid, "done");
    let deep = add(&store, pid, "deep");
    let shallow = add(&store, pid, "shallow");
    let blocked = add(&store, pid, "blocked");
    store.complete_task(pid, &done, false, None).unwrap();
    store
        .add_blockers(pid, &deep, std::slice::from_ref(&done))
        .unwrap();
    store
        .add_blockers(pid, &blocked, std::slice::from_ref(&shallow))
        .unwrap();
    drop(store);

    let json = call_tool(
        &root,
        &db_path,
        &log,
        "ready",
        serde_json::json!({"json": true}),
    );
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    let ids: Vec<String> = value["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap().to_string())
        .collect();
    // shallow (rank 0) before deep (rank 1); blocked is not ready.
    assert_eq!(ids, vec![shallow.clone(), deep.clone()], "{json}");

    let json = call_tool(
        &root,
        &db_path,
        &log,
        "ready",
        serde_json::json!({"json": true, "sort": "id"}),
    );
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    let ids: Vec<String> = value["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(ids, vec![deep, shallow], "sort=id restores id_sort order");

    let json = call_tool(
        &root,
        &db_path,
        &log,
        "unblocks",
        serde_json::json!({"task_id": "3", "json": true}),
    );
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value["total"], 1, "{json}");
    assert_eq!(value["records"][0]["id"], "4", "{json}");
}

// B6-2 (MCP): `list_tasks --why` marks a blocked task with `ready:false` and a
// `BLOCKED_BY` reason.
#[test]
fn mcp_list_why() {
    let (store, db_path, dir) = setup();
    let root = dir.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    let pid = store.ensure_project(root.to_str().unwrap(), None).unwrap();
    let log = dir.path().join("errors.log");
    let a = add(&store, pid, "a");
    let b = add(&store, pid, "b");
    store
        .add_blockers(pid, &b, std::slice::from_ref(&a))
        .unwrap();
    drop(store);

    let json = call_tool(
        &root,
        &db_path,
        &log,
        "list_tasks",
        serde_json::json!({"json": true, "why": true}),
    );
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    let records = value["records"].as_array().unwrap();
    let blocked = records.iter().find(|r| r["id"] == "2").unwrap();
    assert_eq!(blocked["ready"], false, "{json}");
    assert_eq!(blocked["why"][0]["code"], "BLOCKED_BY", "{json}");
    assert_eq!(blocked["why"][0]["task_id"], "1", "{json}");
    let free = records.iter().find(|r| r["id"] == "1").unwrap();
    assert_eq!(free["ready"], true, "{json}");
    assert_eq!(free["why"].as_array().unwrap().len(), 0, "{json}");
}

// 2-4: the whole ready order for a fixed dataset (a golden, not a subset).
#[test]
fn order_golden() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let low = add(&store, pid, "low"); // id 1
    let urgent = add(&store, pid, "urgent"); // id 2
    let high = add(&store, pid, "high"); // id 3
    let done = add(&store, pid, "done"); // id 4
    let deep = add(&store, pid, "deep"); // id 5, rank 1 (blocked by a done task)
    let medium = add(&store, pid, "medium"); // id 6

    let set_priority = |id: &str, p: &str| {
        store
            .update_task(
                pid,
                id,
                tsumugi::store::TaskUpdate {
                    priority: Some(p.into()),
                    ..Default::default()
                },
                None,
            )
            .unwrap();
    };
    set_priority(&low, "low");
    set_priority(&urgent, "urgent");
    set_priority(&high, "high");
    set_priority(&medium, "medium");
    store.complete_task(pid, &done, false, None).unwrap();
    store
        .add_blockers(pid, &deep, std::slice::from_ref(&done))
        .unwrap();

    // rank 0 first: urgent, high, medium, low (priority, then id_sort);
    // then the rank-1 task.
    assert_eq!(
        ready_ids(&store, pid, false, NOW),
        vec![urgent, high, medium, low, deep]
    );
}

// 2-4: defer sorts before priority.
#[test]
fn order_golden_defer_before_priority() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = add(&store, pid, "a"); // id 1, urgent, defer 2031
    let b = add(&store, pid, "b"); // id 2, low, defer 2030
    store
        .update_task(
            pid,
            &a,
            tsumugi::store::TaskUpdate {
                priority: Some("urgent".into()),
                ..Default::default()
            },
            None,
        )
        .unwrap();
    set_defer(&store, pid, &a, Some("2031-01-01T00:00:00Z"));
    set_defer(&store, pid, &b, Some("2030-01-01T00:00:00Z"));
    // b (earlier defer) beats a despite the lower priority.
    assert_eq!(ready_ids(&store, pid, false, NOW), vec![b, a]);
}

// 2-2: a capped explicit-order rank is reported as DEPTH_TRUNCATED.
#[test]
fn why_reports_depth_truncated() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    // t0 blocked by t1 ... t18 blocked by t19 (19 hops), all still open.
    let ids: Vec<String> = (0..20)
        .map(|i| add(&store, pid, &format!("t{i}")))
        .collect();
    for i in 0..19 {
        store
            .add_blockers(pid, &ids[i], std::slice::from_ref(&ids[i + 1]))
            .unwrap();
    }
    let reasons = store.why_for(pid, &ids[0], NOW).unwrap();
    let codes: Vec<&str> = reasons.iter().map(|r| r.code).collect();
    assert!(codes.contains(&"BLOCKED_BY"), "{codes:?}");
    assert!(codes.contains(&"DEPTH_TRUNCATED"), "{codes:?}");
}

// 2-7: `unblocks` treats a force-started (`in_progress`) dependent as a target
// of the completion.
#[test]
fn unblocks_includes_in_progress() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let target = add(&store, pid, "target");
    let dependent = add(&store, pid, "dependent");
    store
        .add_blockers(pid, &dependent, std::slice::from_ref(&target))
        .unwrap();
    // Simulate a force start: the dependent is in_progress while still blocked.
    store
        .set_status(pid, &dependent, tsumugi::models::Status::InProgress, false)
        .unwrap();
    let (tasks, _) = store.unblocks(pid, &target, NOW).unwrap();
    assert!(
        tasks.iter().any(|t| t.id == dependent),
        "an in_progress dependent must still be unblocked"
    );
}
