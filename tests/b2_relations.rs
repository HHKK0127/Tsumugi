// SPDX-License-Identifier: MIT OR Apache-2.0
//! B2: relations model (`blocks` / `relates` / `supersedes`).
//!
//! Per the B2 scope these tests assert relation rows and validation errors
//! only — never `status` (the blocked/todo transition is B4).

use std::path::Path;

use tsumugi::db;
use tsumugi::plan::{self, UpdateRequest};
use tsumugi::store::{DuePolicy, PriorityPolicy, Store, TaskUpdate};

fn store() -> Store {
    let dir = tempfile::tempdir().unwrap();
    // Leak the temp dir so the file outlives the store for the test.
    let path = dir.keep().join("t.db");
    Store::new(db::connect(&path).unwrap())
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

fn relation_activity(store: &Store, pid: i64) -> usize {
    store
        .activity(pid, None, None, 1000)
        .unwrap()
        .iter()
        .filter(|row| row.action == "relation")
        .count()
}

// B2-1: a task cannot block on itself.
#[test]
fn blocks_rejects_self() {
    let store = store();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = add(&store, pid, "a");
    let err = store
        .add_blockers(pid, &a, std::slice::from_ref(&a))
        .unwrap_err()
        .to_string();
    assert!(err.to_uppercase().contains("CYCLE"), "{err}");
}

// B2-2: `add_task(blocks=[new id])` is rejected (the id is unknown up front).
#[test]
fn add_task_cannot_block_itself() {
    let store = store();
    let pid = store.ensure_project("/p", None).unwrap();
    add(&store, pid, "first"); // takes id 1; the next id is 2
    let err = store
        .add_task_with_blockers(
            pid,
            "second",
            None,
            None,
            None,
            None,
            None,
            &[],
            None,
            None,
            None,
            &["2".to_string()],
        )
        .unwrap_err()
        .to_string();
    assert!(err.contains("cannot block the task being created"), "{err}");
    // The failed insert rolled back: no task 2 exists.
    assert!(store.get_task(pid, "2").unwrap().is_none());
}

// B2-3: merged/deleted tasks cannot be blocker endpoints.
#[test]
fn blocks_rejects_dead_endpoints() {
    let store = store();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = add(&store, pid, "a");
    let b = add(&store, pid, "b");
    store.soft_delete_task(pid, &b, false).unwrap();
    let err = store
        .add_blockers(pid, &a, std::slice::from_ref(&b))
        .unwrap_err()
        .to_string();
    assert!(err.contains("merged or deleted"), "{err}");

    let c = add(&store, pid, "c");
    let keep = add(&store, pid, "keep");
    store
        .merge_tasks(
            pid,
            &keep,
            std::slice::from_ref(&c),
            DuePolicy::Keep,
            PriorityPolicy::Keep,
            false,
        )
        .unwrap();
    let err = store
        .add_blockers(pid, &a, std::slice::from_ref(&c))
        .unwrap_err()
        .to_string();
    assert!(err.contains("merged or deleted"), "{err}");
}

// B2-4: superseding an already-superseded task is refused.
#[test]
fn supersede_rejects_already_superseded() {
    let store = store();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = add(&store, pid, "a");
    let b = add(&store, pid, "b");
    let target = add(&store, pid, "target");
    store
        .update_task(
            pid,
            &a,
            TaskUpdate {
                supersedes: Some(target.clone()),
                ..Default::default()
            },
            None,
        )
        .unwrap();
    let err = store
        .update_task(
            pid,
            &b,
            TaskUpdate {
                supersedes: Some(target),
                ..Default::default()
            },
            None,
        )
        .unwrap_err()
        .to_string();
    assert!(err.contains("already superseded"), "{err}");
}

// B2-5: superseding an in_progress task is allowed and warns.
#[test]
fn supersede_in_progress_warns() {
    let store = store();
    let pid = store.ensure_project("/p", None).unwrap();
    let target = add(&store, pid, "target");
    store
        .start_task(pid, &target, true, Some("test force"))
        .unwrap();
    let replacement = add(&store, pid, "replacement");

    let request = UpdateRequest {
        supersedes: Some(target.clone()),
        ..Default::default()
    };
    let plan = plan::update(&store, pid, &replacement, request, None, true).unwrap();
    assert!(
        plan::render(&plan).contains("warn: superseded an in_progress task"),
        "{}",
        plan::render(&plan)
    );

    // Commit succeeds and links the target to the replacement.
    let apply = plan::update(
        &store,
        pid,
        &replacement,
        UpdateRequest {
            supersedes: Some(target.clone()),
            ..Default::default()
        },
        None,
        false,
    )
    .unwrap();
    plan::commit(&store, &apply).unwrap();
}

// B2-6: relates is symmetric (both directions in one transaction).
#[test]
fn relates_is_symmetric() {
    let store = store();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = add(&store, pid, "a");
    let b = add(&store, pid, "b");
    store
        .update_task(
            pid,
            &a,
            TaskUpdate {
                relates_add: vec![b.clone()],
                ..Default::default()
            },
            None,
        )
        .unwrap();

    // Both directions are stored, so each task sees the other.
    assert!(
        store
            .relations(pid, &a)
            .unwrap()
            .iter()
            .any(|(rp, rid)| *rp == pid && rid == &b),
        "forward link missing"
    );
    assert!(
        store
            .relations(pid, &b)
            .unwrap()
            .iter()
            .any(|(rp, rid)| *rp == pid && rid == &a),
        "backward link missing"
    );
}

// B2-7: relates crosses projects; blocks does not.
#[test]
fn cross_project_rules() {
    let store = store();
    let p1 = store.ensure_project("/p1", None).unwrap();
    let p2 = store.ensure_project("/p2", None).unwrap();
    let a = add(&store, p1, "a"); // id 1 in p1
    add(&store, p2, "filler"); // id 1 in p2
    let b = add(&store, p2, "b"); // id 2 in p2 (distinct from a)

    // relates: allowed across projects.
    store
        .update_task(
            p1,
            &a,
            TaskUpdate {
                relates_add: vec![b.clone()],
                ..Default::default()
            },
            None,
        )
        .unwrap();

    // blocks: refused across projects.
    let err = store
        .add_blockers(p1, &a, std::slice::from_ref(&b))
        .unwrap_err()
        .to_string();
    assert!(err.contains("CROSS_PROJECT"), "{err}");
}

// B2-8: one activity row per relation change; none on a dry run.
#[test]
fn relation_activity_rows() {
    let store = store();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = add(&store, pid, "a");
    let b = add(&store, pid, "b");

    // Dry run writes nothing.
    let plan = plan::update(
        &store,
        pid,
        &a,
        UpdateRequest {
            blockers_add: vec![b.clone()],
            ..Default::default()
        },
        None,
        true,
    )
    .unwrap();
    let _ = plan::render(&plan);
    assert_eq!(relation_activity(&store, pid), 0, "dry-run must not log");

    // Apply writes exactly one relation row.
    store
        .update_task(
            pid,
            &a,
            TaskUpdate {
                blockers_add: vec![b.clone()],
                ..Default::default()
            },
            None,
        )
        .unwrap();
    assert_eq!(relation_activity(&store, pid), 1);
}

// B2-10: cross-project relates is stored four columns wide, both directions,
// and doctor sees no asymmetry.
#[test]
fn cross_project_relates_is_four_columns() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let store = Store::new(db::connect(&db).unwrap());
    let p1 = store.ensure_project("/p1", None).unwrap();
    let p2 = store.ensure_project("/p2", None).unwrap();
    let a = add(&store, p1, "a"); // 1 in p1
    add(&store, p2, "filler"); // 1 in p2
    let b = add(&store, p2, "b"); // 2 in p2
    store
        .update_task(
            p1,
            &a,
            TaskUpdate {
                relates_add: vec![b.clone()],
                ..Default::default()
            },
            None,
        )
        .unwrap();

    assert!(store
        .relations(p1, &a)
        .unwrap()
        .iter()
        .any(|(rp, rid)| *rp == p2 && rid == &b));
    assert!(store
        .relations(p2, &b)
        .unwrap()
        .iter()
        .any(|(rp, rid)| *rp == p1 && rid == &a));

    let logger = tsumugi::errors::Logger::with_path(dir.path().join("errors.log"));
    let ledger = dir.path().join("errors.signatures.json");
    let diags = tsumugi::doctor::run(
        &db,
        std::path::Path::new("/p1"),
        &tsumugi::config::Config::default(),
        &logger,
        &ledger,
        false,
    )
    .unwrap();
    assert!(
        !diags.iter().any(|d| d.code == "RELATION_ASYMMETRIC"),
        "unexpected asymmetry"
    );
}

