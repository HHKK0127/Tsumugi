// SPDX-License-Identifier: MIT OR Apache-2.0
//! A merged task is terminal, so it records `archived_reason='superseded'`;
//! the terminal markers must not survive a restore.

use std::path::Path;

use rusqlite::Connection;
use tsumugi::db;
use tsumugi::models::Status;
use tsumugi::store::{DuePolicy, PriorityPolicy, Store};

fn setup() -> (tempfile::TempDir, Store, i64) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(db::connect(&dir.path().join("t.db")).unwrap());
    let pid = store
        .ensure_project(dir.path().to_str().unwrap(), None)
        .unwrap();
    (dir, store, pid)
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

/// `(status, archived_reason, superseded_by, merged_into)`.
fn row(dir: &Path, id: &str) -> (String, Option<String>, Option<String>, Option<String>) {
    Connection::open(dir.join("t.db"))
        .unwrap()
        .query_row(
            "SELECT status, archived_reason, superseded_by, merged_into FROM tasks WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap()
}

// A merged source records why it left the active set.
#[test]
fn merge_sets_superseded() {
    let (dir, store, pid) = setup();
    let keep = add(&store, pid, "keep");
    let src = add(&store, pid, "merge me");
    store
        .merge_tasks(
            pid,
            &keep,
            std::slice::from_ref(&src),
            DuePolicy::Keep,
            PriorityPolicy::Keep,
            false,
        )
        .unwrap();
    let (status, reason, superseded_by, merged_into) = row(dir.path(), &src);
    assert_eq!(status, "merged");
    assert_eq!(reason.as_deref(), Some("superseded"));
    assert_eq!(
        superseded_by, None,
        "merge uses merged_into, not superseded_by"
    );
    assert_eq!(merged_into.as_deref(), Some(keep.as_str()));
}

// Unmerge restores the task; the terminal markers must be cleared, or the
// restored (non-archived) row keeps a stale `archived_reason`.
#[test]
fn unmerge_clears_reason_and_superseded_by() {
    let (dir, store, pid) = setup();
    let keep = add(&store, pid, "keep");
    let src = add(&store, pid, "merge me");
    store
        .merge_tasks(
            pid,
            &keep,
            std::slice::from_ref(&src),
            DuePolicy::Keep,
            PriorityPolicy::Keep,
            false,
        )
        .unwrap();
    assert!(store.unmerge(pid, &src).unwrap());
    let (status, reason, superseded_by, merged_into) = row(dir.path(), &src);
    assert_eq!(status, "todo");
    assert_eq!(reason, None, "unmerge must clear archived_reason");
    assert_eq!(superseded_by, None, "unmerge must clear superseded_by");
    assert_eq!(merged_into, None);
}

// Unarchiving a superseded task must clear `superseded_by`; otherwise the F28
// invariant SUPERSEDED_NOT_ARCHIVED fires (a non-archived row with a superseder).
#[test]
fn unarchive_of_superseded_clears_superseded_by() {
    let (dir, store, pid) = setup();
    let new = add(&store, pid, "new");
    let old = add(&store, pid, "old");
    // The `supersedes` path archives the old task with reason 'superseded'.
    Connection::open(dir.path().join("t.db"))
        .unwrap()
        .execute(
            "UPDATE tasks SET status = 'archived', archived_reason = 'superseded',
                superseded_by = ?1 WHERE id = ?2",
            rusqlite::params![new, old],
        )
        .unwrap();

    store
        .set_status_many(pid, std::slice::from_ref(&old), Status::Todo, false)
        .unwrap();
    let (status, reason, superseded_by, _) = row(dir.path(), &old);
    assert_eq!(status, "todo");
    assert_eq!(reason, None, "unarchive must clear archived_reason");
    assert_eq!(superseded_by, None, "unarchive must clear superseded_by");

    let conn = Connection::open(dir.path().join("t.db")).unwrap();
    let violations = tsumugi::invariants::run_all(&conn).unwrap();
    assert!(
        !violations
            .iter()
            .any(|v| v.check == "SUPERSEDED_NOT_ARCHIVED"),
        "{violations:?}"
    );
}
