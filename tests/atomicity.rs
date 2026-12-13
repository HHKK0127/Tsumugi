// SPDX-License-Identifier: MIT OR Apache-2.0
//! 段1: multi-id mutations are all-or-nothing (one transaction).
//!
//! A mid-batch failure must leave the database and the activity log untouched.

use tsumugi::db;
use tsumugi::models::Status;
use tsumugi::store::Store;

fn setup() -> (Store, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(db::connect(&dir.path().join("t.db")).unwrap());
    (store, dir)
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

fn status_of(store: &Store, pid: i64, id: &str) -> String {
    store
        .list_tasks(pid, None, None, true, None, false)
        .unwrap()
        .into_iter()
        .find(|t| t.id == id)
        .unwrap_or_else(|| panic!("task {id} not found"))
        .status
}

/// Make the update of `id` to `target` abort, so a batch fails partway.
fn fail_on(dir: &std::path::Path, id: &str, target: &str) {
    let conn = rusqlite::Connection::open(dir.join("t.db")).unwrap();
    conn.execute_batch(&format!(
        "CREATE TRIGGER fail_batch BEFORE UPDATE ON tasks
         WHEN NEW.id = '{id}' AND NEW.status = '{target}'
         BEGIN SELECT RAISE(ABORT, 'boom'); END;"
    ))
    .unwrap();
}

// 1-1: a mid-batch failure rolls back every id (complete_task).
#[test]
fn complete_tasks_is_atomic() {
    let (store, dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = add(&store, pid, "a");
    let b = add(&store, pid, "b");
    let c = add(&store, pid, "c");
    fail_on(dir.path(), &c, "done");

    let err = store.complete_tasks(pid, &[a.clone(), b.clone(), c.clone()], false, None);
    assert!(err.is_err(), "the batch must fail");
    assert_eq!(status_of(&store, pid, &a), "todo", "{a} untouched");
    assert_eq!(status_of(&store, pid, &b), "todo", "{b} untouched");
    assert_eq!(status_of(&store, pid, &c), "todo", "{c} untouched");

    // The activity log must not record a partial `complete`.
    let logged = store
        .activity(pid, None, None, 100)
        .unwrap()
        .into_iter()
        .filter(|row| row.action == "complete")
        .count();
    assert_eq!(logged, 0, "no complete row must be logged");
}

// 1-1: the same guarantee for archive (set_status_many).
#[test]
fn set_status_many_is_atomic() {
    let (store, dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = add(&store, pid, "a");
    let b = add(&store, pid, "b");
    let c = add(&store, pid, "c");
    fail_on(dir.path(), &c, "archived");

    let err = store.set_status_many(
        pid,
        &[a.clone(), b.clone(), c.clone()],
        Status::Archived,
        false,
    );
    assert!(err.is_err(), "the batch must fail");
    for id in [&a, &b, &c] {
        assert_eq!(status_of(&store, pid, id), "todo", "{id} untouched");
    }
    let logged = store
        .activity(pid, None, None, 100)
        .unwrap()
        .into_iter()
        .filter(|row| row.action == "status")
        .count();
    assert_eq!(logged, 0, "no status row must be logged");
}

// 1-1: a successful multi-id call still applies to every id.
#[test]
fn complete_tasks_applies_to_all() {
    let (store, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = add(&store, pid, "a");
    let b = add(&store, pid, "b");
    let affected = store
        .complete_tasks(pid, &[a.clone(), b.clone()], false, None)
        .unwrap();
    assert_eq!(affected, 2);
    assert_eq!(status_of(&store, pid, &a), "done");
    assert_eq!(status_of(&store, pid, &b), "done");
}

// update_task(note) writes the note in the same transaction as the UPDATE: a
// failing note insert must roll back the field change and the version bump.
#[test]
fn update_task_note_is_atomic() {
    let (store, dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = add(&store, pid, "a");
    let before = store.get_task(pid, &a).unwrap().unwrap().version;

    // Fail every note insert.
    rusqlite::Connection::open(dir.path().join("t.db"))
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER fail_note BEFORE INSERT ON notes
             BEGIN SELECT RAISE(ABORT, 'boom'); END;",
        )
        .unwrap();

    let err = store.update_task(
        pid,
        &a,
        tsumugi::store::TaskUpdate {
            title: Some("renamed".into()),
            note: Some("hello".into()),
            ..Default::default()
        },
        None,
    );
    assert!(
        err.is_err(),
        "the failing note insert must abort the update"
    );

    let task = store.get_task(pid, &a).unwrap().unwrap();
    assert_eq!(task.version, before, "the version must not move");
    assert_eq!(task.title, "a", "the field update must roll back");
    assert_eq!(task.notes.len(), 0, "no note must be written");
}
