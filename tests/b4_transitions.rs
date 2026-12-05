//! B4: automatic `blocked`/`todo` transitions.
//!
//! Manual blocking (`blocked_manual = 1`) is never auto-cleared; only the
//! blocker recompute manages `blocked_manual = 0` rows.

use std::path::{Path, PathBuf};

use rusqlite::Connection;
use tsumugi::config::Config;
use tsumugi::db;
use tsumugi::doctor;
use tsumugi::errors::Logger;
use tsumugi::migrations;
use tsumugi::plan::{self, UpdateRequest};
use tsumugi::store::{Store, TaskUpdate};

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

fn status(store: &Store, pid: i64, id: &str) -> String {
    store.get_task(pid, id).unwrap().unwrap().status
}

fn transitions(store: &Store, pid: i64) -> usize {
    store
        .activity(pid, None, None, 1000)
        .unwrap()
        .iter()
        .filter(|row| row.action == "transition")
        .count()
}

// B4-1: adding a blocker moves todo -> blocked.
#[test]
fn blocker_add_blocks() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = add(&store, pid, "a");
    let b = add(&store, pid, "b");

    store
        .add_blockers(pid, &a, std::slice::from_ref(&b))
        .unwrap();
    assert_eq!(status(&store, pid, &a), "blocked");
}

// B4-2: completing the blocker moves blocked -> todo.
#[test]
fn completing_blocker_unblocks() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = add(&store, pid, "a");
    let b = add(&store, pid, "b");
    store
        .add_blockers(pid, &a, std::slice::from_ref(&b))
        .unwrap();
    assert_eq!(status(&store, pid, &a), "blocked");

    store.complete_task(pid, &b, false, None).unwrap();
    assert_eq!(status(&store, pid, &a), "todo");
}

// B4-3: a manual `blocked` survives the blocker count dropping to zero.
#[test]
fn manual_blocked_is_sticky() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = add(&store, pid, "a");
    let b = add(&store, pid, "b");
    store
        .add_blockers(pid, &a, std::slice::from_ref(&b))
        .unwrap();
    // Pin it manually while it is blocked.
    store
        .update_task(
            pid,
            &a,
            TaskUpdate {
                status: Some("blocked".into()),
                ..Default::default()
            },
            None,
        )
        .unwrap();
    assert_eq!(store.blocked_manual(pid, &a).unwrap(), Some(true));

    store.complete_task(pid, &b, false, None).unwrap();
    assert_eq!(status(&store, pid, &a), "blocked", "manual must not clear");
}

// B4-4: an explicit `todo` clears the manual flag.
#[test]
fn explicit_todo_clears_manual() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = add(&store, pid, "a");
    let b = add(&store, pid, "b");
    store
        .update_task(
            pid,
            &a,
            TaskUpdate {
                status: Some("blocked".into()),
                ..Default::default()
            },
            None,
        )
        .unwrap();
    assert_eq!(store.blocked_manual(pid, &a).unwrap(), Some(true));
    // b is open but not linked, so the manual flag is the only thing holding a.
    assert_eq!(status(&store, pid, &a), "blocked");

    store
        .update_task(
            pid,
            &a,
            TaskUpdate {
                status: Some("todo".into()),
                ..Default::default()
            },
            None,
        )
        .unwrap();
    assert_eq!(store.blocked_manual(pid, &a).unwrap(), Some(false));
    assert_eq!(status(&store, pid, &a), "todo");
    let _ = b;
}

// B4-5: `in_progress` is never flipped by a blocker.
#[test]
fn in_progress_is_untouched() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = add(&store, pid, "a");
    let b = add(&store, pid, "b");
    store.start_task(pid, &a, false).unwrap();
    assert_eq!(status(&store, pid, &a), "in_progress");

    store
        .add_blockers(pid, &a, std::slice::from_ref(&b))
        .unwrap();
    assert_eq!(status(&store, pid, &a), "in_progress");
}

// B4-6: a parent's blocked state propagates to children, then each child is
// re-evaluated individually when the ancestor's blocker clears.
#[test]
fn parent_block_propagates_and_reevaluates() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let p = add(&store, pid, "p");
    let x = add(&store, pid, "x");
    let y = add(&store, pid, "y");
    let c = add_child(&store, pid, "c", &p);

    store
        .add_blockers(pid, &p, std::slice::from_ref(&x))
        .unwrap();
    assert_eq!(status(&store, pid, &p), "blocked");
    assert_eq!(status(&store, pid, &c), "blocked", "child inherits");

    // The child also has its own blocker.
    store
        .add_blockers(pid, &c, std::slice::from_ref(&y))
        .unwrap();
    store.complete_task(pid, &x, false, None).unwrap();
    assert_eq!(status(&store, pid, &p), "todo");
    assert_eq!(status(&store, pid, &c), "blocked", "own blocker remains");

    store.complete_task(pid, &y, false, None).unwrap();
    assert_eq!(status(&store, pid, &c), "todo");
}

