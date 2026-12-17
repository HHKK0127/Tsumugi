// SPDX-License-Identifier: MIT OR Apache-2.0
//! M6 gate: dry-run purity, plan/render source invariants, and supplements.

use std::path::Path;

use tsumugi::config::Config;
use tsumugi::db;
use tsumugi::plan::{self, UpdateRequest};
use tsumugi::store::{DuePolicy, PriorityPolicy, Store};

fn combined(dir: &Path) -> Vec<u8> {
    let path = dir.join("t.db");
    let mut bytes = std::fs::read(&path).unwrap();
    if let Ok(wal) = std::fs::read(format!("{}-wal", path.display())) {
        bytes.extend_from_slice(&wal);
    }
    bytes
}

// M6-41: every tool's dry run leaves the db and -wal byte-identical.
#[test]
fn all_eight_dry_runs_leave_db_untouched() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.rs"), "// TODO: gate\n").unwrap();
    let store = Store::new(db::connect(&dir.path().join("t.db")).unwrap());
    let pid = store
        .ensure_project(dir.path().to_str().unwrap(), None)
        .unwrap();
    let keep = store
        .add_task(
            pid,
            "keep",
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
    let bee = store
        .add_task(
            pid,
            "bee",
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
    let gone = store
        .add_task(
            pid,
            "gone",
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
    store.soft_delete_task(pid, &gone.id, false).unwrap();
    let config = Config::default();

    let before = combined(dir.path());

    plan::auto_archive(&store, pid, 14, true).unwrap();
    plan::sync(
        &store,
        pid,
        dir.path(),
        &config,
        "HEAD",
        false,
        true,
        None,
        true,
    )
    .unwrap();
    plan::delete(&store, pid, std::slice::from_ref(&keep.id), true, true).unwrap();
    plan::purge(&store, pid, std::slice::from_ref(&gone.id), true, true).unwrap();
    plan::restore(&store, pid, std::slice::from_ref(&gone.id), true, true).unwrap();
    plan::update(
        &store,
        pid,
        &keep.id,
        UpdateRequest {
            title: Some("renamed".into()),
            ..Default::default()
        },
        None,
        true,
    )
    .unwrap();
    plan::import(&store, pid, dir.path(), &config, None, false, true).unwrap();
    plan::merge(
        &store,
        pid,
        &keep.id,
        std::slice::from_ref(&bee.id),
        DuePolicy::Keep,
        PriorityPolicy::Keep,
        true,
    )
    .unwrap();

    assert_eq!(combined(dir.path()), before, "dry-runs must not write");
}

// M6-43 supplement: render's count equals commit's real count for the three
// tools whose commit spans descendants (delete / purge / restore).
#[test]
fn render_count_matches_commit_count() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(db::connect(&dir.path().join("t.db")).unwrap());
    let pid = store
        .ensure_project(dir.path().to_str().unwrap(), None)
        .unwrap();
    // A parent with a child, for delete and purge.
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
            None,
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
    // A separate deleted parent with a deleted child, for restore.
    let gone = store
        .add_task(
            pid,
            "gone",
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
            "gone-child",
            None,
            None,
            None,
            None,
            None,
            &[],
            Some(&gone.id),
            None,
            None,
        )
        .unwrap();
    store.soft_delete_task(pid, &gone.id, true).unwrap();

    // delete: "N to delete" (rendered before commit) == commit's deleted count.
    let del_dry = plan::delete(&store, pid, std::slice::from_ref(&parent.id), true, true).unwrap();
    let del_text = plan::render(&del_dry);
    let del = plan::delete(&store, pid, std::slice::from_ref(&parent.id), true, false).unwrap();
    let del_n = match plan::commit(&store, &del).unwrap() {
        plan::CommitOutcome::Delete { deleted, .. } => deleted,
        other => panic!("unexpected {other:?}"),
    };
    assert_eq!(del_n, 2, "delete must count target + descendant");
    assert!(
        del_text.contains(&format!("{del_n} to delete")),
        "dry-run `{del_text}` vs commit {del_n}"
    );

    // restore: "N to restore" (rendered before commit) == restored count.
    let res_dry = plan::restore(&store, pid, std::slice::from_ref(&gone.id), true, true).unwrap();
    let res_text = plan::render(&res_dry);
    let res = plan::restore(&store, pid, std::slice::from_ref(&gone.id), true, false).unwrap();
    let res_n = match plan::commit(&store, &res).unwrap() {
        plan::CommitOutcome::Restore { restored } => restored,
        other => panic!("unexpected {other:?}"),
    };
    assert_eq!(res_n, 2, "restore must count target + descendant");
    assert!(
        res_text.contains(&format!("{res_n} to restore")),
        "dry-run `{res_text}` vs commit {res_n}"
    );

    // purge: "N task(s)" (rendered before commit) == purged count.
    let pur_dry = plan::purge(&store, pid, std::slice::from_ref(&parent.id), false, true).unwrap();
    let pur_text = plan::render(&pur_dry);
    let pur = plan::purge(&store, pid, std::slice::from_ref(&parent.id), false, false).unwrap();
    let pur_n = match plan::commit(&store, &pur).unwrap() {
        plan::CommitOutcome::Purge { purged } => purged,
        other => panic!("unexpected {other:?}"),
    };
    assert_eq!(pur_n, 2, "purge must count target + descendant");
    assert!(
        pur_text.contains(&format!("purge: {pur_n} task(s)")),
        "dry-run `{pur_text}` vs commit {pur_n}"
    );
}

// M6-42: `plan.rs` has no writer — no writes, no logging, no direct clock read.
// The one writer (`commit`) lives in `apply.rs`.
#[test]
fn plan_module_has_no_writer() {
    let src = include_str!("../src/plan.rs");
    assert!(!src.contains("log_event"), "plan.rs must not log");
    assert!(
        !src.contains("Utc::now"),
        "plan.rs must not read the clock directly"
    );
    // The writer is isolated in apply.rs, which is the only place that logs.
    let apply = include_str!("../src/apply.rs");
    assert!(
        apply.contains("log_event"),
        "apply.rs owns the activity log"
    );
    assert!(apply.contains("pub fn commit"), "commit lives in apply.rs");
}

// M6-45: no raw `!apply` remains; the MCP tools go through `resolve_dry_run`.
// Scan the module root and every server submodule (tools_task/query/admin/...).
#[test]
fn dry_run_is_resolved_centrally() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = vec![root.join("server.rs")];
    for entry in std::fs::read_dir(root.join("server")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
            files.push(path);
        }
    }
    files.sort();
    let mut server = String::new();
    for path in &files {
        server.push_str(&std::fs::read_to_string(path).unwrap());
        server.push('\n');
    }
    assert!(
        !server.contains("!apply"),
        "server must not derive dry-run from apply"
    );
    assert!(
        server.contains("resolve_dry_run"),
        "server modules must call resolve_dry_run"
    );
}

