// SPDX-License-Identifier: MIT OR Apache-2.0
//! Integration tests that exercise the store, migrations and scanner.

use std::path::Path;

use tsumugi::comments;
use tsumugi::db;
use tsumugi::migrations;
use tsumugi::models::Status;
use tsumugi::store::{Store, TaskUpdate, UpdateOutcome};

fn store() -> Store {
    Store::new(db::connect(Path::new(":memory:")).unwrap())
}

fn new_task(store: &Store, pid: i64, title: &str) -> tsumugi::store::Task {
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
}

#[test]
fn add_and_get_task() {
    let store = store();
    let pid = store.ensure_project("/tmp/proj", None).unwrap();
    let task = store
        .add_task(
            pid,
            "Write tests",
            None,
            None,
            Some("high"),
            None,
            None,
            &["#Dev".to_string(), "Quality".to_string()],
            None,
            None,
            None,
        )
        .unwrap();
    assert_eq!(task.id, "1");
    assert_eq!(task.status, "todo");
    assert_eq!(task.priority, "high");
    assert_eq!(task.tags, vec!["dev", "quality"]);
    assert_eq!(task.version, 1);
}

#[test]
fn empty_title_is_rejected() {
    let store = store();
    let pid = store.ensure_project("/tmp/proj", None).unwrap();
    let result = store.add_task(
        pid,
        "   ",
        None,
        None,
        None,
        None,
        None,
        &[],
        None,
        None,
        None,
    );
    assert!(result.is_err());
}

