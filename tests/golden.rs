// SPDX-License-Identifier: MIT OR Apache-2.0
//! M6-43: golden outputs for the eight plan-ified tools.
//!
//! Outputs are normalised (timestamps -> `<ts>`, project root -> `<root>`) so
//! they are stable. Update intentionally with `UPDATE_GOLDEN=1 cargo test
//! --test golden`, then review the diff.

use std::path::Path;

use regex::Regex;
use rusqlite::Connection;
use tsumugi::config::Config;
use tsumugi::db;
use tsumugi::plan::{self, Plan, UpdateRequest};
use tsumugi::store::{DuePolicy, PriorityPolicy, Store};

fn normalize(text: &str, root: &str) -> String {
    let ts = Regex::new(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z").unwrap();
    let text = ts.replace_all(text, "<ts>");
    text.replace(root, "<root>")
}

/// Deterministic fixture: fixed ids, fixed data.
fn fixture(dir: &Path) -> (Store, i64) {
    let store = Store::new(db::connect(&dir.join("t.db")).unwrap());
    let pid = store.ensure_project(dir.to_str().unwrap(), None).unwrap();
    store
        .import_task(pid, "1", "keep", "todo", None, None, None, "medium")
        .unwrap();
    store.add_tag(pid, "1", "a").unwrap();
    store
        .import_task(
            pid,
            "2",
            "bee",
            "todo",
            None,
            Some("2026-12-10"),
            None,
            "high",
        )
        .unwrap();
    store.add_tag(pid, "2", "a").unwrap();
    store.add_tag(pid, "2", "b").unwrap();
    store
        .attach_source_raw(pid, "2", "src/b.rs", Some(7), "TODO", "h2")
        .unwrap();
    store.add_note(pid, "2", "a note").unwrap();
    store
        .import_task(pid, "2.1", "child", "todo", Some("2"), None, None, "medium")
        .unwrap();
    store
        .import_task(pid, "3", "done-old", "done", None, None, None, "medium")
        .unwrap();
    store
        .import_task(pid, "4", "gone", "todo", None, None, None, "medium")
        .unwrap();
    store.add_note(pid, "4", "note on gone").unwrap();
    store
        .import_task(
            pid,
            "4.1",
            "child of gone",
            "todo",
            Some("4"),
            None,
            None,
            "medium",
        )
        .unwrap();
    store.soft_delete_task(pid, "4", true).unwrap();
    store
        .import_task(pid, "5", "old", "archived", None, None, None, "medium")
        .unwrap();
    std::fs::write(dir.join("a.rs"), "// TODO: alpha\n").unwrap();

    // Backdate the done task so `auto_archive` has a real target.
    Connection::open(dir.join("t.db"))
        .unwrap()
        .execute(
            "UPDATE tasks SET completed_at = '2020-01-01T00:00:00Z' WHERE id = '3'",
            [],
        )
        .unwrap();
    (store, pid)
}

fn build(tool: &str, store: &Store, pid: i64, dir: &Path, dry: bool) -> Plan {
    let config = Config::default();
    match tool {
        "auto_archive" => plan::auto_archive(store, pid, 14, dry).unwrap(),
        "sync_comments" => {
            plan::sync(store, pid, dir, &config, "HEAD", false, dry, None, true).unwrap()
        }
        "delete_task" => plan::delete(store, pid, &["2".to_string()], true, dry).unwrap(),
        "purge" => plan::purge(store, pid, &["4".to_string()], true, dry).unwrap(),
        "restore_task" => plan::restore(store, pid, &["4".to_string()], true, dry).unwrap(),
        "update_task" => plan::update(
            store,
            pid,
            "1",
            UpdateRequest {
                priority: Some("high".into()),
                ..Default::default()
            },
            None,
            dry,
        )
        .unwrap(),
        "import_comments" => plan::import(store, pid, dir, &config, None, false, dry).unwrap(),
        "merge_tasks" => plan::merge(
            store,
            pid,
            "1",
            &["2".to_string()],
            DuePolicy::Earliest,
            PriorityPolicy::Max,
            dry,
        )
        .unwrap(),
        other => panic!("unknown tool {other}"),
    }
}

const TOOLS: [&str; 8] = [
    "auto_archive",
    "sync_comments",
    "delete_task",
    "purge",
    "restore_task",
    "update_task",
    "import_comments",
    "merge_tasks",
];

fn golden_for(tool: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    let (store, pid) = fixture(dir.path());
    let root = dir.path().to_string_lossy().to_string();

    let dry_plan = build(tool, &store, pid, dir.path(), true);
    let dry = normalize(&plan::render(&dry_plan), &root);

    // Fresh fixture for the apply run so it starts from the same state.
    let dir2 = tempfile::tempdir().unwrap();
    let (store2, pid2) = fixture(dir2.path());
    let root2 = dir2.path().to_string_lossy().to_string();
    let apply_plan = build(tool, &store2, pid2, dir2.path(), false);
    let outcome = plan::commit(&store2, &apply_plan).unwrap();
    let apply = normalize(&plan::summary(&apply_plan, &outcome), &root2);

    format!("== {tool} dry-run ==\n{dry}\n== {tool} apply ==\n{apply}\n")
}

#[test]
fn golden_outputs_match() {
    let update = std::env::var("UPDATE_GOLDEN").is_ok();
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/golden");
    std::fs::create_dir_all(&base).unwrap();

    for tool in TOOLS {
        let actual = golden_for(tool);
        let path = base.join(format!("{tool}.txt"));
        if update || !path.exists() {
            std::fs::write(&path, &actual).unwrap();
            continue;
        }
        let expected = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            normalize(&actual, ""),
            normalize(&expected, ""),
            "golden mismatch for {tool}; run UPDATE_GOLDEN=1 to refresh"
        );
    }
}
