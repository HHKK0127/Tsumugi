// SPDX-License-Identifier: MIT OR Apache-2.0
//! `list --ready` / `--tag`: the filter is part of the etag.

use std::path::{Path, PathBuf};
use std::process::Command;

use tsumugi::db;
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

fn defer(store: &Store, pid: i64, id: &str, until: Option<&str>) {
    let plan = plan::update(
        store,
        pid,
        id,
        UpdateRequest {
            defer_until: Some(until.map(str::to_string)),
            ..Default::default()
        },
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
