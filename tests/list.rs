// SPDX-License-Identifier: MIT OR Apache-2.0
//! `list`: a read-only JSON snapshot with an effective `blocked` flag and a
//! deterministic etag.

use std::path::{Path, PathBuf};
use std::process::Command;

use tsumugi::db;
use tsumugi::store::Store;

fn add(store: &Store, pid: i64, title: &str, parent: Option<&str>) -> String {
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
            parent,
            None,
            None,
        )
        .unwrap()
        .id
}

fn setup() -> (tempfile::TempDir, String, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_str().unwrap().to_string();
    let db = dir.path().join("t.db");
    (dir, root, db)
}

fn run(root: &str, db: &Path, args: &[&str]) -> (serde_json::Value, i32) {
    let (stdout, code) = run_raw(root, db, args);
    let value = serde_json::from_str(stdout.trim()).unwrap_or(serde_json::Value::Null);
    (value, code)
}

fn run_raw(root: &str, db: &Path, args: &[&str]) -> (String, i32) {
    let mut full = vec!["--root", root, "list"];
    full.extend_from_slice(args);
    let out = Command::new(env!("CARGO_BIN_EXE_tsumugi"))
        .env("TSUMUGI_DB", db)
        .args(&full)
        .output()
        .unwrap();
    (
        String::from_utf8_lossy(&out.stdout).to_string(),
        out.status.code().unwrap_or(-1),
    )
}

fn find<'a>(v: &'a serde_json::Value, id: &str) -> &'a serde_json::Value {
    v["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == id)
        .unwrap_or_else(|| panic!("task {id} not in {v}"))
}

#[test]
fn default_lists_open_only() {
    let (_dir, root, db) = setup();
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        add(&store, pid, "open one", None);
        let done = add(&store, pid, "done one", None);
        store.complete_task(pid, &done, false, None).unwrap();
    }
    let (v, code) = run(&root, &db, &[]);
    assert_eq!(code, 0);
    assert_eq!(v["total"], 1, "{v}");
    assert_eq!(v["tasks"][0]["status"], "todo");
}

#[test]
fn all_lists_every_status() {
    let (_dir, root, db) = setup();
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        add(&store, pid, "open one", None);
        let done = add(&store, pid, "done one", None);
        store.complete_task(pid, &done, false, None).unwrap();
    }
    let (v, _) = run(&root, &db, &["--all"]);
    assert_eq!(v["total"], 2, "{v}");
}

#[test]
fn status_filter_and_invalid_status() {
    let (_dir, root, db) = setup();
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        add(&store, pid, "open one", None);
        let done = add(&store, pid, "done one", None);
        store.complete_task(pid, &done, false, None).unwrap();
    }
    let (v, _) = run(&root, &db, &["--status", "done"]);
    assert_eq!(v["total"], 1, "{v}");
    assert_eq!(v["tasks"][0]["status"], "done");

    let (_, code) = run(&root, &db, &["--status", "nope"]);
    assert_eq!(code, 2, "an unknown status must fail");
}

// `blocked` is effective: a child inherits its parent's blocker.
#[test]
fn blocked_reflects_ancestor_inheritance() {
    let (_dir, root, db) = setup();
    let ids;
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        let blocker = add(&store, pid, "the blocker", None);
        let parent = add(&store, pid, "the parent", None);
        let child = add(&store, pid, "the child", Some(&parent));
        store
            .add_blockers(pid, &parent, std::slice::from_ref(&blocker))
            .unwrap();
        ids = (blocker, parent, child);
    }
    let (v, _) = run(&root, &db, &["--all"]);
    assert_eq!(find(&v, &ids.1)["blocked"], true, "the parent is blocked");
    assert_eq!(
        find(&v, &ids.2)["blocked"],
        true,
        "the child inherits the parent's blocker"
    );
    assert_eq!(
        find(&v, &ids.0)["blocked"],
        false,
        "the blocker itself is free"
    );
}

#[test]
fn etag_is_stable_and_detects_change() {
    let (_dir, root, db) = setup();
    let pid;
    {
        let store = Store::new(db::connect(&db).unwrap());
        pid = store.ensure_project(&root, None).unwrap();
        add(&store, pid, "open one", None);
    }
    let (v1, _) = run(&root, &db, &[]);
    let e1 = v1["etag"].as_str().unwrap().to_string();

    // Two separate processes, same state -> the same etag.
    let (v2, _) = run(&root, &db, &[]);
    assert_eq!(e1, v2["etag"].as_str().unwrap());

    // Passing the etag back short-circuits to `unchanged`.
    let (u, code) = run(&root, &db, &["--etag", &e1]);
    assert_eq!(code, 0);
    assert_eq!(u["unchanged"], true, "{u}");

    // A state change moves the etag.
    {
        let store = Store::new(db::connect(&db).unwrap());
        add(&store, pid, "a new open task", None);
    }
    let (v3, _) = run(&root, &db, &[]);
    assert_ne!(e1, v3["etag"].as_str().unwrap());
}

