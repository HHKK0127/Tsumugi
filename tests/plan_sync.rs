// SPDX-License-Identifier: MIT OR Apache-2.0
//! M6-12..M6-17: `sync_comments` as a plan, and its dry-run behaviour.

use std::path::Path;
use std::process::Command;

use rusqlite::Connection;
use tsumugi::config::Config;
use tsumugi::db;
use tsumugi::plan::{self, CommentAction, Plan};
use tsumugi::store::Store;

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("git must be installed");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn repo(dir: &Path) {
    git(dir, &["init", "-q"]);
    git(dir, &["config", "user.email", "t@example.com"]);
    git(dir, &["config", "user.name", "t"]);
    std::fs::write(dir.join("README"), "hi\n").unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-qm", "init"]);
}

fn store_in(dir: &Path) -> (Store, i64) {
    let store = Store::new(db::connect(&dir.join("t.db")).unwrap());
    let pid = store.ensure_project(dir.to_str().unwrap(), None).unwrap();
    (store, pid)
}

// M6-16: a git failure must be an error, never an empty plan.
#[test]
fn sync_errors_when_git_diff_fails() {
    let dir = tempfile::tempdir().unwrap(); // not a git repository
    let (store, pid) = store_in(dir.path());
    let config = Config::default();
    let result = plan::sync(
        &store,
        pid,
        dir.path(),
        &config,
        "staged",
        true,
        true,
        None,
        false,
    );
    assert!(result.is_err(), "git failure must surface as Err");
}

// M6-17 + M6-12: dry-run shows the rename and the comment breakdown.
#[test]
fn sync_dry_run_shows_rename_and_breakdown() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    repo(root);
    std::fs::write(root.join("a.rs"), "// TODO: keep\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "a"]);
    git(root, &["mv", "a.rs", "b.rs"]);
    std::fs::write(root.join("c.rs"), "// TODO: brand new\n").unwrap();
    git(root, &["add", "."]);

    let (store, pid) = store_in(root);
    let config = Config::default();
    let plan = plan::sync(
        &store, pid, root, &config, "staged", true, true, None, false,
    )
    .unwrap();
    let text = plan::render(&plan);
    assert!(text.starts_with("dry-run"), "{text}");
    assert!(text.contains("rename: a.rs -> b.rs"), "{text}");
    assert!(text.contains("added="), "{text}");
}

// M6-13: `paths` limits which comments are planned.
#[test]
fn sync_dry_run_respects_paths() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    repo(root);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/in.rs"), "// TODO: inside\n").unwrap();
    std::fs::write(root.join("out.rs"), "// TODO: outside\n").unwrap();
    git(root, &["add", "."]);

    let (store, pid) = store_in(root);
    let config = Config::default();
    let paths = vec!["src/".to_string()];
    let plan = plan::sync(
        &store,
        pid,
        root,
        &config,
        "staged",
        true,
        true,
        Some(&paths),
        false,
    )
    .unwrap();
    match &plan {
        Plan::Sync(sync) => {
            let new: Vec<&str> = sync
                .comments
                .iter()
                .filter(|c| matches!(c.action, CommentAction::New))
                .map(|c| c.path.as_str())
                .collect();
            assert_eq!(new, vec!["src/in.rs"], "only in-scope comments");
        }
        other => panic!("unexpected {other:?}"),
    }
}

// M6-14: the 200 cap applies to `New` only; `removed` is fully processed.
#[test]
fn sync_caps_new_but_not_removed() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    repo(root);
    // A tracked comment that the staged diff will delete.
    std::fs::write(root.join("old.rs"), "// TODO: gone\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "old"]);

    let (store, pid) = store_in(root);
    store
        .add_comment_task(pid, "old.rs", 1, "TODO", "gone")
        .unwrap();

    // Stage the deletion plus 250 brand-new comments.
    std::fs::write(root.join("old.rs"), "\n").unwrap();
    let big: String = (0..250).map(|i| format!("// TODO: item {i}\n")).collect();
    std::fs::write(root.join("big.rs"), big).unwrap();
    git(root, &["add", "."]);

    let config = Config::default();
    let plan = plan::sync(
        &store, pid, root, &config, "staged", true, true, None, false,
    )
    .unwrap();
    match &plan {
        Plan::Sync(sync) => {
            let new = sync
                .comments
                .iter()
                .filter(|c| matches!(c.action, CommentAction::New))
                .count();
            assert_eq!(new, 200, "New is capped at 200");
            assert_eq!(sync.truncated, 50, "overflow is reported");
            assert_eq!(sync.missing.len(), 1, "removed is not capped");
        }
        other => panic!("unexpected {other:?}"),
    }
}