#[test]
fn subtask_ids_are_hierarchical() {
    let store = store();
    let pid = store.ensure_project("/tmp/proj", None).unwrap();
    let parent = new_task(&store, pid, "Parent");
    let child_a = store
        .add_task(
            pid,
            "A",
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
    let child_b = store
        .add_task(
            pid,
            "B",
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
    assert_eq!((child_a.id.as_str(), child_b.id.as_str()), ("1.1", "1.2"));
}

#[test]
fn list_builds_tree_and_hides_done() {
    let store = store();
    let pid = store.ensure_project("/tmp/proj", None).unwrap();
    let parent = new_task(&store, pid, "Parent");
    store
        .add_task(
            pid,
            "Child",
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

    let tree = store
        .list_tasks(pid, None, None, false, None, false)
        .unwrap();
    assert_eq!(tree.len(), 1);
    assert_eq!(tree[0].children.len(), 1);

    store.complete_task(pid, &parent.id, true, None).unwrap();
    assert!(store
        .list_tasks(pid, None, None, false, None, false)
        .unwrap()
        .is_empty());
    assert_eq!(
        store
            .list_tasks(pid, None, None, true, None, false)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn complete_with_subtasks_affects_descendants() {
    let store = store();
    let pid = store.ensure_project("/tmp/proj", None).unwrap();
    let parent = new_task(&store, pid, "Parent");
    store
        .add_task(
            pid,
            "Child",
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
    let affected = store.complete_task(pid, &parent.id, true, None).unwrap();
    assert_eq!(affected, 2);
}

#[test]
fn update_changes_fields_and_bumps_version() {
    let store = store();
    let pid = store.ensure_project("/tmp/proj", None).unwrap();
    let task = new_task(&store, pid, "Task");
    let outcome = store
        .update_task(
            pid,
            &task.id,
            TaskUpdate {
                title: Some("Renamed".into()),
                priority: Some("urgent".into()),
                add_tags: vec!["x".into()],
                remove_tags: vec!["missing".into()],
                ..Default::default()
            },
            None,
        )
        .unwrap();
    match outcome {
        UpdateOutcome::Updated(updated) => {
            assert_eq!(updated.title, "Renamed");
            assert_eq!(updated.priority, "urgent");
            assert_eq!(updated.tags, vec!["x"]);
            assert_eq!(updated.version, 2);
        }
        other => panic!("expected update, got {other:?}"),
    }
}

#[test]
fn optimistic_locking_detects_conflict() {
    let store = store();
    let pid = store.ensure_project("/tmp/proj", None).unwrap();
    let task = new_task(&store, pid, "Task"); // version 1

    // First writer wins with the expected version.
    let ok = store
        .update_task(
            pid,
            &task.id,
            TaskUpdate {
                title: Some("first".into()),
                ..Default::default()
            },
            Some(1),
        )
        .unwrap();
    assert!(matches!(ok, UpdateOutcome::Updated(_)));

    // Second writer still thinks version 1 -> conflict with the new version.
    let clash = store
        .update_task(
            pid,
            &task.id,
            TaskUpdate {
                title: Some("second".into()),
                ..Default::default()
            },
            Some(1),
        )
        .unwrap();
    match clash {
        UpdateOutcome::Conflict { current_version } => assert_eq!(current_version, 2),
        other => panic!("expected conflict, got {other:?}"),
    }
}

#[test]
fn soft_delete_then_restore() {
    let store = store();
    let pid = store.ensure_project("/tmp/proj", None).unwrap();
    let parent = new_task(&store, pid, "Parent");
    store
        .add_task(
            pid,
            "Child",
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

    let deleted = store.soft_delete_task(pid, &parent.id, true).unwrap();
    assert_eq!(deleted, 2);
    // Hidden from normal listings...
    assert!(store
        .list_tasks(pid, None, None, true, None, false)
        .unwrap()
        .is_empty());
    // ...but still present, and visible with include_deleted.
    assert!(store
        .get_task(pid, &parent.id)
        .unwrap()
        .unwrap()
        .deleted_at
        .is_some());
    assert_eq!(
        store
            .list_tasks(pid, None, None, true, None, true)
            .unwrap()
            .len(),
        1
    );

    let restored = store.restore_task(pid, &parent.id, true).unwrap();
    assert_eq!(restored, 2);
    assert!(store
        .get_task(pid, &parent.id)
        .unwrap()
        .unwrap()
        .deleted_at
        .is_none());
}

#[test]
fn purge_removes_permanently_and_counts() {
    let store = store();
    let pid = store.ensure_project("/tmp/proj", None).unwrap();
    let parent = new_task(&store, pid, "Parent");
    store
        .add_task(
            pid,
            "Child",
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
    let purged = store.purge_task(pid, &parent.id, true).unwrap();
    assert_eq!(purged, 2);
    assert!(store.get_task(pid, &parent.id).unwrap().is_none());
}

#[test]
fn archive_and_unarchive_round_trip() {
    let store = store();
    let pid = store.ensure_project("/tmp/proj", None).unwrap();
    let parent = new_task(&store, pid, "Parent");
    store
        .add_task(
            pid,
            "Child",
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

    let affected = store
        .set_status(pid, &parent.id, Status::Archived, true)
        .unwrap();
    assert_eq!(affected, 2);
    let archived = store.get_task(pid, &parent.id).unwrap().unwrap();
    assert_eq!(archived.status, "archived");
    assert!(archived.completed_at.is_some());

    store
        .set_status(pid, &parent.id, Status::Todo, false)
        .unwrap();
    let restored = store.get_task(pid, &parent.id).unwrap().unwrap();
    assert_eq!(restored.status, "todo");
    assert!(restored.completed_at.is_none());
}

#[test]
fn active_tasks_sorted_by_priority() {
    let store = store();
    let pid = store.ensure_project("/tmp/proj", None).unwrap();
    for (title, priority) in [("low", "low"), ("urgent", "urgent"), ("medium", "medium")] {
        store
            .add_task(
                pid,
                title,
                None,
                None,
                Some(priority),
                None,
                None,
                &[],
                None,
                None,
                None,
            )
            .unwrap();
    }
    let active = store.get_active_tasks(pid).unwrap();
    let priorities: Vec<_> = active.iter().map(|t| t.priority.as_str()).collect();
    assert_eq!(priorities, vec!["urgent", "medium", "low"]);
}

#[test]
fn comment_scanner_finds_and_filters() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("src/main.rs"),
        "// TODO: refactor\nlet x = 1; // FIXME later\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join("node_modules")).unwrap();
    std::fs::write(dir.path().join("node_modules/dep.js"), "// TODO nope\n").unwrap();

    let results = comments::scan(
        &[".".to_string()],
        &comments::DEFAULT_KINDS
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>(),
        &["node_modules".to_string()],
        dir.path(),
        100,
    )
    .unwrap();

    let kinds: Vec<_> = results.iter().map(|c| c.kind.as_str()).collect();
    assert!(kinds.contains(&"TODO"));
    assert!(kinds.contains(&"FIXME"));
    assert!(results.iter().all(|c| !c.path.contains("node_modules")));
}

#[test]
fn fresh_database_reports_current_schema_version() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fresh.db");
    let conn = db::connect(&path).unwrap();
    assert_eq!(
        migrations::user_version(&conn).unwrap(),
        migrations::SCHEMA_VERSION
    );
}

#[test]
fn legacy_database_is_migrated_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy.db");
    {
        // A pre-migration `tasks` table: no `version` / `deleted_at`, user_version 0.
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE tasks (
                project_id INTEGER NOT NULL, id TEXT NOT NULL, parent_id TEXT,
                title TEXT NOT NULL, description TEXT, status TEXT NOT NULL DEFAULT 'todo',
                priority TEXT NOT NULL DEFAULT 'medium', due TEXT, assignee TEXT,
                position INTEGER NOT NULL DEFAULT 0, created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL, completed_at TEXT,
                PRIMARY KEY (project_id, id)
            );",
        )
        .unwrap();
    }
    let conn = db::connect(&path).unwrap();
    assert_eq!(
        migrations::user_version(&conn).unwrap(),
        migrations::SCHEMA_VERSION
    );
    let has_version: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('tasks') WHERE name = 'version'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let has_deleted: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('tasks') WHERE name = 'deleted_at'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!((has_version, has_deleted), (1, 1));
}

#[test]
fn restore_from_archive_clears_reason_and_status() {
    let store = store();
    let pid = store.ensure_project("/tmp/proj", None).unwrap();
    let task = new_task(&store, pid, "Task");
    store
        .set_status(pid, &task.id, Status::Archived, false)
        .unwrap();
    let restored = store.restore_task(pid, &task.id, false).unwrap();
    assert_eq!(restored, 1);
    let task = store.get_task(pid, &task.id).unwrap().unwrap();
    assert_eq!(task.status, "todo");
    assert!(task.deleted_at.is_none());
}

#[test]
fn v3_schema_objects_exist() {
    let conn = db::connect(Path::new(":memory:")).unwrap();
    for table in [
        "task_sources",
        "task_aliases",
        "activity_log",
        "task_blockers",
    ] {
        let found: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name = ?1",
                [table],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(found, 1, "missing table {table}");
    }
    let merged_into: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('tasks') WHERE name IN ('merged_into','merged_from_status','archived_reason')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(merged_into, 3);
}

#[test]
fn newer_schema_version_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("newer.db");
    {
        let conn = db::connect(&path).unwrap();
        conn.pragma_update(None, "user_version", 9_999i64).unwrap();
    }
    assert!(db::connect(&path).is_err());
}

#[test]
fn store_always_sets_id_sort() {
    let store = store();
    let pid = store.ensure_project("/p", None).unwrap();
    let task = new_task(&store, pid, "x");
    assert!(!task.id_sort.is_empty());
    assert_eq!(task.id_sort, "000001");
}

#[test]
fn raw_insert_without_id_sort_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let conn = db::connect(&dir.path().join("t.db")).unwrap();
    conn.execute(
        "INSERT INTO projects(root, name, created_at, updated_at) VALUES('/p', 'p', 't', 't')",
        [],
    )
    .unwrap();
    let pid = conn.last_insert_rowid();
    let result = conn.execute(
        "INSERT INTO tasks(project_id, id, title, created_at, updated_at)
         VALUES(?1, '1', 'x', 't', 't')",
        rusqlite::params![pid],
    );
    assert!(
        result.is_err(),
        "CHECK(id_sort <> '') should reject the insert"
    );
}

#[test]
fn merge_moves_children_without_renaming_their_id() {
    use tsumugi::store::{DuePolicy, PriorityPolicy};
    let store = store();
    let pid = store.ensure_project("/p", None).unwrap();
    new_task(&store, pid, "keep"); // #1
    let mover = new_task(&store, pid, "mover"); // #2
    let child = store
        .add_task(
            pid,
            "child",
            None,
            None,
            None,
            None,
            None,
            &[],
            Some(&mover.id),
            None,
            None,
        )
        .unwrap(); // #2.1
    assert_eq!(child.id, "2.1");

    let report = store
        .merge_tasks(
            pid,
            "1",
            &["2".to_string()],
            DuePolicy::Keep,
            PriorityPolicy::Keep,
            false,
        )
        .unwrap();
    assert_eq!(report.merged, vec!["2".to_string()]);

    let moved = store.get_task(pid, &child.id).unwrap().unwrap();
    assert_eq!(moved.id, "2.1", "id must be immutable");
    assert_eq!(moved.parent_id.as_deref(), Some("1"));
    assert_eq!(moved.id_sort, "000001.000001");
}

#[test]
fn unmerge_restores_parent_and_sort() {
    use tsumugi::store::{DuePolicy, PriorityPolicy};
    let store = store();
    let pid = store.ensure_project("/p", None).unwrap();
    new_task(&store, pid, "parent"); // #1
    let target = store
        .add_task(
            pid,
            "target",
            None,
            None,
            None,
            None,
            None,
            &[],
            Some("1"),
            None,
            None,
        )
        .unwrap(); // #1.1
    let keep = new_task(&store, pid, "keep"); // #2
    let before = store.get_task(pid, &target.id).unwrap().unwrap();

    store
        .merge_tasks(
            pid,
            &keep.id,
            std::slice::from_ref(&target.id),
            DuePolicy::Keep,
            PriorityPolicy::Keep,
            false,
        )
        .unwrap();
    let merged = store.get_task(pid, &target.id).unwrap().unwrap();
    assert_eq!(merged.status, "merged");
    assert_eq!(merged.merged_from_parent.as_deref(), Some("1"));

    assert!(store.unmerge(pid, &target.id).unwrap());
    let restored = store.get_task(pid, &target.id).unwrap().unwrap();
    assert_eq!(restored.status, before.status);
    assert_eq!(restored.parent_id, before.parent_id);
    assert_eq!(restored.id_sort, before.id_sort);
    assert!(restored.merged_into.is_none());
}

#[test]
fn blockers_exclude_from_ready_until_done() {
    let store = store();
    let pid = store.ensure_project("/p", None).unwrap();
    let blocker = new_task(&store, pid, "blocker"); // 1
    let blocked = new_task(&store, pid, "blocked"); // 2
    store
        .add_blockers(pid, &blocked.id, std::slice::from_ref(&blocker.id))
        .unwrap();

    let ready = store.ready_tasks(pid, 20).unwrap();
    let ids: Vec<_> = ready.iter().map(|t| t.id.as_str()).collect();
    assert!(ids.contains(&blocker.id.as_str()));
    assert!(
        !ids.contains(&blocked.id.as_str()),
        "blocked task must not be ready"
    );
    assert_eq!(
        store.unresolved_blockers(pid, &blocked.id).unwrap(),
        vec![blocker.id.clone()]
    );

    store.complete_task(pid, &blocker.id, false, None).unwrap();
    let ready = store.ready_tasks(pid, 20).unwrap();
    assert!(ready.iter().any(|t| t.id == blocked.id), "now unblocked");
}

#[test]
fn cycle_detection_rejects_self_and_chain() {
    let store = store();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = new_task(&store, pid, "a"); // 1
    let b = new_task(&store, pid, "b"); // 2
    store
        .add_blockers(pid, &b.id, std::slice::from_ref(&a.id))
        .unwrap(); // b depends on a

    let self_err = store
        .add_blockers(pid, &a.id, std::slice::from_ref(&a.id))
        .unwrap_err()
        .to_string();
    assert!(self_err.to_uppercase().contains("CYCLE"), "{self_err}");

    let chain_err = store
        .add_blockers(pid, &a.id, std::slice::from_ref(&b.id))
        .unwrap_err()
        .to_string();
    assert!(chain_err.to_uppercase().contains("CYCLE"), "{chain_err}");
}

#[test]
fn find_duplicates_is_sorted_and_capped() {
    let store = store();
    let pid = store.ensure_project("/p", None).unwrap();
    store
        .add_task(
            pid,
            "the network client needs a retry",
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
    store
        .add_task(
            pid,
            "the network client should retry",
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
    store
        .add_task(
            pid,
            "unrelated weather report",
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

    let cfg = tsumugi::similarity::SimConfig::default();
    let pairs = store.find_duplicates(pid, &cfg, 0.0, 100, true).unwrap();
    assert!(!pairs.is_empty());
    for window in pairs.windows(2) {
        assert!(
            window[0].score >= window[1].score,
            "must be score-descending"
        );
    }
    let capped = store.find_duplicates(pid, &cfg, 0.0, 1, true).unwrap();
    assert_eq!(capped.len(), 1);
}

#[test]
fn find_duplicates_includes_archived_unless_live_only() {
    let store = store();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = store
        .add_task(
            pid,
            "the network client needs a retry",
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
    let b = store
        .add_task(
            pid,
            "the network client should retry",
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
    // Archive both: only the archived-inclusion path can see this pair.
    store
        .set_status(pid, &a.id, Status::Archived, false)
        .unwrap();
    store
        .set_status(pid, &b.id, Status::Archived, false)
        .unwrap();

    let cfg = tsumugi::similarity::SimConfig::default();
    let with_archived = store.find_duplicates(pid, &cfg, 0.0, 100, true).unwrap();
    assert!(
        !with_archived.is_empty(),
        "archived duplicates must be candidates by default"
    );

    let live_only = store.find_duplicates(pid, &cfg, 0.0, 100, false).unwrap();
    assert!(live_only.is_empty(), "live-only must skip archived tasks");
}

// ---------------------------------------------------------------------- //
// acceptance 6, 19-23
// ---------------------------------------------------------------------- //
fn source_and_merge_counts(path: &Path, pid: i64) -> (i64, i64) {
    let conn = rusqlite::Connection::open(path).unwrap();
    let sources: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM task_sources WHERE project_id = ?1",
            [pid],
            |r| r.get(0),
        )
        .unwrap();
    let merges: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM activity_log WHERE project_id = ?1 AND action = 'merge'",
            [pid],
            |r| r.get(0),
        )
        .unwrap();
    (sources, merges)
}

#[test]
fn merge_is_idempotent_and_remerge_does_not_duplicate() {
    use tsumugi::store::{DuePolicy, PriorityPolicy};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let store = Store::new(db::connect(&path).unwrap());
    let pid = store.ensure_project("/p", None).unwrap();

    let keep = new_task(&store, pid, "keep A"); // #1
    let b = store
        .add_task(
            pid,
            "B",
            None,
            None,
            None,
            None,
            None,
            &[],
            None,
            None,
            Some(("src/x.rs", 3, "TODO", "x")),
        )
        .unwrap(); // #2 with one source

    let run = |store: &Store| {
        store.merge_tasks(
            pid,
            &keep.id,
            std::slice::from_ref(&b.id),
            DuePolicy::Keep,
            PriorityPolicy::Keep,
            false,
        )
    };

    // 1. first merge
    run(&store).unwrap();
    assert_eq!(source_and_merge_counts(&path, pid), (1, 1));

    // 2. re-merge is refused and nothing changes
    let err = run(&store).unwrap_err().to_string();
    assert!(err.contains("already merged"), "{err}");
    assert_eq!(source_and_merge_counts(&path, pid), (1, 1));

    // 3. unmerge then re-merge: sources stay at 1, merge log reaches 2
    assert!(store.unmerge(pid, &b.id).unwrap());
    run(&store).unwrap();
    let (sources, merges) = source_and_merge_counts(&path, pid);
    assert_eq!(sources, 1, "re-merge must not duplicate task_sources");
    assert_eq!(merges, 2, "one merge log per successful merge");
    let same_file: i64 = rusqlite::Connection::open(&path)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM task_sources WHERE project_id = ?1 AND file = 'src/x.rs'",
            [pid],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(same_file, 1, "B's source must appear exactly once");
}

#[test]
fn deleted_blocker_does_not_block_ready() {
    let store = store();
    let pid = store.ensure_project("/p", None).unwrap();
    let blocker = new_task(&store, pid, "blocker"); // 1
    let blocked = new_task(&store, pid, "blocked"); // 2
    store
        .add_blockers(pid, &blocked.id, std::slice::from_ref(&blocker.id))
        .unwrap();
    store.soft_delete_task(pid, &blocker.id, false).unwrap();

    let ready = store.ready_tasks(pid, 20).unwrap();
    assert!(
        ready.iter().any(|t| t.id == blocked.id),
        "a deleted blocker must count as satisfied"
    );
}

#[test]
fn merge_rejects_deleted_target() {
    use tsumugi::store::{DuePolicy, PriorityPolicy};
    let store = store();
    let pid = store.ensure_project("/p", None).unwrap();
    let keep = new_task(&store, pid, "keep"); // 1
    let b = new_task(&store, pid, "b"); // 2
    store.soft_delete_task(pid, &b.id, false).unwrap();

    let err = store
        .merge_tasks(
            pid,
            &keep.id,
            std::slice::from_ref(&b.id),
            DuePolicy::Keep,
            PriorityPolicy::Keep,
            false,
        )
        .unwrap_err()
        .to_string();
    assert!(err.contains("merged or deleted"), "{err}");
}

#[test]
fn merge_parent_into_child_is_refused_with_guidance() {
    use tsumugi::store::{DuePolicy, PriorityPolicy};
    let store = store();
    let pid = store.ensure_project("/p", None).unwrap();
    let parent = new_task(&store, pid, "parent"); // 1
    let child = store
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
        .unwrap(); // 1.1

    let err = store
        .merge_tasks(
            pid,
            &child.id,
            std::slice::from_ref(&parent.id),
            DuePolicy::Keep,
            PriorityPolicy::Keep,
            false,
        )
        .unwrap_err()
        .to_string();
    assert!(err.contains("is a descendant of"), "{err}");
    assert!(err.contains("instead"), "should guide the caller: {err}");
}

#[test]
fn merge_tag_union_is_deduplicated() {
    use tsumugi::store::{DuePolicy, PriorityPolicy};
    let store = store();
    let pid = store.ensure_project("/p", None).unwrap();
    let keep = store
        .add_task(
            pid,
            "keep",
            None,
            None,
            None,
            None,
            None,
            &["a".into(), "b".into()],
            None,
            None,
            None,
        )
        .unwrap();
    let b = store
        .add_task(
            pid,
            "b",
            None,
            None,
            None,
            None,
            None,
            &["b".into(), "c".into()],
            None,
            None,
            None,
        )
        .unwrap();

    store
        .merge_tasks(
            pid,
            &keep.id,
            std::slice::from_ref(&b.id),
            DuePolicy::Keep,
            PriorityPolicy::Keep,
            false,
        )
        .unwrap();
    let updated = store.get_task(pid, &keep.id).unwrap().unwrap();
    assert_eq!(
        updated.tags,
        vec!["a", "b", "c"],
        "union must be deduplicated"
    );
}

#[test]
fn both_duplicate_titles_register_aliases() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let store = Store::new(db::connect(&path).unwrap());
    let pid = store.ensure_project("/p", None).unwrap();

    new_task(&store, pid, "Twin");
    new_task(&store, pid, "Twin"); // the force path still registers an alias

    let alias_rows: i64 = rusqlite::Connection::open(&path)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM task_aliases WHERE project_id = ?1 AND alias = 'twin'",
            [pid],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(alias_rows, 2, "both tasks must be registered");
    assert!(store.lookup_alias(pid, "Twin").unwrap().is_some());
}

#[test]
fn start_task_refuses_when_blocked() {
    use tsumugi::store::StartOutcome;
    let store = store();
    let pid = store.ensure_project("/p", None).unwrap();
    let blocker = new_task(&store, pid, "blocker"); // 1
    let blocked = new_task(&store, pid, "blocked"); // 2
    store
        .add_blockers(pid, &blocked.id, std::slice::from_ref(&blocker.id))
        .unwrap();

    match store.start_task(pid, &blocked.id, false, None).unwrap() {
        StartOutcome::NotReady { why } => assert!(why.iter().any(|r| {
            r.code == "BLOCKED_BY" && r.task_id.as_deref() == Some(blocker.id.as_str())
        })),
        other => panic!("expected NotReady, got {other:?}"),
    }
    assert!(matches!(
        store
            .start_task(pid, &blocked.id, true, Some("test force"))
            .unwrap(),
        StartOutcome::Started(_)
    ));
    // Already started, so a second start is refused.
    assert!(matches!(
        store.start_task(pid, &blocked.id, false, None).unwrap(),
        StartOutcome::AlreadyInProgress
    ));

    store.complete_task(pid, &blocker.id, false, None).unwrap();
    store
        .set_status(pid, &blocked.id, tsumugi::models::Status::Todo, false)
        .unwrap();
    assert!(matches!(
        store.start_task(pid, &blocked.id, false, None).unwrap(),
        StartOutcome::Started(_)
    ));
}

// ---------------------------------------------------------------------- //
// acceptance 25-27 (sync)
// ---------------------------------------------------------------------- //
fn git(root: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .expect("git must be installed");
    assert!(
        status.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&status.stderr)
    );
}

#[test]
fn japanese_filename_is_not_escaped_in_diff() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", "t@example.com"]);
    git(root, &["config", "user.name", "t"]);
    std::fs::write(root.join("README"), "hi\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "init"]);

    let name = "日本語.rs";
    std::fs::write(root.join(name), "// TODO: 日本語のタスク\n").unwrap();
    git(root, &["add", "."]);

    let kinds = vec!["TODO".to_string()];
    let diff = tsumugi::git::run_git_diff(root, "staged").unwrap();
    let pattern = tsumugi::comments::build_pattern(&kinds).unwrap();
    let parsed = tsumugi::git::parse_unified_diff(&diff, &pattern, &kinds, root);

    assert_eq!(parsed.added.len(), 1);
    assert_eq!(parsed.added[0].file, name, "path must not be octal-escaped");
    assert!(parsed.added[0].text.contains("日本語のタスク"));
}

fn kinds() -> Vec<String> {
    vec!["TODO".to_string()]
}

fn add_missing_source(path: &Path, pid: i64, task_id: &str, file: &str, hash: &str) {
    rusqlite::Connection::open(path)
        .unwrap()
        .execute(
            "INSERT INTO task_sources
                 (project_id, task_id, file, line, kind, hash, last_seen, missing_since)
             VALUES(?1, ?2, ?3, 1, 'TODO', ?4, '2000-01-01T00:00:00Z', '2000-01-01T00:00:00Z')",
            rusqlite::params![pid, task_id, file, hash],
        )
        .unwrap();
}

#[test]
fn stale_requires_all_sources_missing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let store = Store::new(db::connect(&path).unwrap());
    let pid = store.ensure_project("/p", None).unwrap();
    // a.rs has a live source (missing_since NULL); b.rs is already missing+old.
    let task = store
        .add_task(
            pid,
            "two sources",
            None,
            None,
            None,
            None,
            None,
            &[],
            None,
            None,
            Some(("a.rs", 1, "TODO", "a")),
        )
        .unwrap();
    add_missing_source(&path, pid, &task.id, "b.rs", "hash-b");

    assert_eq!(
        store
            .archive_stale(pid, Path::new("/p"), &kinds(), 14, true)
            .unwrap()
            .archived,
        0,
        "one live source must keep the task alive"
    );

    rusqlite::Connection::open(&path)
        .unwrap()
        .execute(
            "UPDATE task_sources SET missing_since = '2000-01-01T00:00:00Z' WHERE project_id = ?1",
            [pid],
        )
        .unwrap();
    assert_eq!(
        store
            .archive_stale(pid, Path::new("/p"), &kinds(), 14, true)
            .unwrap()
            .archived,
        1
    );
    let archived = store.get_task(pid, &task.id).unwrap().unwrap();
    assert_eq!(archived.status, "archived");
    assert_eq!(archived.archived_reason.as_deref(), Some("source_removed"));
}

#[test]
fn stale_spares_sources_still_present_on_disk() {
    // acceptance 31: an untouched TODO that still exists is never archived.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let path = dir.path().join("t.db");
    let store = Store::new(db::connect(&path).unwrap());
    let pid = store.ensure_project(root.to_str().unwrap(), None).unwrap();
    std::fs::write(root.join("live.rs"), "// TODO: still here\n").unwrap();

    let task = store
        .add_task(
            pid,
            "live",
            None,
            None,
            None,
            None,
            None,
            &[],
            None,
            None,
            Some(("live.rs", 1, "TODO", "still here")),
        )
        .unwrap();
    // Pretend we have not seen it for a long time.
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute(
            "UPDATE task_sources SET missing_since = '2000-01-01T00:00:00Z' WHERE project_id = ?1",
            [pid],
        )
        .unwrap();

    assert_eq!(
        store
            .archive_stale(pid, root, &kinds(), 14, true)
            .unwrap()
            .archived,
        0,
        "rescan must spare a comment that still exists"
    );
    let fresh = store.get_task(pid, &task.id).unwrap().unwrap();
    assert_eq!(fresh.status, "todo");
    let missing: Option<String> = rusqlite::Connection::open(&path)
        .unwrap()
        .query_row(
            "SELECT missing_since FROM task_sources WHERE project_id = ?1",
            [pid],
            |r| r.get(0),
        )
        .unwrap();
    assert!(missing.is_none(), "missing_since must be cleared");
}

#[test]
fn refresh_clears_missing_since() {
    // acceptance 32: a reappearing comment clears the marker.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let store = Store::new(db::connect(&path).unwrap());
    let pid = store.ensure_project("/p", None).unwrap();
    let task = store
        .add_task(
            pid,
            "t",
            None,
            None,
            None,
            None,
            None,
            &[],
            None,
            None,
            Some(("a.rs", 1, "TODO", "a")),
        )
        .unwrap();
    let hash = tsumugi::store::comment_hash("a.rs", "a");

    store.mark_source_missing(pid, "a.rs", &hash).unwrap();
    let marked: Option<String> = rusqlite::Connection::open(&path)
        .unwrap()
        .query_row(
            "SELECT missing_since FROM task_sources WHERE project_id = ?1",
            [pid],
            |r| r.get(0),
        )
        .unwrap();
    assert!(marked.is_some());

    store.refresh_source(pid, "a.rs", &hash, 1).unwrap();
    let cleared: Option<String> = rusqlite::Connection::open(&path)
        .unwrap()
        .query_row(
            "SELECT missing_since FROM task_sources WHERE project_id = ?1",
            [pid],
            |r| r.get(0),
        )
        .unwrap();
    assert!(cleared.is_none());
    let _ = task;
}

#[test]
fn archive_stale_dry_run_does_not_write() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let store = Store::new(db::connect(&path).unwrap());
    let pid = store.ensure_project("/p", None).unwrap();
    let task = store
        .add_task(
            pid,
            "old",
            None,
            None,
            None,
            None,
            None,
            &[],
            None,
            None,
            Some(("a.rs", 1, "TODO", "a")),
        )
        .unwrap();
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute(
            "UPDATE task_sources SET missing_since = '2000-01-01T00:00:00Z' WHERE project_id = ?1",
            [pid],
        )
        .unwrap();

    assert_eq!(
        store
            .archive_stale(pid, Path::new("/p"), &kinds(), 14, false)
            .unwrap()
            .archived,
        1,
        "would archive one"
    );
    let fresh = store.get_task(pid, &task.id).unwrap().unwrap();
    assert_eq!(fresh.status, "todo", "dry run must not write");
}

#[test]
fn auto_archive_done_respects_days() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let store = Store::new(db::connect(&path).unwrap());
    let pid = store.ensure_project("/p", None).unwrap();
    let task = new_task(&store, pid, "done task");
    store.complete_task(pid, &task.id, false, None).unwrap();

    assert_eq!(
        store.auto_archive_done(pid, 14, true).unwrap(),
        0,
        "just-completed task is too new"
    );

    rusqlite::Connection::open(&path)
        .unwrap()
        .execute(
            "UPDATE tasks SET completed_at = '2000-01-01T00:00:00Z' WHERE project_id = ?1",
            [pid],
        )
        .unwrap();
    assert_eq!(store.auto_archive_done(pid, 14, true).unwrap(), 1);
    let archived = store.get_task(pid, &task.id).unwrap().unwrap();
    assert_eq!(archived.status, "archived");
    assert_eq!(archived.archived_reason.as_deref(), Some("auto"));
}

// ---------------------------------------------------------------------- //
// acceptance: activity log (#29)
// ---------------------------------------------------------------------- //
fn activity_store() -> (Store, tempfile::TempDir, i64) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let store = Store::new(db::connect(&path).unwrap());
    let pid = store.ensure_project("/p", None).unwrap();
    (store, dir, pid)
}