#[test]
fn max_title_truncates() {
    let (_dir, root, db) = setup();
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        add(&store, pid, "a fairly long task title for truncation", None);
    }
    let (v, _) = run(&root, &db, &["--max-title", "10"]);
    let title = v["tasks"][0]["title"].as_str().unwrap();
    assert_eq!(title.chars().count(), 10, "{v}");
    assert!(title.ends_with('…'), "a cut title must end with …: {title}");
    assert_eq!(v["tasks"][0]["title_truncated"], true, "{v}");

    // 0 = unlimited, and a title that fits is never flagged.
    let (v0, _) = run(&root, &db, &["--max-title", "0"]);
    assert!(v0["tasks"][0]["title"].as_str().unwrap().chars().count() > 10);
    assert!(v0["tasks"][0].get("title_truncated").is_none(), "{v0}");

    let (vf, _) = run(&root, &db, &["--max-title", "999"]);
    assert!(vf["tasks"][0].get("title_truncated").is_none(), "{vf}");
}

#[test]
fn source_ref_from_the_first_note() {
    let (_dir, root, db) = setup();
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        let t = add(&store, pid, "imported task", None);
        store.add_note(pid, &t, "ai-todo:#192\n\nbody").unwrap();
    }
    let (v, _) = run(&root, &db, &["--with-source-ref"]);
    assert_eq!(v["tasks"][0]["source_ref"], "ai-todo:#192", "{v}");

    // Off by default.
    let (v2, _) = run(&root, &db, &[]);
    assert!(v2["tasks"][0].get("source_ref").is_none(), "{v2}");
}

#[test]
fn plain_format_is_one_line_per_task() {
    let (_dir, root, db) = setup();
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        add(&store, pid, "first task", None);
        add(&store, pid, "second task", None);
    }
    let (out, code) = run_raw(&root, &db, &["--format", "plain"]);
    assert_eq!(code, 0);
    let lines: Vec<&str> = out.lines().filter(|l| !l.is_empty()).collect();
    assert_eq!(lines.len(), 2, "{out}");
    for line in &lines {
        let cols: Vec<&str> = line.split('\t').collect();
        assert_eq!(cols.len(), 5, "{line}");
        assert!(cols[0].starts_with('#'), "{line}");
        assert_eq!(cols[1], "todo", "{line}");
        // The raw id is the last column, so `awk -F'\t' '{print $NF}'` works.
        assert_eq!(tsumugi::id::display_id(cols[4]), cols[0], "{line}");
    }

    let (_, bad) = run_raw(&root, &db, &["--format", "xml"]);
    assert_ne!(bad, 0, "an unknown format must fail");
}

#[test]
fn list_query_plan_uses_an_index_for_tasks() {
    let (_dir, _root, db) = setup();
    let store = Store::new(db::connect(&db).unwrap());
    let pid = store.ensure_project("/p", None).unwrap();
    let plan = store
        .list_query_plan(
            pid,
            &["todo".to_string(), "in_progress".to_string()],
            "2026-01-01T00:00:00Z",
            false,
            &[],
        )
        .unwrap();
    let joined = plan.join("\n");
    assert!(
        joined.contains("USING INDEX") || joined.contains("USING COVERING INDEX"),
        "{joined}"
    );
    assert!(
        !plan.iter().any(|l| l.trim() == "SCAN tasks"),
        "tasks must not be full-scanned: {joined}"
    );
}

// `list` exposes bare ids (no `t#`), so a consumer can spell them `t#<id>`
// anywhere an id is accepted and round-trip through `show`.
#[test]
fn ids_are_bare_so_t_hash_round_trips() {
    let (_dir, root, db) = setup();
    let id;
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        id = add(&store, pid, "round trip", None);
    }
    let (v, code) = run(&root, &db, &["--all"]);
    assert_eq!(code, 0);
    let row_id = find(&v, &id)["id"].as_str().unwrap();
    assert_eq!(row_id, id);
    assert!(!row_id.contains('#'));

    let out = Command::new(env!("CARGO_BIN_EXE_tsumugi"))
        .env("TSUMUGI_DB", &db)
        .args(["--root", &root, "show", &format!("t#{row_id}")])
        .output()
        .unwrap();
    assert!(out.status.success(), "show t#<id> must succeed");
    let shown: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(shown["id"], id);
}

// `--format table` prints the ID / status / priority / blocked / title columns,
// with `*` marking a blocked row.
#[test]
fn table_format_has_columns_and_a_blocked_marker() {
    let (_dir, root, db) = setup();
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        let blocker = add(&store, pid, "blocker", None);
        let blocked = add(&store, pid, "blocked task", None);
        store
            .update_task(
                pid,
                &blocked,
                tsumugi::store::TaskUpdate {
                    blockers_add: vec![blocker],
                    ..Default::default()
                },
                None,
            )
            .unwrap();
    }
    let (out, code) = run_raw(&root, &db, &["--all", "--format", "table"]);
    assert_eq!(code, 0, "{out}");
    let lines: Vec<&str> = out.lines().filter(|l| !l.is_empty()).collect();
    let header = lines[0];
    for name in ["ID", "status", "priority", "blocked", "title"] {
        assert!(header.contains(name), "header missing {name}: {out}");
    }
    assert!(lines[1].starts_with("---"), "separator row: {out}");
    let blocked_row = lines
        .iter()
        .find(|l| l.contains("#002"))
        .unwrap_or_else(|| panic!("{out}"));
    assert!(blocked_row.contains('*'), "blocked marker: {out}");
}