// B2-11: superseding inherits the target's blockers, excluding the replacement.
#[test]
fn supersede_inherits_blockers() {
    let store = store();
    let pid = store.ensure_project("/p", None).unwrap();
    let x = add(&store, pid, "x");
    let b = add(&store, pid, "b");
    let a = add(&store, pid, "a");
    store
        .add_blockers(pid, &b, std::slice::from_ref(&x))
        .unwrap();
    store
        .add_blockers(pid, &b, std::slice::from_ref(&a))
        .unwrap();

    let plan = plan::update(
        &store,
        pid,
        &a,
        UpdateRequest {
            supersedes: Some(b.clone()),
            ..Default::default()
        },
        None,
        true,
    )
    .unwrap();
    assert!(
        plan::render(&plan).contains("warn: inherited 1 blocker(s)"),
        "{}",
        plan::render(&plan)
    );

    store
        .update_task(
            pid,
            &a,
            TaskUpdate {
                supersedes: Some(b.clone()),
                ..Default::default()
            },
            None,
        )
        .unwrap();
    let blockers = store.blockers_of(pid, &a).unwrap();
    assert!(blockers.contains(&x), "x must be inherited");
    assert!(!blockers.contains(&a), "self must be excluded");
}

/// Unused import guard.
#[allow(dead_code)]
fn _uses(_: &Path) {}
