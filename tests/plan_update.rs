// SPDX-License-Identifier: MIT OR Apache-2.0
//! M6-2 / M6-7: `restore_task` and `update_task` as plans.

use tsumugi::db;
use tsumugi::plan::{self, UpdateRequest};
use tsumugi::store::Store;

fn setup() -> (Store, tempfile::TempDir, i64) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(db::connect(&dir.path().join("t.db")).unwrap());
    let pid = store
        .ensure_project(dir.path().to_str().unwrap(), None)
        .unwrap();
    (store, dir, pid)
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

// restore dry-run shows the state it comes from.
#[test]
fn restore_dry_run_shows_source_state() {
    let (store, _d, pid) = setup();
    let id = add(&store, pid, "gone");
    store.soft_delete_task(pid, &id, false).unwrap();

    let plan = plan::restore(&store, pid, std::slice::from_ref(&id), true, true).unwrap();
    let text = plan::render(&plan);
    assert!(text.starts_with("dry-run"));
    assert!(text.contains("deleted -> todo"), "{text}");

    let apply = plan::restore(&store, pid, std::slice::from_ref(&id), true, false).unwrap();
    plan::commit(&store, &apply).unwrap();
    assert_eq!(store.get_task(pid, &id).unwrap().unwrap().status, "todo");
}

// M6-30: restoring an active task is an idempotent no-op, counted separately.
#[test]
fn restore_active_is_reported_separately() {
    let (store, _d, pid) = setup();
    let id = add(&store, pid, "alive");
    let plan = plan::restore(&store, pid, std::slice::from_ref(&id), true, true).unwrap();
    let text = plan::render(&plan);
    assert!(text.contains("0 to restore, 1 already active"), "{text}");
    assert!(text.contains("already active: #1"), "{text}");
}

// M6-31: restore covers descendants and lists them.
#[test]
fn restore_lists_descendants() {
    let (store, _d, pid) = setup();
    let parent = add(&store, pid, "parent");
    store
        .add_task(
            pid,
            "child",
            None,
            None,
            None,
            None,
            None,
            &[],
            Some(&parent),
            None,
            None,
        )
        .unwrap();
    store.soft_delete_task(pid, &parent, true).unwrap();

    let plan = plan::restore(&store, pid, std::slice::from_ref(&parent), true, true).unwrap();
    let text = plan::render(&plan);
    assert!(text.contains("- descendant: #1.1 child"), "{text}");
    let apply = plan::restore(&store, pid, std::slice::from_ref(&parent), true, false).unwrap();
    plan::commit(&store, &apply).unwrap();
    assert_eq!(store.get_task(pid, "1.1").unwrap().unwrap().status, "todo");
}

// M6-32: restoring from `archived` clears `archived_reason` (shown in dry-run).
#[test]
fn restore_from_archive_clears_reason() {
    let (store, _d, pid) = setup();
    let id = add(&store, pid, "done task");
    store.complete_task(pid, &id, false, None).unwrap();
    // Archive it (reason 'auto') via the store's own connection.
    store.archive_tasks(pid, std::slice::from_ref(&id)).unwrap();
    let archived = store.get_task(pid, &id).unwrap().unwrap();
    assert_eq!(archived.archived_reason.as_deref(), Some("auto"));

    let plan = plan::restore(&store, pid, std::slice::from_ref(&id), true, true).unwrap();
    let text = plan::render(&plan);
    assert!(text.contains("archived_reason: auto -> (clear)"), "{text}");
    let apply = plan::restore(&store, pid, std::slice::from_ref(&id), true, false).unwrap();
    plan::commit(&store, &apply).unwrap();
    assert!(store
        .get_task(pid, &id)
        .unwrap()
        .unwrap()
        .archived_reason
        .is_none());
}

// M6-33: `update_task(status=in_progress)` honours the blocker guard.
#[test]
fn update_start_respects_blockers() {
    let (store, _d, pid) = setup();
    let blocker = add(&store, pid, "blocker");
    let blocked = add(&store, pid, "blocked");
    store
        .add_blockers(pid, &blocked, std::slice::from_ref(&blocker))
        .unwrap();

    let request = UpdateRequest {
        status: Some("in_progress".into()),
        ..Default::default()
    };
    let err = plan::update(&store, pid, &blocked, request.clone(), None, true)
        .unwrap_err()
        .to_string();
    assert!(err.contains("blocked by"), "{err}");

    let forced = UpdateRequest {
        force: true,
        ..request
    };
    assert!(plan::update(&store, pid, &blocked, forced, None, true).is_ok());
}

// M6-34: a version that advances after planning fails at commit.
#[test]
fn update_commit_detects_version_conflict() {
    let (store, _d, pid) = setup();
    let id = add(&store, pid, "task");
    let request = UpdateRequest {
        title: Some("first".into()),
        expected_version: Some(1),
        ..Default::default()
    };
    let plan = plan::update(&store, pid, &id, request, None, false).unwrap();

    // Another writer bumps the version.
    store
        .update_task(
            pid,
            &id,
            tsumugi::store::TaskUpdate {
                title: Some("other".into()),
                ..Default::default()
            },
            None,
        )
        .unwrap();

    let err = plan::commit(&store, &plan).unwrap_err().to_string();
    assert!(err.contains("VERSION_CONFLICT"), "{err}");
}

