// SPDX-License-Identifier: MIT OR Apache-2.0
//! B4: automatic `blocked`/`todo` transitions.
//!
//! Manual blocking (`blocked_manual = 1`) is never auto-cleared; only the
//! blocker recompute manages `blocked_manual = 0` rows.

use std::path::PathBuf;

use rusqlite::Connection;
use tsumugi::config::Config;
use tsumugi::db;
use tsumugi::doctor;
use tsumugi::errors::Logger;
use tsumugi::migrations;
use tsumugi::plan::{self, UpdateRequest};
use tsumugi::store::{StartOutcome, Store, TaskUpdate};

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

/// The `recompute` activity rows (one per batch that changed something).
fn transitions(store: &Store, pid: i64) -> Vec<store_activity::Row> {
    store
        .activity(pid, None, None, 1000)
        .unwrap()
        .into_iter()
        .filter(|row| row.action == "recompute")
        .collect()
}

mod store_activity {
    pub use tsumugi::store::ActivityRow as Row;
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
    store.start_task(pid, &a, false, None).unwrap();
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

// B4-8/B4-17-4: a recompute writes one batch row, only when something changed.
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
    let rows = transitions(&store, pid);
    assert_eq!(rows.len(), 1, "one batch row for the todo -> blocked move");
    assert_eq!(rows[0].action, "recompute");
    assert_eq!(rows[0].task_id, None, "batch row is not per-task");
    let field = rows[0].field.clone().unwrap_or_default();
    assert_eq!(field.len(), 26, "batch_id is a ULID: {field}");
    assert!(
        rows[0]
            .new_value
            .as_deref()
            .unwrap_or_default()
            .contains("changed=1"),
        "{:?}",
        rows[0].new_value
    );

    // a is already blocked; a second blocker changes no state -> no new row.
    store
        .add_blockers(pid, &a, std::slice::from_ref(&d))
        .unwrap();
    assert_eq!(
        transitions(&store, pid).len(),
        1,
        "no log when nothing changed"
    );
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
        None,
        true,
    )
    .unwrap();
    let rendered = plan::render(&plan);
    assert!(rendered.contains("transition"), "{rendered}");
    assert!(rendered.contains("todo -> blocked"), "{rendered}");
    assert_eq!(status(&store, pid, &a), "todo", "dry-run wrote a status");
    assert_eq!(transitions(&store, pid).len(), 0);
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

// B4-12: a parent's manual block propagates to descendants via derivation.
#[test]
fn manual_block_propagates_to_descendants() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let p = add(&store, pid, "p");
    let x = add(&store, pid, "x");
    let c = add_child(&store, pid, "c", &p);
    let g = add_child(&store, pid, "g", &c);

    store
        .update_task(
            pid,
            &p,
            TaskUpdate {
                status: Some("blocked".into()),
                ..Default::default()
            },
            None,
        )
        .unwrap();

    assert_eq!(status(&store, pid, &p), "blocked");
    assert_eq!(status(&store, pid, &c), "blocked");
    assert_eq!(status(&store, pid, &g), "blocked");
    assert_eq!(store.blocked_manual(pid, &c).unwrap(), Some(false));
    assert_eq!(store.blocked_manual(pid, &g).unwrap(), Some(false));
    assert!(store.effective_manual_block(pid, &g).unwrap());

    let ready: Vec<String> = store
        .ready_tasks(pid, 100)
        .unwrap()
        .into_iter()
        .map(|t| t.id)
        .collect();
    assert!(ready.contains(&x), "x is ready");
    assert!(!ready.contains(&p) && !ready.contains(&c) && !ready.contains(&g));

    // The refusal names the reason, distinguishing own vs inherited manual.
    let err = plan::update(
        &store,
        pid,
        &p,
        UpdateRequest {
            status: Some("in_progress".into()),
            ..Default::default()
        },
        None,
        true,
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("blocked (manual)"), "{err}");
    let err = plan::update(
        &store,
        pid,
        &g,
        UpdateRequest {
            status: Some("in_progress".into()),
            ..Default::default()
        },
        None,
        true,
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("blocked (inherited manual)"), "{err}");

    // Starting a descendant is refused without force, even with no own blocker.
    match store.start_task(pid, &g, false, None).unwrap() {
        StartOutcome::NotReady { why } => assert!(
            why.iter()
                .any(|r| r.code == "BLOCKED_BY" || r.code == "MANUAL_BLOCK"),
            "{why:?}"
        ),
        other => panic!("expected NotReady, got {other:?}"),
    }
    assert_eq!(status(&store, pid, &g), "blocked");
    assert!(matches!(
        store.start_task(pid, &g, true, Some("test force")).unwrap(),
        StartOutcome::Started(_)
    ));
}

