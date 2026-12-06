// SPDX-License-Identifier: MIT OR Apache-2.0
//! A closed stdout pipe must be a clean exit, not a panic.
//!
//! `println!` panics on `BrokenPipe` (Rust ignores `SIGPIPE` by default), so the
//! documented `tsumugi list --format plain | head -1` used to crash. The CLI
//! captures the error and exits 0.

use std::path::{Path, PathBuf};
use std::process::Command;

use tsumugi::db;
use tsumugi::store::Store;

fn setup() -> (tempfile::TempDir, String, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_str().unwrap().to_string();
    let db = dir.path().join("t.db");
    (dir, root, db)
}

fn add(store: &Store, pid: i64, title: &str) {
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
        .unwrap();
}

/// Run `pipeline` under `bash -o pipefail`, so the CLI's own exit code (not the
/// last command's) decides success.
fn run_pipeline(root: &str, db: &Path, pipeline: &str) -> std::process::Output {
    let bin = env!("CARGO_BIN_EXE_tsumugi");
    let script = format!("set -o pipefail; '{bin}' --root '{root}' {pipeline}");
    Command::new("bash")
        .arg("-c")
        .arg(script)
        .env("TSUMUGI_DB", db)
        .output()
        .unwrap()
}

/// Enough output (well past the 64 KiB pipe buffer) that a reader closing early
/// really makes the writer hit `EPIPE`.
fn seed(store: &Store, pid: i64) {
    for i in 0..800 {
        add(store, pid, &format!("task {i} {}", "x".repeat(180)));
    }
}

#[test]
fn list_into_head_exits_zero_without_panic() {
    let (_dir, root, db) = setup();
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        seed(&store, pid);
    }

    let out = run_pipeline(&root, &db, "list --all --format plain | head -1");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "the CLI must exit 0 on a closed pipe (status {:?}); stderr={stderr}",
        out.status.code()
    );
    assert!(!stderr.contains("panicked"), "panicked: {stderr}");
    assert!(
        !stderr.to_lowercase().contains("broken pipe"),
        "reported a broken pipe: {stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).lines().count(),
        1,
        "head should have kept one line"
    );
}

#[test]
fn list_json_into_head_bytes_exits_zero() {
    let (_dir, root, db) = setup();
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        seed(&store, pid);
    }

    // The JSON is a single long line; `head -c 16` closes mid-write.
    let out = run_pipeline(&root, &db, "list --all --format json | head -c 16");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "status {:?}; stderr={stderr}",
        out.status.code()
    );
    assert!(!stderr.contains("panicked"), "panicked: {stderr}");
}

#[test]
fn duplicates_into_head_exits_zero() {
    let (_dir, root, db) = setup();
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        // Similar titles so `duplicates` prints a lot of pairs.
        for i in 0..400 {
            add(
                &store,
                pid,
                &format!("bundle {i}: next bundle, remaining points"),
            );
        }
    }

    let out = run_pipeline(&root, &db, "duplicates | head -1");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "status {:?}; stderr={stderr}",
        out.status.code()
    );
    assert!(!stderr.contains("panicked"), "panicked: {stderr}");
}