// Supplement: `import_comments(force=true)` actually creates the duplicate.
#[test]
fn import_force_apply_creates_duplicate() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.rs"), "// TODO: dup\n").unwrap();
    let store = Store::new(db::connect(&dir.path().join("t.db")).unwrap());
    let pid = store
        .ensure_project(dir.path().to_str().unwrap(), None)
        .unwrap();
    let config = Config::default();
    // first import (a.rs)
    let first = plan::import(&store, pid, dir.path(), &config, None, false, false).unwrap();
    plan::commit(&store, &first).unwrap();
    // a *different* file with the same title is a duplicate
    std::fs::write(dir.path().join("b.rs"), "// TODO: dup\n").unwrap();
    let forced = plan::import(&store, pid, dir.path(), &config, None, true, false).unwrap();
    let outcome = plan::commit(&store, &forced).unwrap();
    match outcome {
        plan::CommitOutcome::Import { added, .. } => assert!(added >= 1, "force must create"),
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(
        store.ready_tasks(pid, 10).unwrap().len(),
        2,
        "the forced duplicate must exist"
    );
}

// Supplement: the deferred marker is a pinned constant used by the hook.
#[test]
fn deferred_marker_is_stable() {
    assert_eq!(tsumugi::ops::DEFERRED_MARKER, "comments deferred");
    let block = tsumugi::hooks::hook_block(
        Path::new("/opt/bin/tsumugi"),
        Path::new("/tmp/x/todo.db"),
        true,
    );
    assert!(
        block.contains(tsumugi::ops::DEFERRED_MARKER),
        "the hook must grep for the marker"
    );
}