// B4-13: clearing the parent's manual block frees descendants, except a child
// that is manually blocked itself (and its own descendants).
#[test]
fn clearing_manual_parent_restores_descendants() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let p = add(&store, pid, "p");
    let c = add_child(&store, pid, "c", &p);
    let g = add_child(&store, pid, "g", &c);
    let d = add_child(&store, pid, "d", &p);

    store
        .update_task(
            pid,
            &p,
            TaskUpdate {
                status: Some("blocked".into()),
                ..Default::default()
            },
            None,
        )
        .unwrap();
    // c takes its own manual block while the parent is blocked.
    store
        .update_task(
            pid,
            &c,
            TaskUpdate {
                status: Some("blocked".into()),
                ..Default::default()
            },
            None,
        )
        .unwrap();
    assert_eq!(store.blocked_manual(pid, &c).unwrap(), Some(true));

    store
        .update_task(
            pid,
            &p,
            TaskUpdate {
                status: Some("todo".into()),
                ..Default::default()
            },
            None,
        )
        .unwrap();

    assert_eq!(status(&store, pid, &p), "todo");
    assert_eq!(status(&store, pid, &d), "todo", "sibling returns");
    assert_eq!(status(&store, pid, &c), "blocked", "own manual remains");
    assert_eq!(status(&store, pid, &g), "blocked", "inherits c's manual");
}

// B4-14: a dry run lists every descendant that would change.
#[test]
fn dry_run_lists_descendants() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let p = add(&store, pid, "p");
    let x = add(&store, pid, "x");
    let c1 = add_child(&store, pid, "c1", &p);
    let c2 = add_child(&store, pid, "c2", &p);
    let c3 = add_child(&store, pid, "c3", &p);

    let plan = plan::update(
        &store,
        pid,
        &p,
        UpdateRequest {
            blockers_add: vec![x.clone()],
            ..Default::default()
        },
        None,
        true,
    )
    .unwrap();
    let rendered = plan::render(&plan);
    assert!(
        rendered.contains("4 change(s)"),
        "count must include descendants:\n{rendered}"
    );
    for id in [&p, &c1, &c2, &c3] {
        assert!(
            rendered.contains(&format!("transition: #{id} todo -> blocked")),
            "missing #{id}:\n{rendered}"
        );
    }
}

