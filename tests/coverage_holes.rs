// SPDX-License-Identifier: MIT OR Apache-2.0
//! M6-43 (coverage holes): behaviours that could have shifted in the plan
//! refactor but had no test. One per tool, per the gate checklist.

use std::path::Path;
use std::process::Command;

use rusqlite::Connection;
use tsumugi::config::Config;
use tsumugi::db;
use tsumugi::plan;
use tsumugi::store::{DuePolicy, PriorityPolicy, Store};

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("git must be installed");
    assert!(out.status.success(), "git {args:?}");
}

fn repo(dir: &Path) {
    git(dir, &["init", "-q"]);
    git(dir, &["config", "user.email", "t@example.com"]);
    git(dir, &["config", "user.name", "t"]);
    std::fs::write(dir.join("README"), "hi\n").unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-qm", "init"]);
}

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

// sync_comments: a moved comment (same file+hash) only refreshes `line`.
#[test]
fn sync_moved_comment_updates_only_line() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    repo(root);
    // Start with the comment absent, so adding it later is a pure addition.
    std::fs::write(root.join("f.rs"), "\n\n\n\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "first"]);

    let store = Store::new(db::connect(&root.join("t.db")).unwrap());
    let pid = store.ensure_project(root.to_str().unwrap(), None).unwrap();
    // The source is tracked at line 1 (as if it had been seen there before).
    store
        .add_comment_task(pid, "f.rs", 1, "TODO", "moveme")
        .unwrap();

    // The comment appears further down; text (and hash) is unchanged.
    std::fs::write(root.join("f.rs"), "\n\n\n\n// TODO: moveme\n").unwrap();
    git(root, &["add", "."]);

    let config = Config::default();
    let plan = plan::sync(
        &store, pid, root, &config, "staged", true, false, None, false,
    )
    .unwrap();
    plan::commit(&store, &plan).unwrap();

    let line: i64 = Connection::open(root.join("t.db"))
        .unwrap()
        .query_row(
            "SELECT line FROM task_sources WHERE file = 'f.rs'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(line, 5, "the source line must follow the comment");
    assert_eq!(store.ready_tasks(pid, 10).unwrap().len(), 1, "no new task");
}

// sync_comments: a source missing for fewer than `stale_days` is not archived.
#[test]
fn sync_stale_below_threshold_is_not_archived() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let store = Store::new(db::connect(&path).unwrap());
    let pid = store.ensure_project("/p", None).unwrap();
    let task = store
        .add_task(
            pid,
            "recently gone",
            None,
            None,
            None,
            None,
            None,
            &[],
            None,
            None,
            Some(("gone.rs", 1, "TODO", "gone")),
        )
        .unwrap();
    // Mark it missing *now* (within the window).
    store
        .mark_source_missing(
            pid,
            "gone.rs",
            &tsumugi::store::comment_hash("gone.rs", "gone"),
        )
        .unwrap();

    let out = store
        .archive_stale(pid, Path::new("/p"), &["TODO".to_string()], 14, true)
        .unwrap();
    assert_eq!(out.archived, 0, "a fresh miss must not be archived");
    assert_eq!(
        store.get_task(pid, &task.id).unwrap().unwrap().status,
        "todo"
    );
}

// import_comments: without `force`, a duplicate is skipped (not created).
#[test]
fn import_without_force_skips_duplicate() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(db::connect(&dir.path().join("t.db")).unwrap());
    let pid = store
        .ensure_project(dir.path().to_str().unwrap(), None)
        .unwrap();
    add(&store, pid, "dup me");
    std::fs::write(dir.path().join("b.rs"), "// TODO: dup me\n").unwrap();

    let config = Config::default();
    let plan = plan::import(&store, pid, dir.path(), &config, None, false, false).unwrap();
    let outcome = plan::commit(&store, &plan).unwrap();
    match outcome {
        plan::CommitOutcome::Import {
            added,
            skipped_duplicate,
            ..
        } => {
            assert_eq!(added, 0, "a duplicate must not be created without force");
            assert_eq!(skipped_duplicate, 1);
        }
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(store.ready_tasks(pid, 10).unwrap().len(), 1);
}

// import_comments: only the configured comment kinds are imported.
#[test]
fn import_respects_kind_filter() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(db::connect(&dir.path().join("t.db")).unwrap());
    let pid = store
        .ensure_project(dir.path().to_str().unwrap(), None)
        .unwrap();
    std::fs::write(dir.path().join("a.rs"), "// TODO: nope\n// FIXME: yes\n").unwrap();

    let config = Config {
        comment_kinds: vec!["FIXME".to_string()],
        ..Config::default()
    };
    let plan = plan::import(&store, pid, dir.path(), &config, None, false, false).unwrap();
    plan::commit(&store, &plan).unwrap();

    let titles: Vec<String> = store
        .ready_tasks(pid, 10)
        .unwrap()
        .into_iter()
        .map(|t| t.title)
        .collect();
    assert_eq!(titles, vec!["yes".to_string()], "only FIXME is imported");
}

