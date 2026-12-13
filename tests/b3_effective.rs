// SPDX-License-Identifier: MIT OR Apache-2.0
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
        None,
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

// B3-4: the effective-blocker graph is materialised once for the whole query,
// not re-derived per output row. (2-1 replaced the `NOT IN` exclusions with
// `NOT EXISTS`, which SQLite labels a correlated scalar subquery — but it
// targets the materialised CTEs, so it is O(1) per row. The old
// "no CORRELATED SCALAR SUBQUERY at all" assertion is therefore retired.)
#[test]
fn ready_plan_materializes_the_blocker_graph() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let plan_text = store.ready_query_plan(pid).unwrap().join("\n");
    for needle in [
        "MATERIALIZE open_blocker",
        "MATERIALIZE effective",
        "idx_tasks_defer",
    ] {
        assert!(plan_text.contains(needle), "missing {needle}:\n{plan_text}");
    }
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

fn is_ready(store: &Store, pid: i64, id: &str) -> bool {
    store
        .ready_tasks(pid, 100)
        .unwrap()
        .iter()
        .any(|t| t.id == id)
}

fn inherited(store: &Store, pid: i64, task: &str, blocker: &str) -> Option<bool> {
    store
        .effective_blockers(pid)
        .unwrap()
        .into_iter()
        .find(|(t, b, _)| t == task && b == blocker)
        .map(|(_, _, inherited)| inherited)
}

// B3-5: a parent's blocker is inherited by its child (R-3).
#[test]
fn parent_blocker_inherited_by_child() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let p = add(&store, pid, "p");
    let x = add(&store, pid, "x");
    let c = add_child(&store, pid, "c", &p);
    store
        .add_blockers(pid, &p, std::slice::from_ref(&x))
        .unwrap();

    assert_eq!(
        inherited(&store, pid, &c, &x),
        Some(true),
        "child inherits x"
    );
    assert!(
        !is_ready(&store, pid, &c),
        "blocked child must not be ready"
    );
    assert!(
        !is_ready(&store, pid, &p),
        "blocked parent must not be ready"
    );
    assert!(is_ready(&store, pid, &x), "x is ready");
}

// B3-6: inheritance reaches a three-level descendant.
#[test]
fn inheritance_reaches_great_grandchild() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let p = add(&store, pid, "p");
    let x = add(&store, pid, "x");
    let c = add_child(&store, pid, "c", &p);
    let g = add_child(&store, pid, "g", &c);
    store
        .add_blockers(pid, &p, std::slice::from_ref(&x))
        .unwrap();

    assert_eq!(
        inherited(&store, pid, &g, &x),
        Some(true),
        "great-grandchild inherits"
    );
    assert!(!is_ready(&store, pid, &g));
}

// B3-7: resolving the ancestor's blocker frees the descendant.
#[test]
fn resolving_parent_blocker_frees_child() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let p = add(&store, pid, "p");
    let x = add(&store, pid, "x");
    let c = add_child(&store, pid, "c", &p);
    store
        .add_blockers(pid, &p, std::slice::from_ref(&x))
        .unwrap();
    assert!(!is_ready(&store, pid, &c));

    store.complete_task(pid, &x, false, None).unwrap();
    assert!(is_ready(&store, pid, &c), "child is ready once x is done");
}

// B3-8: a parent cycle (inserted out-of-band) does not hang `anc`.
#[test]
fn parent_cycle_completes() {
    let (store, db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = add(&store, pid, "a");
    let b = add(&store, pid, "b");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute(
        "UPDATE tasks SET parent_id = ?1 WHERE project_id = ?2 AND id = ?3",
        rusqlite::params![b, pid, a],
    )
    .unwrap();
    conn.execute(
        "UPDATE tasks SET parent_id = ?1 WHERE project_id = ?2 AND id = ?3",
        rusqlite::params![a, pid, b],
    )
    .unwrap();

    // Must return, not spin.
    let _ = store.effective_blockers(pid).unwrap();
    let _ = store.ready_tasks(pid, 50).unwrap();
}

/// Unused import guard.
#[allow(dead_code)]
fn _uses(_: &Path) {}