// B4-15b: the same count agreement holds when a blocker is removed.
#[test]
fn dry_run_count_matches_apply_on_remove() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let p = add(&store, pid, "p");
    let x = add(&store, pid, "x");
    let c1 = add_child(&store, pid, "c1", &p);
    let c2 = add_child(&store, pid, "c2", &p);
    let c3 = add_child(&store, pid, "c3", &p);
    store
        .add_blockers(pid, &p, std::slice::from_ref(&x))
        .unwrap();
    assert_eq!(status(&store, pid, &c3), "blocked");

    let dry = plan::update(
        &store,
        pid,
        &p,
        UpdateRequest {
            blockers_remove: vec![x.clone()],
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

    let before: Vec<(String, String)> = [&p, &c1, &c2, &c3]
        .iter()
        .map(|id| ((*id).clone(), status(&store, pid, id)))
        .collect();
    let real = plan::update(
        &store,
        pid,
        &p,
        UpdateRequest {
            blockers_remove: vec![x],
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
    assert_eq!(actual, 4);
}

// B4-15c: supersedes predicts the replacement, the archived target, and the
// target's dependents.
#[test]
fn dry_run_supersedes_matches_apply() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let x = add(&store, pid, "x");
    let t = add(&store, pid, "t");
    let r = add(&store, pid, "r");
    let d = add(&store, pid, "d");
    store
        .add_blockers(pid, &t, std::slice::from_ref(&x))
        .unwrap();
    store
        .add_blockers(pid, &d, std::slice::from_ref(&t))
        .unwrap();
    assert_eq!(status(&store, pid, &t), "blocked");
    assert_eq!(status(&store, pid, &d), "blocked");

    let dry = plan::update(
        &store,
        pid,
        &r,
        UpdateRequest {
            supersedes: Some(t.clone()),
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
        rendered.contains(&format!("transition: #{t} blocked -> archived")),
        "{rendered}"
    );
    assert!(
        rendered.contains(&format!("transition: #{r} todo -> blocked")),
        "{rendered}"
    );
    // d stays blocked: it is transitively blocked by x through t, and x is
    // still open even after t is archived.
    assert!(
        !rendered.contains(&format!("transition: #{d}")),
        "{rendered}"
    );

    let before: Vec<(String, String)> = [&r, &t, &d]
        .iter()
        .map(|id| ((*id).clone(), status(&store, pid, id)))
        .collect();
    let real = plan::update(
        &store,
        pid,
        &r,
        UpdateRequest {
            supersedes: Some(t.clone()),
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
    assert_eq!(status(&store, pid, &r), "blocked", "inherited x");
    assert_eq!(status(&store, pid, &d), "blocked", "still blocked by x");
}

// B4-15d: superseding an unblocked target frees its dependents.
#[test]
fn dry_run_supersedes_frees_dependent() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let t = add(&store, pid, "t");
    let r = add(&store, pid, "r");
    let d = add(&store, pid, "d");
    store
        .add_blockers(pid, &d, std::slice::from_ref(&t))
        .unwrap();
    assert_eq!(status(&store, pid, &d), "blocked");

    let dry = plan::update(
        &store,
        pid,
        &r,
        UpdateRequest {
            supersedes: Some(t.clone()),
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

    let before: Vec<(String, String)> = [&r, &t, &d]
        .iter()
        .map(|id| ((*id).clone(), status(&store, pid, id)))
        .collect();
    let real = plan::update(
        &store,
        pid,
        &r,
        UpdateRequest {
            supersedes: Some(t),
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
    assert_eq!(status(&store, pid, &d), "todo");
}

// B4-15e: clearing a manual parent's status predicts every descendant too.
#[test]
fn dry_run_status_change_matches_apply() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let p = add(&store, pid, "p");
    let c1 = add_child(&store, pid, "c1", &p);
    let c2 = add_child(&store, pid, "c2", &p);
    store
        .update_task(
            pid,
            &p,
            TaskUpdate {
                status: Some("blocked".into()),
                ..Default::default()
            },
            None,
        )
        .unwrap();
    assert_eq!(status(&store, pid, &c1), "blocked");
    assert_eq!(status(&store, pid, &c2), "blocked");

    let dry = plan::update(
        &store,
        pid,
        &p,
        UpdateRequest {
            status: Some("todo".into()),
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
    for id in [&p, &c1, &c2] {
        assert!(
            rendered.contains(&format!("transition: #{id} blocked -> todo")),
            "missing #{id}:\n{rendered}"
        );
    }

    let before: Vec<(String, String)> = [&p, &c1, &c2]
        .iter()
        .map(|id| ((*id).clone(), status(&store, pid, id)))
        .collect();
    let real = plan::update(
        &store,
        pid,
        &p,
        UpdateRequest {
            status: Some("todo".into()),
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
    assert_eq!(actual, 3);
}

// B4-15: the dry-run transition count equals the rows apply really changes.
#[test]
fn dry_run_count_matches_apply() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let p = add(&store, pid, "p");
    let x = add(&store, pid, "x");
    let c1 = add_child(&store, pid, "c1", &p);
    let c2 = add_child(&store, pid, "c2", &p);
    let c3 = add_child(&store, pid, "c3", &p);

    let plan = plan::update(
        &store,
        pid,
        &p,
        UpdateRequest {
            blockers_add: vec![x.clone()],
            ..Default::default()
        },
        None,
        true,
    )
    .unwrap();
    let predicted = match &plan {
        plan::Plan::Update(u) => u.transitions.len(),
        _ => panic!("expected update plan"),
    };

    let before: Vec<(String, String)> = [&p, &c1, &c2, &c3]
        .iter()
        .map(|id| ((*id).clone(), status(&store, pid, id)))
        .collect();

    // Build a real plan and apply it.
    let real = plan::update(
        &store,
        pid,
        &p,
        UpdateRequest {
            blockers_add: vec![x],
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
    assert_eq!(actual, 4);
}
