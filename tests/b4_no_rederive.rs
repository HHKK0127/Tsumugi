// SPDX-License-Identifier: MIT OR Apache-2.0
//! B4-18-2: `commit` must apply the plan's closure and never re-derive it.
//!
//! **This file must contain exactly one `#[test]`.** It relies on a
//! process-global counter (`closure::call_count`) being undisturbed, so a
//! second test in this binary could interleave a `plan::update` between
//! `reset_counter()` and the reads and make it flaky. If you need another
//! closure-counter test, put it in its own test binary.

use std::path::PathBuf;

use rusqlite::Connection;
use tsumugi::closure;
use tsumugi::db;
use tsumugi::plan::{self, UpdateRequest};
use tsumugi::store::Store;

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

#[test]
fn commit_does_not_re_derive_closure() {
    let dir = tempfile::tempdir().unwrap();
    let db_path: PathBuf = dir.path().join("t.db");
    let store = Store::new(db::connect(&db_path).unwrap());
    let pid = store.ensure_project("/p", None).unwrap();

    let t = add(&store, pid, "t");
    let e = add(&store, pid, "e");
    let d = add(&store, pid, "d");
    store
        .add_blockers(pid, &e, std::slice::from_ref(&t))
        .unwrap();
    store
        .add_blockers(pid, &d, std::slice::from_ref(&e))
        .unwrap();
    // Force the intermediate done and the leaf blocked, without a recompute.
    {
        let conn = Connection::open(&db_path).unwrap();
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

    // Building the plan resolves the closure at least once.
    closure::reset_counter();
    assert_eq!(
        closure::call_count(),
        0,
        "the counter is polluted: this binary must hold a single test"
    );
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
    let planned = closure::call_count();
    assert!(
        planned >= 1,
        "the plan must resolve the closure (counter works)"
    );

    // Committing it must not: the closure is plan material.
    plan::commit(&store, &real).unwrap();
    assert_eq!(
        closure::call_count(),
        planned,
        "commit must not call reverse_closure"
    );
}