// `next` prints the single most urgent ready task, and exits 1 with no line
// when there is none.
#[test]
fn next_prints_the_most_urgent_ready_task() {
    let (_dir, root, db) = setup();
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        add(&store, pid, "low", None);
        store
            .add_task(
                pid,
                "urgent",
                None,
                None,
                Some("urgent"),
                None,
                None,
                &[],
                None,
                None,
                None,
            )
            .unwrap();
    }
    let next = |root: &str, db: &Path| {
        let out = Command::new(env!("CARGO_BIN_EXE_tsumugi"))
            .env("TSUMUGI_DB", db)
            .args(["--root", root, "next"])
            .output()
            .unwrap();
        (
            String::from_utf8_lossy(&out.stdout).to_string(),
            out.status.code().unwrap_or(-1),
        )
    };
    let (out, code) = next(&root, &db);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("urgent"), "{out}");

    // Empty project: no line, exit 1.
    let (_dir2, root2, db2) = setup();
    let (out, code) = next(&root2, &db2);
    assert_eq!(code, 1, "{out}");
    assert!(out.trim().is_empty(), "{out}");
}

// `list --view` runs a saved view; an unknown name is NOT_FOUND.
#[test]
fn list_view_runs_a_saved_view() {
    let (_dir, root, db) = setup();
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        add(&store, pid, "low", None);
        store
            .add_task(
                pid,
                "urgent",
                None,
                None,
                Some("urgent"),
                None,
                None,
                &[],
                None,
                None,
                None,
            )
            .unwrap();
        store.view_save(pid, "hi", "priority:urgent").unwrap();
    }
    let (out, code) = run_raw(&root, &db, &["--view", "hi", "--format", "plain"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("urgent"), "{out}");
    assert!(!out.contains("low"), "{out}");

    let (_out, code) = run_raw(&root, &db, &["--view", "nope"]);
    assert_eq!(code, 2, "an unknown view name must fail");
}

// `plain` carries a `flags` column: `B` blocked, `D` deferred, `BD` both.
#[test]
fn plain_flags_mark_blocked_and_deferred() {
    let (_dir, root, db) = setup();
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        add(&store, pid, "normal", None);
        let blocker = add(&store, pid, "blocker", None);
        let blocked = add(&store, pid, "blocked", None);
        let deferred = add(&store, pid, "deferred", None);
        let both = add(&store, pid, "both", None);
        let defer = || tsumugi::store::TaskUpdate {
            defer_until: Some(Some("2030-01-01T00:00:00Z".to_string())),
            ..Default::default()
        };
        store
            .update_task(
                pid,
                &blocked,
                tsumugi::store::TaskUpdate {
                    blockers_add: vec![blocker.clone()],
                    ..Default::default()
                },
                None,
            )
            .unwrap();
        store.update_task(pid, &deferred, defer(), None).unwrap();
        store
            .update_task(
                pid,
                &both,
                tsumugi::store::TaskUpdate {
                    blockers_add: vec![blocker],
                    ..defer()
                },
                None,
            )
            .unwrap();
    }
    let (out, code) = run_raw(&root, &db, &["--all", "--format", "plain"]);
    assert_eq!(code, 0, "{out}");
    let flags = |title: &str| -> String {
        let line = out
            .lines()
            .find(|l| l.split('\t').nth(3) == Some(title))
            .unwrap_or_else(|| panic!("{title} not in {out}"));
        line.split('\t').nth(2).unwrap().to_string()
    };
    assert_eq!(flags("normal"), "", "{out}");
    assert_eq!(flags("blocked"), "B", "{out}");
    assert_eq!(flags("deferred"), "D", "{out}");
    assert_eq!(flags("both"), "BD", "{out}");
}

#[test]
fn assignee_is_in_the_json_snapshot_and_etag() {
    let (_dir, root, db) = setup();
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        store
            .add_task(
                pid,
                "assigned task",
                None,
                None,
                None,
                None,
                Some("lane:re"),
                &[],
                None,
                None,
                None,
            )
            .unwrap();
    }
    let (v1, code) = run(&root, &db, &[]);
    assert_eq!(code, 0, "{v1}");
    assert_eq!(v1["tasks"][0]["assignee"], "lane:re", "{v1}");
    let etag1 = v1["etag"].as_str().unwrap().to_string();

    rusqlite::Connection::open(&db)
        .unwrap()
        .execute("UPDATE tasks SET assignee = 'lane:ai' WHERE id = '1'", [])
        .unwrap();
    let (v2, code) = run(&root, &db, &[]);
    assert_eq!(code, 0, "{v2}");
    assert_eq!(v2["tasks"][0]["assignee"], "lane:ai", "{v2}");
    assert_ne!(
        etag1,
        v2["etag"].as_str().unwrap(),
        "assignee must move the etag"
    );
}