// M6-2: update dry-run shows `field: old -> new` for changed fields only.
#[test]
fn update_dry_run_shows_field_diff() {
    let (store, _d, pid) = setup();
    let id = add(&store, pid, "task");

    let request = UpdateRequest {
        priority: Some("high".into()),
        status: Some("in_progress".into()),
        // Unchanged values must not appear in the diff.
        title: Some("task".into()),
        ..Default::default()
    };
    let plan = plan::update(&store, pid, &id, request, None, true).unwrap();
    let text = plan::render(&plan);
    assert!(text.contains("priority: medium -> high"), "{text}");
    assert!(text.contains("status: todo -> in_progress"), "{text}");
    assert!(
        !text.contains("title:"),
        "unchanged field must be omitted: {text}"
    );
}

// M6-7: validation errors surface during the dry run, not only on commit.
#[test]
fn update_dry_run_rejects_invalid_status() {
    let (store, _d, pid) = setup();
    let id = add(&store, pid, "task");
    let request = UpdateRequest {
        status: Some("nonsense".into()),
        ..Default::default()
    };
    let err = plan::update(&store, pid, &id, request, None, true)
        .unwrap_err()
        .to_string();
    assert!(err.contains("unknown status"), "{err}");
}

// The optimistic-lock guard is checked while planning.
#[test]
fn update_dry_run_detects_version_conflict() {
    let (store, _d, pid) = setup();
    let id = add(&store, pid, "task");
    let request = UpdateRequest {
        title: Some("renamed".into()),
        expected_version: Some(99),
        ..Default::default()
    };
    let err = plan::update(&store, pid, &id, request, None, true)
        .unwrap_err()
        .to_string();
    assert!(err.contains("VERSION_CONFLICT"), "{err}");
}

// update_task parent_id is three-state: set, detach, and a same-parent update
// is dropped as a no-op.
#[test]
fn update_parent_three_states() {
    let (store, _d, pid) = setup();
    let a = add(&store, pid, "parent");
    let b = add(&store, pid, "child");

    let set = |parent: Option<&str>| {
        plan::update(
            &store,
            pid,
            &b,
            UpdateRequest {
                parent_id: Some(parent.map(|p| p.to_string())),
                ..Default::default()
            },
            None,
            false,
        )
        .unwrap()
    };

    let plan = set(Some(&a));
    assert!(
        plan::render(&plan).contains("parent_id"),
        "{}",
        plan::render(&plan)
    );
    plan::commit(&store, &plan).unwrap();
    assert_eq!(
        store
            .get_task(pid, &b)
            .unwrap()
            .unwrap()
            .parent_id
            .as_deref(),
        Some(a.as_str())
    );

    // The same parent is a no-op.
    let plan = set(Some(&a));
    match &plan {
        plan::Plan::Update(update) => {
            assert!(update.changes.is_empty(), "same parent must be a no-op")
        }
        other => panic!("expected an update plan, got {other:?}"),
    }

    // Detach.
    let plan = set(None);
    plan::commit(&store, &plan).unwrap();
    assert_eq!(store.get_task(pid, &b).unwrap().unwrap().parent_id, None);

    // Omitted -> unchanged.
    let request = UpdateRequest {
        title: Some("renamed".into()),
        ..Default::default()
    };
    let plan = plan::update(&store, pid, &b, request, None, false).unwrap();
    plan::commit(&store, &plan).unwrap();
    assert_eq!(store.get_task(pid, &b).unwrap().unwrap().parent_id, None);
}

// A cycle, a missing parent, and a parent in another project are rejected while
// planning, so a dry run fails for the same reason a real run would.
#[test]
fn update_parent_rejects_cycle_missing_and_cross_project() {
    let (store, _d, pid) = setup();
    let a = add(&store, pid, "a");
    let b = add(&store, pid, "b");
    let c = add(&store, pid, "c");
    for (child, parent) in [(&b, &a), (&c, &b)] {
        let request = UpdateRequest {
            parent_id: Some(Some(parent.clone())),
            ..Default::default()
        };
        let plan = plan::update(&store, pid, child, request, None, false).unwrap();
        plan::commit(&store, &plan).unwrap();
    }
    let err = |child: &str, parent: &str| {
        plan::update(
            &store,
            pid,
            child,
            UpdateRequest {
                parent_id: Some(Some(parent.to_string())),
                ..Default::default()
            },
            None,
            true,
        )
        .unwrap_err()
        .to_string()
    };
    assert!(err(&a, &b).contains("CYCLE"), "{}", err(&a, &b));
    assert!(err(&a, &a).contains("CYCLE"), "{}", err(&a, &a));
    assert!(err(&a, "999").contains("NOT_FOUND"), "{}", err(&a, "999"));

    // Id "4" exists only in the other project -> CROSS_PROJECT, not NOT_FOUND.
    let other = store.ensure_project("/other", None).unwrap();
    for title in ["o1", "o2", "o3", "o4"] {
        add(&store, other, title);
    }
    assert!(err(&a, "4").contains("CROSS_PROJECT"), "{}", err(&a, "4"));
}

// The store re-checks inside the write transaction (the plan is advisory).
#[test]
fn store_update_task_rejects_bad_parent() {
    let (store, _d, pid) = setup();
    let a = add(&store, pid, "a");
    let b = add(&store, pid, "b");
    let set = |child: &str, parent: &str| {
        store.update_task(
            pid,
            child,
            tsumugi::store::TaskUpdate {
                parent_id: Some(Some(parent.to_string())),
                ..Default::default()
            },
            None,
        )
    };
    set(&b, &a).unwrap();
    assert!(set(&a, &b).unwrap_err().to_string().contains("CYCLE"));
    assert!(set(&a, "999")
        .unwrap_err()
        .to_string()
        .contains("NOT_FOUND"));
}