#[test]
fn activity_records_writes_newest_first() {
    let (store, _dir, pid) = activity_store();
    let task = new_task(&store, pid, "x");
    store
        .update_task(
            pid,
            &task.id,
            TaskUpdate {
                priority: Some("high".into()),
                ..Default::default()
            },
            None,
        )
        .unwrap();
    store
        .complete_task(pid, &task.id, false, Some("done"))
        .unwrap();

    let rows = store.activity(pid, Some(&task.id), None, 50).unwrap();
    let actions: Vec<&str> = rows.iter().map(|r| r.action.as_str()).collect();
    assert!(actions.contains(&"add"));
    assert!(actions.contains(&"update"));
    assert!(actions.contains(&"complete"));
    assert!(rows[0].at >= rows[rows.len() - 1].at, "newest first");
}

#[test]
fn suppressed_logging_emits_single_summary_row() {
    let (store, _dir, pid) = activity_store();
    store.set_logging(false);
    new_task(&store, pid, "a");
    new_task(&store, pid, "b");
    store.set_logging(true);
    store
        .log_event(pid, None, "sync", Some("added=2 removed=0"))
        .unwrap();

    let rows = store.activity(pid, None, None, 50).unwrap();
    assert_eq!(rows.len(), 1, "sync must collapse to one row");
    assert_eq!(rows[0].action, "sync");
    assert_eq!(rows[0].new_value.as_deref(), Some("added=2 removed=0"));
}

