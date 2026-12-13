// SPDX-License-Identifier: MIT OR Apache-2.0
//! `list --ready` / `--tag`: the filter is part of the etag.

use std::path::{Path, PathBuf};
use std::process::Command;

use tsumugi::db;
use tsumugi::models::Status;
use tsumugi::plan::{self, UpdateRequest};
use tsumugi::store::Store;

fn setup() -> (tempfile::TempDir, String, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_str().unwrap().to_string();
    let db = dir.path().join("t.db");
    (dir, root, db)
}

fn add(store: &Store, pid: i64, title: &str, tags: &[&str]) -> String {
    let tags: Vec<String> = tags.iter().map(|t| t.to_string()).collect();
    store
        .add_task(
            pid, title, None, None, None, None, None, &tags, None, None, None,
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

fn defer(store: &Store, pid: i64, id: &str, until: Option<&str>) {
    let plan = plan::update(
        store,
        pid,
        id,
        UpdateRequest {
            defer_until: Some(until.map(str::to_string)),
            ..Default::default()
        },
        None,
        false,
    )
    .unwrap();
    plan::commit(store, &plan).unwrap();
}

fn run(root: &str, db: &Path, args: &[&str]) -> (serde_json::Value, i32) {
    let mut full = vec!["--root", root, "list"];
    full.extend_from_slice(args);
    let out = Command::new(env!("CARGO_BIN_EXE_tsumugi"))
        .env("TSUMUGI_DB", db)
        .args(&full)
        .output()
        .unwrap();
    (
        serde_json::from_str(String::from_utf8_lossy(&out.stdout).trim())
            .unwrap_or(serde_json::Value::Null),
        out.status.code().unwrap_or(-1),
    )
}

fn ids(v: &serde_json::Value) -> Vec<String> {
    v["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap().to_string())
        .collect()
}

// `--ready` drops blocked and deferred tasks (the ready set).
#[test]
fn ready_excludes_blocked_and_deferred() {
    let (_dir, root, db) = setup();
    let ready;
    let blocked;
    let deferred;
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        let blocker = add(&store, pid, "blocker", &[]);
        ready = add(&store, pid, "ready one", &[]);
        blocked = add(&store, pid, "blocked one", &[]);
        deferred = add(&store, pid, "deferred one", &[]);
        store.add_blockers(pid, &blocked, &[blocker]).unwrap();
        defer(&store, pid, &deferred, Some("2999-01-01T00:00:00Z"));
    }

    let (v, code) = run(&root, &db, &["--ready"]);
    assert_eq!(code, 0);
    let listed = ids(&v);
    assert!(listed.contains(&ready), "ready task must be listed: {v}");
    assert!(
        !listed.contains(&blocked),
        "a blocked task is not ready: {v}"
    );
    assert!(
        !listed.contains(&deferred),
        "a deferred task is not ready: {v}"
    );
}

// Multiple `--tag` flags are ANDed (exact match, not a substring).
#[test]
fn tag_filters_are_anded_and_exact() {
    let (_dir, root, db) = setup();
    let both;
    let only_a;
    let substring;
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        both = add(&store, pid, "has both", &["a", "b"]);
        only_a = add(&store, pid, "only a", &["a"]);
        substring = add(&store, pid, "substring", &["ab"]);
    }

    let (v, code) = run(&root, &db, &["--tag", "a", "--tag", "b"]);
    assert_eq!(code, 0);
    let listed = ids(&v);
    assert_eq!(listed, vec![both.clone()], "{v}");
    assert!(!listed.contains(&only_a), "{v}");
    // "ab" must not match `--tag a` (exact match, not a prefix/substring).
    assert!(!listed.contains(&substring), "{v}");

    let (va, _) = run(&root, &db, &["--tag", "a"]);
    let listed_a = ids(&va);
    assert!(listed_a.contains(&both) && listed_a.contains(&only_a));
    assert!(!listed_a.contains(&substring), "exact match only: {va}");

    // A leading `#` is normalised away, like the writers do.
    let (vh, _) = run(&root, &db, &["--tag", "#a"]);
    assert_eq!(ids(&vh), listed_a, "`#a` must equal `a`");
}

// `--ready` and `--tag` combine.
#[test]
fn ready_and_tag_combine() {
    let (_dir, root, db) = setup();
    let want;
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        want = add(&store, pid, "ready tagged", &["x"]);
        // The blocker is itself ready, so keep it untagged to isolate the tag
        // filter from the ready filter.
        let blocker = add(&store, pid, "blocker", &[]);
        let blocked = add(&store, pid, "blocked tagged", &["x"]);
        store.add_blockers(pid, &blocked, &[blocker]).unwrap();
        add(&store, pid, "ready untagged", &[]);
    }

    let (v, code) = run(&root, &db, &["--ready", "--tag", "x"]);
    assert_eq!(code, 0);
    assert_eq!(ids(&v), vec![want], "{v}");
}

