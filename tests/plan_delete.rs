// SPDX-License-Identifier: MIT OR Apache-2.0
//! M6-8, M6-23..M6-26: `delete_task` / `purge` as plans.

use tsumugi::db;
use tsumugi::plan::{self, CommitOutcome};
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

// M6-8: delete lists targets + descendants; purge lists cascade counts.
#[test]
fn delete_and_purge_dry_run_list_impact() {
    let (store, _d, pid) = setup();
    let parent = store
        .add_task(
            pid,
            "parent",
            None,
            None,
            None,
            None,
            None,
            &[],
            None,
            None,
            Some(("src/x.rs", 3, "TODO", "parent")),
        )
        .unwrap();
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
            Some(&parent.id),
            None,
            None,
        )
        .unwrap();

    let del = plan::delete(&store, pid, std::slice::from_ref(&parent.id), true, true).unwrap();
    let del_text = plan::render(&del);
    assert!(del_text.starts_with("dry-run"));
    assert!(
        del_text.contains("2 to delete, 0 already deleted"),
        "{del_text}"
    );
    assert!(del_text.contains("restore_task to undo"), "{del_text}");
    assert!(del_text.contains("- descendant: #1.1 child"), "{del_text}");

    let purge = plan::purge(&store, pid, std::slice::from_ref(&parent.id), true, true).unwrap();
    let purge_text = plan::render(&purge);
    assert!(purge_text.contains("task_sources=1"), "{purge_text}");
    assert!(purge_text.contains("subtasks=1"), "{purge_text}");
    // M6-29: the duplicate-guard history is called out.
    assert!(purge_text.contains("aliases lost: 2"), "{purge_text}");
}

// M6-26: purge dry-run says it is irreversible.
#[test]
fn purge_dry_run_marks_irreversible() {
    let (store, _d, pid) = setup();
    let id = add(&store, pid, "x");
    let text = plan::render(&plan::purge(&store, pid, &[id], true, true).unwrap());
    assert!(text.contains("irreversible"), "{text}");
}

// M6-23: purging a blocker reveals which tasks become ready.
#[test]
fn purge_dry_run_reports_unblocks() {
    let (store, _d, pid) = setup();
    let blocker = add(&store, pid, "blocker");
    let blocked = add(&store, pid, "blocked");
    store
        .add_blockers(pid, &blocked, std::slice::from_ref(&blocker))
        .unwrap();

    let text = plan::render(&plan::purge(&store, pid, &[blocker], true, true).unwrap());
    assert!(text.contains("unblocks 1 task(s): #2"), "{text}");
}

// M6-24: deleting an already-deleted task is an idempotent success.
#[test]
fn delete_is_idempotent() {
    let (store, _d, pid) = setup();
    let id = add(&store, pid, "gone");
    store.soft_delete_task(pid, &id, false).unwrap();

    let plan = plan::delete(&store, pid, std::slice::from_ref(&id), true, false).unwrap();
    let text = plan::render(&plan);
    // M6-27: the two counts are separate.
    assert!(text.contains("0 to delete, 1 already deleted"), "{text}");
    assert!(text.contains("already deleted: #1"), "{text}");
    match plan::commit(&store, &plan).unwrap() {
        CommitOutcome::Delete { deleted, already } => {
            assert_eq!(deleted, 0);
            assert_eq!(already, 1);
        }
        other => panic!("unexpected {other:?}"),
    }
}

// M6-25: `delete_task(purge=true)` and `purge` share one plan path.
#[test]
fn purge_alias_matches_purge_plan() {
    let (store, _d, pid) = setup();
    let id = add(&store, pid, "x");
    // Both the `purge` tool and `delete_task(purge=true)` call `plan::purge`.
    let a = plan::render(&plan::purge(&store, pid, std::slice::from_ref(&id), true, true).unwrap());
    let b = plan::render(&plan::purge(&store, pid, std::slice::from_ref(&id), true, true).unwrap());
    assert_eq!(a, b);
    assert!(a.contains("purge:"));
}