#[test]
fn activity_note_value_is_length_capped() {
    let (store, _dir, pid) = activity_store();
    let task = new_task(&store, pid, "x");
    let body = "n".repeat(500);
    store.add_note(pid, &task.id, &body).unwrap();

    let rows = store.activity(pid, Some(&task.id), None, 10).unwrap();
    let note = rows.iter().find(|r| r.action == "note").unwrap();
    let value = note.new_value.as_deref().unwrap();
    assert!(value.starts_with("len=500"));
    assert!(
        value.chars().count() <= 200,
        "values are truncated to 200 chars"
    );
}

// ---------------------------------------------------------------------- //
// acceptance: saved views (#30)
// ---------------------------------------------------------------------- //
#[test]
fn saved_views_roundtrip_and_query() {
    let (store, _dir, pid) = activity_store();
    let api = store
        .add_task(
            pid,
            "fix parser bug",
            None,
            None,
            None,
            Some("2020-01-01"),
            Some("alice"),
            &["api".into()],
            None,
            None,
            None,
        )
        .unwrap();
    new_task(&store, pid, "write docs");

    store.view_save(pid, "mine-api", "tag:api @alice").unwrap();
    assert_eq!(
        store.view_list(pid).unwrap(),
        vec![("mine-api".to_string(), "tag:api @alice".to_string())]
    );
    assert_eq!(
        store.view_get(pid, "mine-api").unwrap().as_deref(),
        Some("tag:api @alice")
    );

    // tag + owner + overdue
    let matched = tsumugi::ops::run_view(&store, pid, "tag:api @alice is:overdue").unwrap();
    assert!(matched.iter().any(|t| t.id == api.id));

    // free-text match
    let docs = tsumugi::ops::run_view(&store, pid, "docs").unwrap();
    assert!(docs.iter().any(|t| t.title.contains("docs")));
    assert!(
        !docs.iter().any(|t| t.id == api.id),
        "api task should not match 'docs'"
    );

    // status filter
    let todos = tsumugi::ops::run_view(&store, pid, "status:todo").unwrap();
    assert_eq!(todos.len(), 2);

    assert_eq!(store.view_delete(pid, "mine-api").unwrap(), 1);
    assert!(store.view_list(pid).unwrap().is_empty());
}

