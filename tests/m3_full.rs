// SPDX-License-Identifier: MIT OR Apache-2.0
//! M3: `sync --full` as a plan (scan all, cap only new, scope by paths).

use std::path::Path;

use rusqlite::Connection;
use tsumugi::config::Config;
use tsumugi::db;
use tsumugi::plan::{self, Plan};
use tsumugi::store::Store;

fn setup() -> (Store, tempfile::TempDir, i64) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(db::connect(&dir.path().join("t.db")).unwrap());
    let pid = store
        .ensure_project(dir.path().to_str().unwrap(), None)
        .unwrap();
    (store, dir, pid)
}

fn combined(dir: &Path) -> Vec<u8> {
    let path = dir.join("t.db");
    let mut bytes = std::fs::read(&path).unwrap();
    if let Ok(wal) = std::fs::read(format!("{}-wal", path.display())) {
        bytes.extend_from_slice(&wal);
    }
    bytes
}

#[allow(clippy::too_many_arguments)]
fn sync_plan(
    store: &Store,
    pid: i64,
    root: &Path,
    config: &Config,
    from: &str,
    from_explicit: bool,
    dry: bool,
    paths: Option<&[String]>,
) -> Plan {
    plan::sync(
        store,
        pid,
        root,
        config,
        from,
        from_explicit,
        dry,
        paths,
        true,
    )
    .unwrap()
}

