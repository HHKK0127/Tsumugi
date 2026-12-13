// SPDX-License-Identifier: MIT OR Apache-2.0
//! B4-16..18: the reverse dependency closure and dry-run/apply parity.

use std::path::PathBuf;

use rusqlite::Connection;
use tsumugi::closure;
use tsumugi::db;
use tsumugi::plan::{self, UpdateRequest};
use tsumugi::store::{Store, TaskUpdate};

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

fn status(store: &Store, pid: i64, id: &str) -> String {
    store.get_task(pid, id).unwrap().unwrap().status
}

/// `d` is blocked by `e`, `e` is blocked by `t`, and the database is forced
/// into the drifted state (e already done, d still blocked) that the narrow
/// recompute used to leave behind.
fn drifted_chain(store: &Store, db_path: &std::path::Path, pid: i64) -> (String, String, String) {
    let t = add(store, pid, "t");
    let e = add(store, pid, "e");
    let d = add(store, pid, "d");
    store
        .add_blockers(pid, &e, std::slice::from_ref(&t))
        .unwrap();
    store
        .add_blockers(pid, &d, std::slice::from_ref(&e))
        .unwrap();
    // Force the intermediate done and the leaf blocked without a recompute, to
    // model "completed out of order" drift.
    {
        let conn = Connection::open(db_path).unwrap();
        conn.execute(
            "UPDATE tasks SET status = 'done' WHERE project_id = ?1 AND id = ?2",
            rusqlite::params![pid, e],
        )
        .unwrap();
        conn.execute(
            "UPDATE tasks SET status = 'blocked', blocked_manual = 0
              WHERE project_id = ?1 AND id = ?2",
            rusqlite::params![pid, d],
        )
        .unwrap();
    }
    (t, e, d)
}

// B4-16: completing the far end re-evaluates the leaf through a done
// intermediate (the narrow "direct dependents" recompute missed it).
#[test]
fn completing_far_end_reaches_leaf_through_done_intermediate() {
    let (store, db_path, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let (t, e, d) = drifted_chain(&store, &db_path, pid);
    assert_eq!(status(&store, pid, &e), "done");
    assert_eq!(status(&store, pid, &d), "blocked");

    // Completing t closes e's blocker; e is already done, so d (blocked by e)
    // must be re-evaluated and released.
    store.complete_task(pid, &t, false, None).unwrap();
    assert_eq!(status(&store, pid, &d), "todo", "leaf released via closure");
}

// B4-16 (unit): the closure is the reverse blocker walk plus descendants,
// ordered by id_sort, excluding deleted non-seeds.
#[test]
fn closure_shape_and_order() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let t = add(&store, pid, "t");
    let e = add(&store, pid, "e");
    let d = add(&store, pid, "d");
    let other = add(&store, pid, "other");
    store
        .add_blockers(pid, &e, std::slice::from_ref(&t))
        .unwrap();
    store
        .add_blockers(pid, &d, std::slice::from_ref(&e))
        .unwrap();
    // An archived intermediate is still traversed.
    store
        .set_status(pid, &e, tsumugi::models::Status::Archived, false)
        .unwrap();
    // A soft-deleted non-seed is excluded.
    store.soft_delete_task(pid, &other, false).unwrap();

    let c = store
        .resolve_closure(pid, std::slice::from_ref(&t))
        .unwrap();
    assert!(!c.truncated);
    assert!(c.ids.contains(&t) && c.ids.contains(&e) && c.ids.contains(&d));
    assert!(!c.ids.contains(&other), "deleted non-seed excluded");
    let mut sorted = c.ids.clone();
    sorted.sort_by_key(|id| tsumugi::migrations::id_sort_key(id));
    assert_eq!(c.ids, sorted, "ids are in id_sort order");
}

// B4-16-5: both closure axes use their index.
#[test]
fn closure_query_plan_uses_indexes() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = add(&store, pid, "a");
    let b = add(&store, pid, "b");
    store
        .add_blockers(pid, &a, std::slice::from_ref(&b))
        .unwrap();

    let conn = db::connect(&_db).unwrap();
    let plan = closure::query_plan(&conn, pid, &[b]).unwrap().join("\n");
    assert!(
        plan.contains("idx_blockers_blocker"),
        "reverse axis uses the blocker index:\n{plan}"
    );
    assert!(
        plan.contains("idx_tasks_parent"),
        "descendant axis uses the parent index:\n{plan}"
    );
}

/// A chain of *n* blockers: t0 is blocked by t1, t1 by t2, ...
fn chain(store: &Store, pid: i64, n: usize) -> Vec<String> {
    let ids: Vec<String> = (0..n).map(|i| add(store, pid, &format!("t{i}"))).collect();
    for i in 0..n - 1 {
        store
            .add_blockers(pid, &ids[i], std::slice::from_ref(&ids[i + 1]))
            .unwrap();
    }
    ids
}