// ---------------------------------------------------------------------- //
// #32 checks: sync scope + activity thinning
// ---------------------------------------------------------------------- //
#[test]
fn scoped_reconcile_leaves_out_of_scope_sources_alone() {
    use std::collections::HashSet;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let store = Store::new(db::connect(&path).unwrap());
    let pid = store.ensure_project("/p", None).unwrap();
    let task = store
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
            Some(("src/a.rs", 1, "TODO", "x")),
        )
        .unwrap();
    // A second, live source outside the scope.
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute(
            "INSERT INTO task_sources(project_id, task_id, file, line, kind, hash, last_seen)
             VALUES(?1, ?2, 'other/b.rs', 1, 'TODO', 'h2', '2000-01-01T00:00:00Z')",
            rusqlite::params![pid, task.id],
        )
        .unwrap();

    // Nothing was seen, but only `src/` is in scope.
    let seen: HashSet<(String, String)> = HashSet::new();
    store
        .reconcile_sources(pid, &seen, true, Some(&["src/".to_string()]))
        .unwrap();

    let conn = rusqlite::Connection::open(&path).unwrap();
    let src_missing: Option<String> = conn
        .query_row(
            "SELECT missing_since FROM task_sources WHERE project_id = ?1 AND file = 'src/a.rs'",
            [pid],
            |r| r.get(0),
        )
        .unwrap();
    let other_missing: Option<String> = conn
        .query_row(
            "SELECT missing_since FROM task_sources WHERE project_id = ?1 AND file = 'other/b.rs'",
            [pid],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        src_missing.is_some(),
        "in-scope vanished source is marked missing"
    );
    assert!(
        other_missing.is_none(),
        "out-of-scope source must be untouched"
    );
}