// M6-15: a reappearing comment clears `missing_since` through plan + commit.
#[test]
fn sync_clears_missing_on_revival() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    repo(root);

    let (store, pid) = store_in(root);
    store
        .add_comment_task(pid, "f.rs", 1, "TODO", "revive me")
        .unwrap();
    let hash = tsumugi::store::comment_hash("f.rs", "revive me");
    store.mark_source_missing(pid, "f.rs", &hash).unwrap();

    // The comment appears (staged) again.
    std::fs::write(root.join("f.rs"), "// TODO: revive me\n").unwrap();
    git(root, &["add", "."]);

    let config = Config::default();
    let plan = plan::sync(
        &store, pid, root, &config, "staged", true, false, None, false,
    )
    .unwrap();
    match &plan {
        Plan::Sync(sync) => assert!(
            sync.cleared.contains(&("f.rs".to_string(), hash.clone())),
            "plan must record the revival: {:?}",
            sync.cleared
        ),
        other => panic!("unexpected {other:?}"),
    }

    plan::commit(&store, &plan).unwrap();
    let missing: Option<String> = Connection::open(root.join("t.db"))
        .unwrap()
        .query_row(
            "SELECT missing_since FROM task_sources WHERE file = 'f.rs'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(missing.is_none(), "missing_since must be cleared by commit");
}

// M6-18 + M6-19: truncation warns, and `sync --full` picks up the rest.
#[test]
fn truncated_sync_warns_then_full_completes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    repo(root);
    let big: String = (0..10).map(|i| format!("// TODO: item {i}\n")).collect();
    std::fs::write(root.join("big.rs"), big).unwrap();
    git(root, &["add", "."]);

    let (store, pid) = store_in(root);
    let config = Config {
        sync_max_new: 5,
        ..Config::default()
    };

    let applied = tsumugi::ops::sync(
        &store, pid, root, &config, "staged", true, false, None, false,
    )
    .unwrap();
    assert!(applied.contains("comments deferred"), "{applied}");
    assert_eq!(store.ready_tasks(pid, 100).unwrap().len(), 5);

    // Advance the base and complete with a full scan.
    git(root, &["commit", "-qm", "big"]);
    let full =
        tsumugi::ops::sync(&store, pid, root, &config, "HEAD", true, false, None, true).unwrap();
    assert!(!full.contains("<..."), "{full}");
    assert_eq!(
        store.ready_tasks(pid, 100).unwrap().len(),
        10,
        "the deferred 5 must be picked up by sync --full"
    );
}

// M6-20: a no-op sync writes no activity row.
#[test]
fn noop_sync_writes_no_activity() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    repo(root);
    let (store, pid) = store_in(root);
    let config = Config::default();
    // Nothing staged, so the plan is empty.
    let out = tsumugi::ops::sync(
        &store, pid, root, &config, "staged", true, false, None, false,
    )
    .unwrap();
    let _ = out;
    let sync_rows = store
        .activity(pid, None, None, 100)
        .unwrap()
        .iter()
        .filter(|r| r.action == "sync")
        .count();
    assert_eq!(sync_rows, 0, "an empty sync must not log");
}

// M6-21: the dry-run listing is capped with a "... and n more" tail.
#[test]
fn dry_run_listing_is_capped() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    repo(root);
    let big: String = (0..60).map(|i| format!("// TODO: item {i}\n")).collect();
    std::fs::write(root.join("big.rs"), big).unwrap();
    git(root, &["add", "."]);

    let (store, pid) = store_in(root);
    let config = Config {
        sync_max_new: 100,
        ..Config::default()
    };
    let text = tsumugi::ops::sync(
        &store, pid, root, &config, "staged", true, true, None, false,
    )
    .unwrap();
    assert!(text.contains("... and 10 more"), "{text}");
}

// M6-22: dry-run and apply report the same summary keys.
#[test]
fn dry_run_and_apply_share_keys() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    repo(root);
    std::fs::write(root.join("x.rs"), "// TODO: one\n").unwrap();
    git(root, &["add", "."]);

    let (store, pid) = store_in(root);
    let config = Config::default();
    let dry = tsumugi::ops::sync(
        &store, pid, root, &config, "staged", true, true, None, false,
    )
    .unwrap();
    let applied = tsumugi::ops::sync(
        &store, pid, root, &config, "staged", true, false, None, false,
    )
    .unwrap();
    for key in [
        "added=",
        "skipped_duplicate=",
        "skipped_tracked=",
        "removed=",
        "stale=",
        "truncated=",
    ] {
        assert!(dry.contains(key), "dry-run missing {key}: {dry}");
        assert!(applied.contains(key), "apply missing {key}: {applied}");
    }
}