// B4-7: purging a blocker frees its dependent.
#[test]
fn purge_blocker_unblocks() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = add(&store, pid, "a");
    let b = add(&store, pid, "b");
    store
        .add_blockers(pid, &a, std::slice::from_ref(&b))
        .unwrap();
    assert_eq!(status(&store, pid, &a), "blocked");

    store.purge_task(pid, &b, false).unwrap();
    assert_eq!(status(&store, pid, &a), "todo");
}

// B4-8: only rows whose state actually changes get a `transition` log row.
#[test]
fn transitions_log_only_changes() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = add(&store, pid, "a");
    let b = add(&store, pid, "b");
    let d = add(&store, pid, "d");

    store
        .add_blockers(pid, &a, std::slice::from_ref(&b))
        .unwrap();
    assert_eq!(transitions(&store, pid), 1, "todo -> blocked logged once");

    // a is already blocked; a second blocker changes no state.
    store
        .add_blockers(pid, &a, std::slice::from_ref(&d))
        .unwrap();
    assert_eq!(transitions(&store, pid), 1, "no log when nothing changed");
}

// B4-9: a dry-run plan predicts transitions but writes nothing.
#[test]
fn dry_run_does_not_transition() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = add(&store, pid, "a");
    let b = add(&store, pid, "b");

    let plan = plan::update(
        &store,
        pid,
        &a,
        UpdateRequest {
            blockers_add: vec![b.clone()],
            ..Default::default()
        },
        true,
    )
    .unwrap();
    let rendered = plan::render(&plan);
    assert!(rendered.contains("transition"), "{rendered}");
    assert!(rendered.contains("todo -> blocked"), "{rendered}");
    assert_eq!(status(&store, pid, &a), "todo", "dry-run wrote a status");
    assert_eq!(transitions(&store, pid), 0);
}

// B4-10: doctor reports both drift directions and `--fix` repairs them.
#[test]
fn doctor_detects_and_fixes_drift() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("proj");
    std::fs::create_dir_all(root.join("docs")).unwrap();
    let db = dir.path().join("t.db");
    let store = Store::new(db::connect(&db).unwrap());
    let pid = store.ensure_project(root.to_str().unwrap(), None).unwrap();
    let a = add(&store, pid, "a");
    let b = add(&store, pid, "b");
    let c = add(&store, pid, "c");
    drop(store);

    {
        // Direction 1: blocked with no blocker and no manual flag.
        // Direction 2: todo with an open blocker (bypassing the recompute).
        let conn = Connection::open(&db).unwrap();
        conn.execute(
            "UPDATE tasks SET status = 'blocked', blocked_manual = 0 WHERE id = ?1",
            rusqlite::params![a],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO task_blockers(project_id, task_id, blocker_id) VALUES(?1, ?2, ?3)",
            rusqlite::params![pid, c, b],
        )
        .unwrap();
    }

    let logger = Logger::with_path(dir.path().join("errors.log"));
    let ledger = dir.path().join("errors.signatures.json");
    let diagnose =
        |fix: bool| doctor::run(&db, &root, &Config::default(), &logger, &ledger, fix).unwrap();

    let diags = diagnose(false);
    assert!(
        diags.iter().any(|d| d.code == "BLOCKED_STATE_DRIFT"),
        "{:?}",
        diags.iter().map(|d| d.code).collect::<Vec<_>>()
    );

    let diags = diagnose(true);
    assert!(
        diags.iter().any(|d| d.code == "BLOCKED_STATE_DRIFT"),
        "the finding is still reported by the run that fixes it"
    );
    let store = Store::new(db::connect(&db).unwrap());
    assert_eq!(status(&store, pid, &a), "todo", "direction 1 fixed");
    assert_eq!(status(&store, pid, &c), "blocked", "direction 2 fixed");
}

// B4-11: v8 -> v9 marks existing blocked rows as manual.
#[test]
fn migration_marks_existing_blocked_manual() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let conn = Connection::open(&path).unwrap();
    migrations::apply_upto(&conn, 8).unwrap();
    conn.execute(
        "INSERT INTO projects(id, root, name, created_at, updated_at)
         VALUES(1, '/p', NULL, 't', 't')",
        [],
    )
    .unwrap();
    for (id, sort, status) in [("1", "000001", "blocked"), ("2", "000002", "todo")] {
        conn.execute(
            "INSERT INTO tasks(project_id, id, id_sort, title, status, priority, position,
                               created_at, updated_at, version)
             VALUES(1, ?1, ?2, 't', ?3, 'medium', 0, 't', 't', 1)",
            rusqlite::params![id, sort, status],
        )
        .unwrap();
    }

    migrations::migrate(&conn).unwrap();
    assert_eq!(
        migrations::user_version(&conn).unwrap(),
        migrations::SCHEMA_VERSION
    );
    let manual = |id: &str| -> i64 {
        conn.query_row(
            "SELECT blocked_manual FROM tasks WHERE id = ?1",
            rusqlite::params![id],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert_eq!(manual("1"), 1, "existing blocked row is manual");
    assert_eq!(manual("2"), 0, "todo row stays automatic");
}

/// Unused import guard.
#[allow(dead_code)]
fn _uses(_: &Path) {}