#[test]
fn activity_log_is_not_thinned_below_limit() {
    let (store, _dir, pid) = activity_store();
    for i in 0..150 {
        new_task(&store, pid, &format!("t{i}"));
    }
    // 150 writes with zero deletions expected (thinning only above 10,000).
    let count = store.activity(pid, None, None, 1000).unwrap().len();
    assert_eq!(count, 150, "no thinning below 10,000 rows");
}

// M6-1: auto_archive dry-run leaves the database bytes and mtime unchanged.
#[test]
fn auto_archive_dry_run_leaves_db_untouched() {
    use tsumugi::config::Config;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let store = Store::new(db::connect(&path).unwrap());
    let pid = store.ensure_project("/p", None).unwrap();
    let task = new_task(&store, pid, "done old");
    store.complete_task(pid, &task.id, false, None).unwrap();
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute(
            "UPDATE tasks SET completed_at = '2000-01-01T00:00:00Z' WHERE project_id = ?1",
            [pid],
        )
        .unwrap();

    let config = Config {
        auto_archive_days: Some(14),
        ..Config::default()
    };

    let snapshot = || {
        let mut bytes = std::fs::read(&path).unwrap();
        if let Ok(wal) = std::fs::read(format!("{}-wal", path.display())) {
            bytes.extend_from_slice(&wal);
        }
        (
            tsumugi::hash::sha1_hex(&bytes),
            std::fs::metadata(&path).unwrap().modified().unwrap(),
        )
    };
    let before = snapshot();

    let rendered = tsumugi::ops::auto_archive(&store, pid, &config, true).unwrap();
    assert!(rendered.starts_with("dry-run"), "{rendered}");
    assert!(rendered.contains("#1"), "{rendered}");
    assert_eq!(snapshot(), before, "dry-run must not touch the db");

    // The real run actually archives (existing behaviour preserved).
    let applied = tsumugi::ops::auto_archive(&store, pid, &config, false).unwrap();
    assert!(!applied.starts_with("dry-run"));
    assert_eq!(
        store.get_task(pid, &task.id).unwrap().unwrap().status,
        "archived"
    );
}

