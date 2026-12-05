//! B3: effective (inherited) blockers.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use tsumugi::db;
use tsumugi::plan::{self, UpdateRequest};
use tsumugi::store::Store;

fn setup() -> (Store, PathBuf, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let store = Store::new(db::connect(&db).unwrap());
    (store, db, dir)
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

/// t is blocked by b, b by c, c by d.
fn chain(store: &Store, pid: i64) -> (String, String, String, String) {
    let t = add(store, pid, "t");
    let b = add(store, pid, "b");
    let c = add(store, pid, "c");
    let d = add(store, pid, "d");
    store
        .add_blockers(pid, &t, std::slice::from_ref(&b))
        .unwrap();
    store
        .add_blockers(pid, &b, std::slice::from_ref(&c))
        .unwrap();
    store
        .add_blockers(pid, &c, std::slice::from_ref(&d))
        .unwrap();
    (t, b, c, d)
}

// B3-1: a three-deep blocker chain reaches the leaf as inherited.
#[test]
fn inherited_blockers_reach_the_leaf() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let (t, b, c, d) = chain(&store, pid);

    let eff: HashMap<String, bool> = store
        .effective_blockers(pid)
        .unwrap()
        .into_iter()
        .filter(|(task, _, _)| task == &t)
        .map(|(_, blocker, inherited)| (blocker, inherited))
        .collect();
    assert_eq!(eff.get(&b), Some(&false), "direct blocker");
    assert_eq!(eff.get(&c), Some(&true), "one level up");
    assert_eq!(eff.get(&d), Some(&true), "two levels up");
}

// B3-2: the message marks inherited blockers, not direct ones.
#[test]
fn inherited_display() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let (t, _b, _c, _d) = chain(&store, pid);

    let err = plan::update(
        &store,
        pid,
        &t,
        UpdateRequest {
            status: Some("in_progress".into()),
            ..Default::default()
        },
        true,
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("#2"), "{err}");
    assert!(
        !err.contains("#2 (inherited)"),
        "direct must not be marked: {err}"
    );
    assert!(err.contains("#3 (inherited)"), "{err}");
    assert!(err.contains("#4 (inherited)"), "{err}");
}

// B3-3: a blocker cycle (inserted out-of-band) does not hang the CTE.
#[test]
fn cycle_completes() {
    let (store, db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let t = add(&store, pid, "t");
    let b = add(&store, pid, "b");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute(
        "INSERT INTO task_blockers(project_id, task_id, blocker_id) VALUES(?1, ?2, ?3)",
        rusqlite::params![pid, t, b],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO task_blockers(project_id, task_id, blocker_id) VALUES(?1, ?2, ?3)",
        rusqlite::params![pid, b, t],
    )
    .unwrap();

    // Must return, not spin.
    let eff = store.effective_blockers(pid).unwrap();
    assert!(!eff.is_empty());
    let _ = store.ready_tasks(pid, 50).unwrap();
}

// B3-4: the ready query plan has no correlated scalar subquery.
#[test]
fn ready_plan_has_no_correlated_subquery() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let plan_text = store.ready_query_plan(pid).unwrap().join("\n");
    assert!(
        !plan_text
            .to_uppercase()
            .contains("CORRELATED SCALAR SUBQUERY"),
        "{plan_text}"
    );
}

/// Unused import guard.
#[allow(dead_code)]
fn _uses(_: &Path) {}
