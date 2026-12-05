//! F28: database invariants, shared by `doctor --deep` and `sandbox`.

use std::path::{Path, PathBuf};
use std::process::Command;

use rusqlite::Connection;
use tsumugi::db;
use tsumugi::invariants::{self, Violation};
use tsumugi::store::Store;

fn healthy() -> (Store, PathBuf, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let store = Store::new(db::connect(&path).unwrap());
    let pid = store.ensure_project("/p", None).unwrap();
    for title in ["a", "b", "c"] {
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
            .unwrap();
    }
    (store, path, dir)
}

fn raw(path: &Path) -> Connection {
    let conn = Connection::open(path).unwrap();
    conn.pragma_update(None, "foreign_keys", "OFF").unwrap();
    conn
}

fn codes(violations: &[Violation]) -> Vec<&str> {
    violations.iter().map(|v| v.check).collect()
}

// F28: a healthy database has no violations.
#[test]
fn healthy_database_has_no_violations() {
    let (store, path, _dir) = healthy();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = store
        .add_task(
            pid,
            "x",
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
        .id;
    let b = store
        .add_task(
            pid,
            "y",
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
        .id;
    store.add_blockers(pid, &a, &[b]).unwrap();

    let conn = db::connect(&path).unwrap();
    let violations = invariants::run_all(&conn).unwrap();
    assert!(violations.is_empty(), "{violations:?}");
}

// F28: each listed invariant is actually detected.
#[test]
fn each_invariant_is_detected() {
    let (_store, path, _dir) = healthy();
    let conn = raw(&path);
    let pid: i64 = 1;

    // BLOCKER_SELF_REFERENCE
    conn.execute(
        "INSERT INTO task_blockers(project_id, task_id, blocker_id) VALUES(?1,'1','1')",
        rusqlite::params![pid],
    )
    .unwrap();
    // BLOCKER_DANGLING
    conn.execute(
        "INSERT INTO task_blockers(project_id, task_id, blocker_id) VALUES(?1,'1','999')",
        rusqlite::params![pid],
    )
    .unwrap();
    // RELATION_SELF_REFERENCE
    conn.execute(
        "INSERT INTO task_relations(project_id, task_id, related_project_id, related_id)
         VALUES(?1,'1',?1,'1')",
        rusqlite::params![pid],
    )
    .unwrap();
    // PARENT_CYCLE
    conn.execute(
        "UPDATE tasks SET parent_id = '2' WHERE project_id = ?1 AND id = '1'",
        rusqlite::params![pid],
    )
    .unwrap();
    conn.execute(
        "UPDATE tasks SET parent_id = '1' WHERE project_id = ?1 AND id = '2'",
        rusqlite::params![pid],
    )
    .unwrap();
    // SUPERSEDE_CYCLE
    conn.execute(
        "UPDATE tasks SET superseded_by = '2' WHERE project_id = ?1 AND id = '1'",
        rusqlite::params![pid],
    )
    .unwrap();
    conn.execute(
        "UPDATE tasks SET superseded_by = '1' WHERE project_id = ?1 AND id = '2'",
        rusqlite::params![pid],
    )
    .unwrap();
    // ARCHIVED_REASON_WITHOUT_ARCHIVE + SUPERSEDED_NOT_ARCHIVED
    conn.execute(
        "UPDATE tasks SET archived_reason = 'manual' WHERE project_id = ?1 AND id = '3'",
        rusqlite::params![pid],
    )
    .unwrap();
    // ID_SORT_DUPLICATE
    conn.execute(
        "UPDATE tasks SET id_sort = '000001' WHERE project_id = ?1 AND id = '2'",
        rusqlite::params![pid],
    )
    .unwrap();
    // MERGED_WITHOUT_TARGET
    conn.execute(
        "UPDATE tasks SET status = 'merged' WHERE project_id = ?1 AND id = '3'",
        rusqlite::params![pid],
    )
    .unwrap();
    // POSITION_DUPLICATE: two tasks sharing the same parent scope.
    conn.execute(
        "INSERT INTO tasks(project_id, id, id_sort, parent_id, title, status, priority,
                           position, created_at, updated_at, version)
         VALUES(?1,'4','000004',NULL,'d','todo','medium',0,'t','t',1)",
        rusqlite::params![pid],
    )
    .unwrap();
    conn.execute(
        "UPDATE tasks SET position = 0 WHERE project_id = ?1 AND id = '3'",
        rusqlite::params![pid],
    )
    .unwrap();
    // SAVED_VIEW_UNRUNNABLE + SAVED_VIEW_DUPLICATE_NAME
    conn.execute(
        "INSERT INTO saved_views(project_id, name, query, created_at)
         VALUES(?1,'broken','(unclosed', 't')",
        rusqlite::params![pid],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO saved_views(project_id, name, query, created_at)
         VALUES(?1,'Due','status=todo','t')",
        rusqlite::params![pid],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO saved_views(project_id, name, query, created_at)
         VALUES(?1,'due','status=done','t')",
        rusqlite::params![pid],
    )
    .unwrap();

    let violations = invariants::run_all(&conn).unwrap();
    let found = codes(&violations);
    for expected in [
        "BLOCKER_SELF_REFERENCE",
        "BLOCKER_DANGLING",
        "RELATION_SELF_REFERENCE",
        "PARENT_CYCLE",
        "SUPERSEDE_CYCLE",
        "ARCHIVED_REASON_WITHOUT_ARCHIVE",
        "ID_SORT_DUPLICATE",
        "MERGED_WITHOUT_TARGET",
        "POSITION_DUPLICATE",
        "SAVED_VIEW_UNRUNNABLE",
        "SAVED_VIEW_DUPLICATE_NAME",
    ] {
        assert!(found.contains(&expected), "missing {expected}: {found:?}");
    }
}

// F28: a schema-version mismatch is a violation.
#[test]
fn schema_version_mismatch_is_detected() {
    let (_store, path, _dir) = healthy();
    let conn = raw(&path);
    conn.pragma_update(None, "user_version", 0i64).unwrap();
    let violations = invariants::run_all(&conn).unwrap();
    let found = codes(&violations);
    assert!(found.contains(&"SCHEMA_VERSION_MISMATCH"), "{found:?}");
}

// F28: `doctor --deep` exits non-zero on a violation and writes nothing.
#[test]
fn doctor_deep_reports_and_is_read_only() {
    let (store, path, dir) = healthy();
    let pid = store.ensure_project("/p", None).unwrap();
    drop(store);
    // Break the blocked/todo invariant (a todo task with an open blocker).
    let a = "1";
    let b = "2";
    {
        let conn = raw(&path);
        conn.execute(
            "INSERT INTO task_blockers(project_id, task_id, blocker_id) VALUES(?1,?2,?3)",
            rusqlite::params![pid, a, b],
        )
        .unwrap();
    }
    let before = std::fs::read(&path).unwrap();

    let bin = env!("CARGO_BIN_EXE_tsumugi");
    let out = Command::new(bin)
        .arg("doctor")
        .arg("--deep")
        .env("TSUMUGI_DB", &path)
        .env("XDG_DATA_HOME", dir.path())
        .current_dir(dir.path())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "deep must fail: {stdout}");
    assert!(
        stdout.contains("BLOCKED_STATE_DRIFT") || stdout.contains("READY_CONTAINS_BLOCKED"),
        "{stdout}"
    );

    let after = std::fs::read(&path).unwrap();
    assert_eq!(before, after, "doctor --deep must not write");
}

// F28: a healthy database exits 0 under `--deep`.
#[test]
fn doctor_deep_passes_on_healthy() {
    let (_store, path, dir) = healthy();
    let bin = env!("CARGO_BIN_EXE_tsumugi");
    let out = Command::new(bin)
        .arg("doctor")
        .arg("--deep")
        .env("TSUMUGI_DB", &path)
        .env("XDG_DATA_HOME", dir.path())
        .current_dir(dir.path())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{stdout}");
    assert!(stdout.contains("INVARIANTS"), "{stdout}");
}