// The two implementations of "ready" must agree: `ready` (`ready_sql`, with its
// index-optimized defer UNION ALL) and `list --ready` (`ready_guards` +
// `ready_defer_guard`). This fixture exercises every branch: a plain ready
// task, an open blocker, an own defer, an inherited (ancestor) defer, a manual
// block (inherited by a child), and non-todo statuses. If someone edits only
// one side, this fails.
#[test]
fn ready_and_list_ready_agree() {
    let (_dir, root, db) = setup();
    let store = Store::new(db::connect(&db).unwrap());
    let pid = store.ensure_project(&root, None).unwrap();

    let ready = add(&store, pid, "plain ready", &[]);
    let blocker = add(&store, pid, "blocker", &[]);
    let blocked = add(&store, pid, "blocked", &[]);
    store
        .add_blockers(pid, &blocked, std::slice::from_ref(&blocker))
        .unwrap();
    let deferred = add(&store, pid, "own defer", &[]);
    defer(&store, pid, &deferred, Some("2999-01-01T00:00:00Z"));

    // A child of a deferred parent inherits the defer.
    let parent_deferred = add(&store, pid, "deferred parent", &[]);
    defer(&store, pid, &parent_deferred, Some("2999-01-01T00:00:00Z"));
    add_child(&store, pid, "child of deferred", &parent_deferred);

    // A child of a manually-blocked parent inherits the block.
    let manual_parent = add(&store, pid, "manual parent", &[]);
    store
        .set_status(pid, &manual_parent, Status::Blocked, false)
        .unwrap();
    add_child(&store, pid, "child of manual", &manual_parent);

    let in_progress = add(&store, pid, "in progress", &[]);
    store
        .set_status(pid, &in_progress, Status::InProgress, false)
        .unwrap();

    let now = tsumugi::models::now_iso();
    let mut ready_ids: Vec<String> = store
        .ready_rows_at(pid, 10_000, false, true, &now)
        .unwrap()
        .into_iter()
        .map(|row| row.task.id)
        .collect();
    // The CLI's `list --ready` uses the default statuses (todo, in_progress);
    // the ready guard narrows it to todo.
    let mut listed_ids: Vec<String> = store
        .list_rows(
            pid,
            &["todo".to_string(), "in_progress".to_string()],
            &now,
            true,
            &[],
        )
        .unwrap()
        .into_iter()
        .map(|row| row.id)
        .collect();
    ready_ids.sort();
    listed_ids.sort();
    assert_eq!(
        ready_ids, listed_ids,
        "`ready` and `list --ready` must return the same ids"
    );
    // Only the two plain todos are ready (the blocker itself is unblocked).
    let mut expected = vec![ready, blocker];
    expected.sort();
    assert_eq!(ready_ids, expected, "only the plain tasks are ready");
}

// The filter is part of the etag: a different filter has a different etag, and
// `--etag` with the matching value returns `{"unchanged":true}`.
#[test]
fn filter_is_part_of_the_etag() {
    let (_dir, root, db) = setup();
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        add(&store, pid, "tagged", &["x"]);
        add(&store, pid, "untagged", &[]);
    }

    let (all, _) = run(&root, &db, &[]);
    let (tagged, _) = run(&root, &db, &["--tag", "x"]);
    let (ready, _) = run(&root, &db, &["--ready"]);
    let etag_all = all["etag"].as_str().unwrap();
    let etag_tagged = tagged["etag"].as_str().unwrap();
    let etag_ready = ready["etag"].as_str().unwrap();
    assert_ne!(etag_all, etag_tagged, "a tag filter must change the etag");
    assert_ne!(etag_all, etag_ready, "`--ready` must change the etag");

    // The matching etag short-circuits.
    let (unchanged, code) = run(&root, &db, &["--tag", "x", "--etag", etag_tagged]);
    assert_eq!(code, 0);
    assert_eq!(unchanged["unchanged"], true, "{unchanged}");
    // A stale etag does not.
    let (changed, _) = run(&root, &db, &["--tag", "x", "--etag", etag_all]);
    assert!(changed.get("unchanged").is_none(), "{changed}");
}