// B4-17: a chain deeper than the limit truncates, warns, and `recompute --all`
// finishes the job.
#[test]
fn deep_chain_truncates_then_recompute_all_recovers() {
    let (store, db_path, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    // 18 tasks => 17 hops, one past RECOMPUTE_MAX_DEPTH (16).
    let ids = chain(&store, pid, 18);
    let far = ids[0].clone();

    // Drift: every intermediate is done, so `far` should be todo but is still
    // blocked. It sits 17 hops from the chain end.
    {
        let conn = Connection::open(&db_path).unwrap();
        for id in &ids[1..] {
            conn.execute(
                "UPDATE tasks SET status = 'done' WHERE project_id = ?1 AND id = ?2",
                rusqlite::params![pid, id],
            )
            .unwrap();
        }
        conn.execute(
            "UPDATE tasks SET status = 'blocked', blocked_manual = 0
              WHERE project_id = ?1 AND id = ?2",
            rusqlite::params![pid, far],
        )
        .unwrap();
    }

    // A recompute seeded at the chain end truncates before reaching `far`.
    store
        .complete_task(pid, ids.last().unwrap(), false, None)
        .unwrap();
    let warnings = store.take_warnings();
    assert!(
        warnings.iter().any(|w| w.contains("recompute truncated")),
        "expected a truncation warning, got {warnings:?}"
    );
    assert_eq!(
        status(&store, pid, &far),
        "blocked",
        "the truncated walk cannot reach `far`"
    );

    // `recompute --all` seeds every task, so the whole chain is covered.
    let (evaluated, changed, truncated) = store.recompute_all(pid).unwrap();
    assert!(evaluated >= 18);
    assert!(!truncated, "all-seed closure cannot truncate");
    assert!(changed >= 1);
    assert_eq!(
        status(&store, pid, &far),
        "todo",
        "recompute --all recovers"
    );
}

// B4-18: dry-run and apply move exactly the same rows on a deep chain.
#[test]
fn dry_run_matches_apply_on_deep_chain() {
    let (store, db_path, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let (t, _e, d) = drifted_chain(&store, &db_path, pid);

    let dry = plan::update(
        &store,
        pid,
        &t,
        UpdateRequest {
            status: Some("done".into()),
            ..Default::default()
        },
        None,
        true,
    )
    .unwrap();
    let predicted = match &dry {
        plan::Plan::Update(u) => u.transitions.len(),
        _ => panic!("expected update plan"),
    };
    let rendered = plan::render(&dry);
    assert!(
        rendered.contains(&format!("transition: #{d} blocked -> todo")),
        "{rendered}"
    );

    let before: Vec<(String, String)> = [&t, &d]
        .iter()
        .map(|id| ((*id).clone(), status(&store, pid, id)))
        .collect();
    let real = plan::update(
        &store,
        pid,
        &t,
        UpdateRequest {
            status: Some("done".into()),
            ..Default::default()
        },
        None,
        false,
    )
    .unwrap();
    plan::commit(&store, &real).unwrap();
    let actual = before
        .iter()
        .filter(|(id, old)| status(&store, pid, id) != *old)
        .count();
    assert_eq!(predicted, actual, "dry-run {predicted} vs apply {actual}");
}

// B4-16 (fixture): a soft-deleted blocker resolves the dependent, so a deleted
// task can never leave a live task blocked forever (and BLOCKED_STATE_DRIFT
// stays quiet because the effective-blocker CTE excludes deleted blockers).
#[test]
fn deleted_blocker_resolves_dependent() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let b = add(&store, pid, "blocker");
    let d = add(&store, pid, "dependent");
    store
        .add_blockers(pid, &d, std::slice::from_ref(&b))
        .unwrap();

    // Before: d is blocked and its effective blocker set is non-empty.
    assert_eq!(status(&store, pid, &d), "blocked", "d starts blocked");
    assert_eq!(
        store.unresolved_blockers_detailed(pid, &d).unwrap().len(),
        1,
        "d has an effective blocker before the delete"
    );

    store.soft_delete_task(pid, &b, false).unwrap();

    // After: the effective blocker set is empty and d is free.
    assert!(
        store
            .unresolved_blockers_detailed(pid, &d)
            .unwrap()
            .is_empty(),
        "deleted blocker is excluded from the effective set"
    );
    assert_eq!(
        status(&store, pid, &d),
        "todo",
        "deleted blocker resolves d"
    );
    let ready: Vec<String> = store
        .ready_tasks(pid, 100)
        .unwrap()
        .into_iter()
        .map(|t| t.id)
        .collect();
    assert!(
        ready.contains(&d),
        "dependent is ready after its blocker is gone"
    );
}

// B4-17-5: the batch activity row counts only real changes.
#[test]
fn batch_row_counts_only_changes() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = add(&store, pid, "a");
    let b = add(&store, pid, "b");
    let c = add(&store, pid, "c");
    store
        .add_blockers(pid, &a, &[b.clone(), c.clone()])
        .unwrap();

    let rows: Vec<_> = store
        .activity(pid, None, None, 100)
        .unwrap()
        .into_iter()
        .filter(|r| r.action == "recompute")
        .collect();
    assert_eq!(rows.len(), 1, "one batch row");
    assert!(
        rows[0]
            .new_value
            .as_deref()
            .unwrap_or_default()
            .contains("changed=1"),
        "{:?}",
        rows[0].new_value
    );
    let _ = TaskUpdate::default();
}