// M3-1: `--full --paths src/` leaves out-of-scope `missing_since` untouched.
#[test]
fn full_scoped_paths_do_not_touch_out_of_scope_missing() {
    let (store, dir, pid) = setup();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/a.rs"), "// TODO: a\n").unwrap();
    // Two tracked sources; only `src/a.rs` is inside the scope.
    store
        .add_comment_task(pid, "src/a.rs", 1, "TODO", "a")
        .unwrap();
    store
        .add_comment_task(pid, "other/b.rs", 1, "TODO", "b")
        .unwrap();

    let config = Config::default();
    let scope = vec!["src/".to_string()];
    let plan = sync_plan(
        &store,
        pid,
        dir.path(),
        &config,
        "HEAD",
        false,
        false,
        Some(&scope),
    );
    plan::commit(&store, &plan).unwrap();

    let conn = Connection::open(dir.path().join("t.db")).unwrap();
    let other: Option<String> = conn
        .query_row(
            "SELECT missing_since FROM task_sources WHERE file = 'other/b.rs'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let src: Option<String> = conn
        .query_row(
            "SELECT missing_since FROM task_sources WHERE file = 'src/a.rs'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(other.is_none(), "out-of-scope source must be untouched");
    assert!(
        src.is_none(),
        "in-scope source that was seen is not missing"
    );
}

// M3-2: the scan completes (seen = 300) while only `new` is capped at 200.
#[test]
fn full_scan_caps_new_only() {
    let (store, dir, pid) = setup();
    for i in 0..300 {
        std::fs::write(
            dir.path().join(format!("f{i:03}.rs")),
            format!("// TODO: item {i}\n"),
        )
        .unwrap();
    }
    let config = Config {
        sync_max_new: 200,
        ..Config::default()
    };
    let plan = sync_plan(&store, pid, dir.path(), &config, "HEAD", false, true, None);
    match &plan {
        Plan::Sync(sync) => {
            assert_eq!(sync.seen.len(), 300, "the whole tree must be walked");
            assert_eq!(sync.truncated, 100);
            let new = sync
                .comments
                .iter()
                .filter(|c| matches!(c.action, plan::CommentAction::New))
                .count();
            assert_eq!(new, 200, "only 200 new tasks are created");
        }
        other => panic!("unexpected {other:?}"),
    }
    let text = plan::render(&plan);
    assert!(text.contains("added=200"), "{text}");
    assert!(text.contains("truncated=100"), "{text}");
}

// M3-3: the scan order is stable, so the truncated set is identical each run.
#[test]
fn full_scan_order_is_stable() {
    let (store, dir, pid) = setup();
    for i in 0..250 {
        std::fs::write(
            dir.path().join(format!("f{i:03}.rs")),
            format!("// TODO: item {i}\n"),
        )
        .unwrap();
    }
    let config = Config {
        sync_max_new: 100,
        ..Config::default()
    };
    let first = sync_plan(&store, pid, dir.path(), &config, "HEAD", false, true, None);
    let second = sync_plan(&store, pid, dir.path(), &config, "HEAD", false, true, None);
    let paths = |plan: &Plan| -> Vec<String> {
        match plan {
            Plan::Sync(sync) => sync.comments.iter().map(|c| c.path.clone()).collect(),
            other => panic!("unexpected {other:?}"),
        }
    };
    assert_eq!(
        paths(&first),
        paths(&second),
        "same tree must truncate the same set"
    );
}

// M3-4: `--full` overrides an explicitly given `from` (any value) and warns.
#[test]
fn full_overrides_from_with_warning() {
    let (store, dir, pid) = setup();
    std::fs::write(dir.path().join("a.rs"), "// TODO: a\n").unwrap();
    let config = Config::default();

    // Explicit `from` (even "HEAD") is overridden, so warn.
    let explicit = sync_plan(&store, pid, dir.path(), &config, "staged", true, true, None);
    assert!(
        plan::render(&explicit).contains("warn: --full overrides from"),
        "{}",
        plan::render(&explicit)
    );
    let explicit_head = sync_plan(&store, pid, dir.path(), &config, "HEAD", true, true, None);
    assert!(
        plan::render(&explicit_head).contains("warn: --full overrides from"),
        "an explicit HEAD is still overridden"
    );

    // The default (no `from` given) has nothing to override.
    let quiet = sync_plan(&store, pid, dir.path(), &config, "HEAD", false, true, None);
    assert!(!plan::render(&quiet).contains("overrides from"));
}

// M3-5: a full dry-run writes neither `task_sources` nor `missing_since`.
#[test]
fn full_dry_run_writes_nothing() {
    let (store, dir, pid) = setup();
    std::fs::write(dir.path().join("a.rs"), "// TODO: a\n").unwrap();
    store
        .add_comment_task(pid, "gone.rs", 1, "TODO", "gone")
        .unwrap();
    let config = Config::default();

    let before = combined(dir.path());
    let _ = sync_plan(&store, pid, dir.path(), &config, "HEAD", false, true, None);
    assert_eq!(combined(dir.path()), before, "a dry-run must not write");

    let missing: Option<String> = Connection::open(dir.path().join("t.db"))
        .unwrap()
        .query_row(
            "SELECT missing_since FROM task_sources WHERE file = 'gone.rs'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(missing.is_none(), "dry-run must not set missing_since");
}

// M3-6: excluded directories never enter `seen`.
#[test]
fn full_scan_skips_ignored_dirs() {
    let (store, dir, pid) = setup();
    std::fs::create_dir_all(dir.path().join("node_modules")).unwrap();
    std::fs::write(dir.path().join("node_modules/x.rs"), "// TODO: hidden\n").unwrap();
    std::fs::write(dir.path().join("a.rs"), "// TODO: visible\n").unwrap();

    let config = Config::default();
    let plan = sync_plan(&store, pid, dir.path(), &config, "HEAD", false, true, None);
    match &plan {
        Plan::Sync(sync) => {
            assert!(
                sync.seen
                    .iter()
                    .all(|(file, _)| !file.contains("node_modules")),
                "ignored dirs must not be seen"
            );
            assert!(
                sync.comments
                    .iter()
                    .all(|c| !c.path.contains("node_modules")),
                "ignored dirs must not create tasks"
            );
        }
        other => panic!("unexpected {other:?}"),
    }
}

// M3 gap: a file that cannot be read (permissions) must not look like a
// removed comment — its source stays out of `missing` and a warning is shown.
#[cfg(unix)]
#[test]
fn full_scan_excludes_unreadable_files_from_missing() {
    use std::os::unix::fs::PermissionsExt;
    let (store, dir, pid) = setup();
    let secret = dir.path().join("secret.rs");
    std::fs::write(&secret, "// TODO: secret\n").unwrap();
    // Track the source, then make the file unreadable.
    store
        .add_comment_task(pid, "secret.rs", 1, "TODO", "secret")
        .unwrap();
    std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o000)).unwrap();

    let config = Config::default();
    let plan = sync_plan(&store, pid, dir.path(), &config, "HEAD", false, true, None);
    let text = plan::render(&plan);
    // Running as root ignores permissions, so only assert when the read fails.
    if std::fs::read_to_string(&secret).is_ok() {
        return;
    }
    assert!(
        text.contains("removed=0"),
        "unreadable source must not be missing: {text}"
    );
    assert!(text.contains("unreadable file"), "{text}");

    // Restore permissions so the temp dir can be cleaned up.
    let _ = std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o644));
}