// M6-10: commit reports the real count and never logs an empty run.
#[test]
fn auto_archive_commit_reports_actual_and_skips_log_when_empty() {
    use tsumugi::plan::{auto_archive, commit, CommitOutcome};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let store = Store::new(db::connect(&path).unwrap());
    let pid = store.ensure_project("/p", None).unwrap();
    let task = new_task(&store, pid, "done old");
    store.complete_task(pid, &task.id, false, None).unwrap();
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute(
            "UPDATE tasks SET completed_at = '2000-01-01T00:00:00Z' WHERE project_id = ?1",
            [pid],
        )
        .unwrap();

    let plan = auto_archive(&store, pid, 14, false).unwrap();
    match commit(&store, &plan).unwrap() {
        CommitOutcome::AutoArchive { archived } => assert_eq!(archived, 1),
        other => panic!("unexpected {other:?}"),
    }
    // Re-committing the same plan changes nothing (task is no longer 'done').
    match commit(&store, &plan).unwrap() {
        CommitOutcome::AutoArchive { archived } => assert_eq!(archived, 0),
        other => panic!("unexpected {other:?}"),
    }
    let logs = store
        .activity(pid, None, None, 100)
        .unwrap()
        .iter()
        .filter(|r| r.action == "auto_archive")
        .count();
    assert_eq!(logs, 1, "an empty commit must not log");

    // M6-11: the compatibility wrapper goes through the plan (dry = no write).
    let task2 = new_task(&store, pid, "done old 2");
    store.complete_task(pid, &task2.id, false, None).unwrap();
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute(
            "UPDATE tasks SET completed_at = '2000-01-01T00:00:00Z' WHERE project_id = ?1",
            [pid],
        )
        .unwrap();
    assert_eq!(store.auto_archive_done(pid, 14, false).unwrap(), 1);
    assert_eq!(
        store.get_task(pid, &task2.id).unwrap().unwrap().status,
        "done"
    );
    assert_eq!(store.auto_archive_done(pid, 14, true).unwrap(), 1);
    assert_eq!(
        store.get_task(pid, &task2.id).unwrap().unwrap().status,
        "archived"
    );
}
