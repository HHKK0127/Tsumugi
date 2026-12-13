// SPDX-License-Identifier: MIT OR Apache-2.0
//! M6-35..M6-40: `import_comments` and `merge_tasks` as plans.

use std::path::Path;

use rusqlite::Connection;
use tsumugi::config::Config;
use tsumugi::db;
use tsumugi::plan::{self, Plan};
use tsumugi::store::{DuePolicy, PriorityPolicy, Store};

fn store_in(dir: &Path) -> (Store, i64) {
    let store = Store::new(db::connect(&dir.join("t.db")).unwrap());
    let pid = store.ensure_project(dir.to_str().unwrap(), None).unwrap();
    (store, pid)
}

fn combined_bytes(dir: &Path) -> Vec<u8> {
    let path = dir.join("t.db");
    let mut bytes = std::fs::read(&path).unwrap();
    if let Ok(wal) = std::fs::read(format!("{}-wal", path.display())) {
        bytes.extend_from_slice(&wal);
    }
    bytes
}

// M6-35: import dry-run does not touch task_sources (or tasks).
#[test]
fn import_dry_run_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.rs"), "// TODO: one\n").unwrap();
    let (store, pid) = store_in(dir.path());
    let config = Config::default();

    let plan = plan::import(&store, pid, dir.path(), &config, None, false, true).unwrap();
    let text = plan::render(&plan);
    assert!(text.contains("new=1"), "{text}");

    let sources: i64 = Connection::open(dir.path().join("t.db"))
        .unwrap()
        .query_row("SELECT COUNT(*) FROM task_sources", [], |r| r.get(0))
        .unwrap();
    assert_eq!(sources, 0, "dry-run must not add sources");
    assert!(store.ready_tasks(pid, 10).unwrap().is_empty());
}

// M6-36: with force, a duplicate is shown but not counted as new.
#[test]
fn import_force_shows_but_does_not_count_duplicate() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.rs"), "// TODO: dup me\n").unwrap();
    let (store, pid) = store_in(dir.path());
    let config = Config::default();
    // Create the first task.
    let apply = plan::import(&store, pid, dir.path(), &config, None, false, false).unwrap();
    plan::commit(&store, &apply).unwrap();

    // A second file with the same title is a duplicate.
    std::fs::write(dir.path().join("b.rs"), "// TODO: dup me\n").unwrap();
    let plan = plan::import(&store, pid, dir.path(), &config, None, true, true).unwrap();
    let text = plan::render(&plan);
    assert!(text.contains("duplicate of #1"), "{text}");
    assert!(
        text.contains("new=0"),
        "duplicate must not count as new: {text}"
    );
}

fn merge_fixture() -> (Store, tempfile::TempDir, i64, String, Vec<String>) {
    let dir = tempfile::tempdir().unwrap();
    let (store, pid) = store_in(dir.path());
    let keep = store
        .add_task(
            pid,
            "keep",
            None,
            None,
            None,
            None,
            None,
            &["shared".into()],
            None,
            None,
            None,
        )
        .unwrap();
    let b = store
        .add_task(
            pid,
            "bee",
            None,
            None,
            Some("high"),
            Some("2026-12-10"),
            None,
            &["shared".into(), "extra".into()],
            None,
            None,
            Some(("src/b.rs", 7, "TODO", "bee")),
        )
        .unwrap();
    store.add_note(pid, &b.id, "a note").unwrap();
    store
        .add_task(
            pid,
            "child of bee",
            None,
            None,
            None,
            None,
            None,
            &[],
            Some(&b.id),
            None,
            None,
        )
        .unwrap();
    let keep_id = keep.id.clone();
    (store, dir, pid, keep_id, vec![b.id])
}

// M6-37 + M6-39: the dry-run lists materials and captures the original state.
#[test]
fn merge_dry_run_lists_materials_and_original_state() {
    let (store, dir, pid, keep, merge_ids) = merge_fixture();
    let plan = plan::merge(
        &store,
        pid,
        &keep,
        &merge_ids,
        DuePolicy::Earliest,
        PriorityPolicy::Max,
        true,
    )
    .unwrap();
    let text = plan::render(&plan);
    assert!(text.contains("- sources: 1"), "{text}");
    assert!(text.contains("- notes: 1"), "{text}");
    assert!(text.contains("- children: 1 (reparent)"), "{text}");
    assert!(text.contains("+extra"), "{text}");
    assert!(text.contains("due: 2026-12-10 (from #2)"), "{text}");
    assert!(text.contains("unmerge #2 to undo"), "{text}");

    // M6-39: `merged_from_status` must be the original status, not 'merged'.
    match &plan {
        Plan::Merge(merge) => {
            assert_eq!(
                merge.materials.from_status,
                vec![("2".to_string(), "todo".to_string())]
            );
            assert!(merge
                .materials
                .from_status
                .iter()
                .all(|(_, s)| s != "merged"));
        }
        other => panic!("unexpected {other:?}"),
    }
    let _ = dir;
}

// M6-40: the merge dry-run opens no write transaction (`-wal` unchanged).
#[test]
fn merge_dry_run_does_not_touch_wal() {
    let (store, dir, pid, keep, merge_ids) = merge_fixture();
    let before = combined_bytes(dir.path());
    let _ = plan::merge(
        &store,
        pid,
        &keep,
        &merge_ids,
        DuePolicy::Earliest,
        PriorityPolicy::Max,
        true,
    )
    .unwrap();
    assert_eq!(combined_bytes(dir.path()), before, "dry-run must not write");
}

// M6-38: if a merge target becomes `merged` after planning, commit refuses.
#[test]
fn merge_commit_rejects_after_state_change() {
    let (store, _dir, pid, keep, merge_ids) = merge_fixture();
    let plan = plan::merge(
        &store,
        pid,
        &keep,
        &merge_ids,
        DuePolicy::Keep,
        PriorityPolicy::Keep,
        false,
    )
    .unwrap();
    // Another writer merges the target first.
    store
        .merge_tasks(
            pid,
            &keep,
            &merge_ids,
            DuePolicy::Keep,
            PriorityPolicy::Keep,
            false,
        )
        .unwrap();
    let err = plan::commit(&store, &plan).unwrap_err().to_string();
    assert!(err.contains("already merged"), "{err}");
}

// The commit is authoritative: a version drift between plan and commit is a
// VERSION_CONFLICT, and the merge does not happen.
#[test]
fn merge_commit_rejects_version_drift() {
    let dir = tempfile::tempdir().unwrap();
    let (store, pid) = store_in(dir.path());
    let add = |title: &str| {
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
    };
    let keep = add("keep");
    let src = add("src");
    let plan = plan::merge(
        &store,
        pid,
        &keep,
        std::slice::from_ref(&src),
        DuePolicy::Keep,
        PriorityPolicy::Keep,
        false,
    )
    .unwrap();

    // Drift the source's version after the plan was built.
    store
        .update_task(
            pid,
            &src,
            tsumugi::store::TaskUpdate {
                title: Some("changed".into()),
                ..Default::default()
            },
            None,
        )
        .unwrap();

    let err = plan::commit(&store, &plan).unwrap_err().to_string();
    assert!(err.contains("VERSION_CONFLICT"), "{err}");
    let task = store.get_task(pid, &src).unwrap().unwrap();
    assert_ne!(task.status, "merged", "the merge must not happen");
}