// delete_task: soft-deleting a parent cascades to its descendants.
#[test]
fn delete_cascades_to_descendants() {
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

    let plan = plan::delete(&store, pid, std::slice::from_ref(&parent), true, false).unwrap();
    plan::commit(&store, &plan).unwrap();
    assert!(
        store
            .get_task(pid, "1.1")
            .unwrap()
            .unwrap()
            .deleted_at
            .is_some(),
        "the child must be soft-deleted too"
    );
}

// purge: hard-deleting a parent removes its descendants.
#[test]
fn purge_removes_descendants() {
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

    let plan = plan::purge(&store, pid, std::slice::from_ref(&parent), false, false).unwrap();
    let outcome = plan::commit(&store, &plan).unwrap();
    assert!(matches!(outcome, plan::CommitOutcome::Purge { purged: 2 }));
    assert!(store.get_task(pid, &parent).unwrap().is_none());
    assert!(store.get_task(pid, "1.1").unwrap().is_none());
}

// restore_task: a task that is both deleted and archived comes back clean.
#[test]
fn restore_deleted_and_archived_together() {
    let (store, _d, pid) = setup();
    let id = add(&store, pid, "both");
    store.complete_task(pid, &id, false, None).unwrap();
    store.archive_tasks(pid, std::slice::from_ref(&id)).unwrap();
    store.soft_delete_task(pid, &id, false).unwrap();

    let plan = plan::restore(&store, pid, std::slice::from_ref(&id), true, true).unwrap();
    let text = plan::render(&plan);
    assert!(text.contains("deleted+archived -> todo"), "{text}");

    let apply = plan::restore(&store, pid, std::slice::from_ref(&id), true, false).unwrap();
    plan::commit(&store, &apply).unwrap();
    let task = store.get_task(pid, &id).unwrap().unwrap();
    assert_eq!(task.status, "todo");
    assert!(task.deleted_at.is_none());
    assert!(task.archived_reason.is_none());
}

// update_task: unchanged scalar fields are dropped from the effective request,
// so commit's UPDATE never mentions them.
#[test]
fn update_omits_unchanged_fields() {
    let (store, _d, pid) = setup();
    let id = add(&store, pid, "task");
    let request = plan::UpdateRequest {
        // Same value as stored, plus one real change.
        title: Some("task".into()),
        priority: Some("high".into()),
        ..Default::default()
    };
    let plan = plan::update(&store, pid, &id, request, None, true).unwrap();
    match &plan {
        plan::Plan::Update(update) => {
            assert!(
                update.request.title.is_none(),
                "unchanged title must be dropped"
            );
            assert_eq!(update.request.priority.as_deref(), Some("high"));
            assert_eq!(update.changes.len(), 1);
        }
        other => panic!("unexpected {other:?}"),
    }
}

// auto_archive: a done task without `completed_at` is never archived.
#[test]
fn auto_archive_skips_done_without_completed_at() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let store = Store::new(db::connect(&path).unwrap());
    let pid = store.ensure_project("/p", None).unwrap();
    let id = store
        .add_task(
            pid,
            "done no clock",
            None,
            Some("done"),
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
    // Simulate an imported done task with no completion timestamp.
    Connection::open(&path)
        .unwrap()
        .execute("UPDATE tasks SET completed_at = NULL WHERE id = ?1", [&id])
        .unwrap();

    let plan = plan::auto_archive(&store, pid, 14, true).unwrap();
    assert!(
        plan::render(&plan).contains("0 task(s)"),
        "{}",
        plan::render(&plan)
    );
}

// merge_tasks: `due=keep` preserves the keep task's own due date.
#[test]
fn merge_keep_due_preserves_original() {
    let (store, _d, pid) = setup();
    let keep = store
        .add_task(
            pid,
            "keep",
            None,
            None,
            None,
            Some("2026-06-01"),
            None,
            &[],
            None,
            None,
            None,
        )
        .unwrap();
    let other = store
        .add_task(
            pid,
            "other",
            None,
            None,
            None,
            Some("2020-01-01"),
            None,
            &[],
            None,
            None,
            None,
        )
        .unwrap();

    let plan = plan::merge(
        &store,
        pid,
        &keep.id,
        std::slice::from_ref(&other.id),
        DuePolicy::Keep,
        PriorityPolicy::Keep,
        false,
    )
    .unwrap();
    plan::commit(&store, &plan).unwrap();
    assert_eq!(
        store
            .get_task(pid, &keep.id)
            .unwrap()
            .unwrap()
            .due
            .as_deref(),
        Some("2026-06-01"),
        "keep must not adopt the merged due"
    );
}
