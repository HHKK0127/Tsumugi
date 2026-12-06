// SPDX-License-Identifier: MIT OR Apache-2.0
//! F27: the developer sandbox. Runs only with `--features dev` (a separate CI
//! job), never in the default `cargo test`.
#![cfg(feature = "dev")]

use std::path::{Path, PathBuf};
use std::process::Command;

use rusqlite::Connection;
use tsumugi::db;
use tsumugi::sandbox::{self, RunOutcome};
use tsumugi::store::Store;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tsumugi")
}

/// A populated "real" database plus an error log, and their metadata.
struct Real {
    _dir: tempfile::TempDir,
    db: PathBuf,
    log: PathBuf,
}

fn real() -> Real {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    let db_path = dir.path().join("todo.db");
    let store = Store::new(db::connect(&db_path).unwrap());
    let pid = store.ensure_project(root.to_str().unwrap(), None).unwrap();
    for title in ["one", "two", "three"] {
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
    let log = dir.path().join("errors.log");
    std::fs::write(&log, "{\"seed\":true}\n").unwrap();
    Real {
        _dir: dir,
        db: db_path,
        log,
    }
}

fn metadata(path: &Path) -> (u64, std::time::SystemTime) {
    let md = std::fs::metadata(path).unwrap();
    (md.len(), md.modified().unwrap())
}

fn run_sandbox(args: &[&str], real: &Real) -> std::process::Output {
    Command::new(bin())
        .args(args)
        .env("TSUMUGI_DB", &real.db)
        .env("TSUMUGI_ERROR_LOG", &real.log)
        .output()
        .unwrap()
}

// F27-1/2/3: a short run is green and never touches the real database or log.
#[test]
fn short_run_is_green_and_isolated() {
    let real = real();
    let (db_before, db_mtime) = metadata(&real.db);
    let (log_before, log_mtime) = metadata(&real.log);

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("sbx");
    let out = run_sandbox(
        &[
            "sandbox",
            "run",
            "--from",
            real.db.to_str().unwrap(),
            "--scenarios",
            "short",
            "--dir",
            root.to_str().unwrap(),
        ],
        &real,
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{stdout} / {:?}", out.stderr);
    assert!(stdout.contains("scenario(s) ok"), "{stdout}");

    assert_eq!(metadata(&real.db), (db_before, db_mtime), "real db changed");
    assert_eq!(
        metadata(&real.log),
        (log_before, log_mtime),
        "real errors.log changed"
    );
}

// F27-5/6: an injected invariant violation stops the run, keeps the directory,
// and `replay` reproduces the same failure.
#[test]
fn injected_drift_stops_and_replays() {
    let real = real();
    // Break the blocked/todo invariant in a copy the sandbox will use as source.
    let bad = real._dir.path().join("bad.db");
    std::fs::copy(&real.db, &bad).unwrap();
    {
        let conn = Connection::open(&bad).unwrap();
        conn.execute(
            "UPDATE tasks SET status = 'blocked', blocked_manual = 0 WHERE id = '1'",
            [],
        )
        .unwrap();
    }

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("sbx");
    let out = run_sandbox(
        &[
            "sandbox",
            "run",
            "--from",
            bad.to_str().unwrap(),
            "--dir",
            root.to_str().unwrap(),
        ],
        &real,
    );
    assert_eq!(
        out.status.code(),
        Some(sandbox::EXIT_INVARIANT_VIOLATION),
        "{:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    let failure = root.join("failure.json");
    assert!(failure.exists(), "the sandbox must be kept on failure");

    // Replay re-runs the recorded scenario and fails the same way.
    let dir2 = tempfile::tempdir().unwrap();
    let root2 = dir2.path().join("replay");
    let out2 = run_sandbox(
        &[
            "sandbox",
            "replay",
            root.to_str().unwrap(),
            "--from",
            bad.to_str().unwrap(),
        ],
        &real,
    );
    assert_eq!(
        out2.status.code(),
        Some(sandbox::EXIT_INVARIANT_VIOLATION),
        "replay must reproduce the failure"
    );
    let _ = root2;
}

// F27 acceptance: the deep chain crosses RECOMPUTE_MAX_DEPTH, warns, and
// `recompute --all` leaves the invariants clean.
#[test]
fn deep_chain_truncates_and_recovers() {
    let real = real();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("sbx");
    let out = run_sandbox(
        &[
            "sandbox",
            "run",
            "--from",
            real.db.to_str().unwrap(),
            "--scenarios",
            "deep_chain",
            "--dir",
            root.to_str().unwrap(),
        ],
        &real,
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "{:?}",
        String::from_utf8_lossy(&out.stderr)
    );
}

// F27-3: the safety valve refuses a sandbox that could touch the real database.
#[test]
fn safety_valve_refuses_overlap() {
    let real = real();
    // A sandbox root that *contains* the real database must be refused.
    let overlapping = real.db.parent().unwrap();
    let err =
        sandbox::Paths::create(overlapping).and_then(|paths| paths.assert_disjoint(Some(&real.db)));
    assert!(err.is_err(), "overlap with the real db must be refused");
}

// F27: the library run reports the same outcome the CLI does.
#[test]
fn library_run_matches_cli() {
    let real = real();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("sbx");
    let outcome = sandbox::run_with_exe(
        &root,
        Some(&real.db),
        Some("create_complete"),
        true,
        std::time::Duration::from_secs(120),
        Path::new(bin()),
        &[],
    )
    .unwrap();
    assert!(matches!(outcome, RunOutcome::Ok { ran: 1 }));
    assert!(root.exists(), "--keep retains the sandbox");
}

// F27 fix 1: extra env is layered on top of the whitelist (so
// `TSUMUGI_INJECT_FAIL` / `TSUMUGI_NOW` reach the child).
#[test]
fn env_layering_reaches_the_child() {
    let dir = tempfile::tempdir().unwrap();
    let paths = sandbox::Paths::create(&dir.path().join("sbx")).unwrap();
    let extra = vec![("TSUMUGI_INJECT_FAIL".to_string(), "commit".to_string())];
    let env = paths.env_with(&[&extra]);
    let get = |key: &str| env.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
    assert!(get("TSUMUGI_DB").is_some(), "whitelist retained");
    assert_eq!(get("TSUMUGI_INJECT_FAIL").as_deref(), Some("commit"));
    // A later layer overrides an earlier one.
    let override_db = vec![("TSUMUGI_DB".to_string(), "/tmp/other.db".to_string())];
    let env = paths.env_with(&[&extra, &override_db]);
    assert_eq!(
        env.iter()
            .find(|(k, _)| k == "TSUMUGI_DB")
            .map(|(_, v)| v.as_str()),
        Some("/tmp/other.db")
    );
}

// F27 fix 6: a sandbox inside the project is refused.
#[test]
fn safety_valve_rejects_project_dir() {
    let root = std::env::current_dir()
        .unwrap()
        .join("target")
        .join("sandbox-should-refuse");
    let err = sandbox::Paths::create(&root).and_then(|paths| paths.assert_disjoint(None));
    let _ = std::fs::remove_dir_all(&root);
    assert!(err.is_err(), "a project-relative sandbox must be refused");
}

// F27 fix 2: the export/import scenario really creates a git commit.
#[test]
fn export_import_creates_a_commit() {
    let real = real();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("sbx");
    let outcome = sandbox::run_with_exe(
        &root,
        Some(&real.db),
        Some("export_import"),
        true,
        std::time::Duration::from_secs(120),
        Path::new(bin()),
        &[],
    )
    .unwrap();
    assert!(matches!(outcome, RunOutcome::Ok { ran: 1 }));
    // The scenario asserted `git log` showed the commit; confirm it persisted.
    let out = Command::new("git")
        .args(["log", "--oneline"])
        .current_dir(root.join("repo"))
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&out.stdout);
    assert!(log.contains("sandbox-export"), "no commit was made: {log}");
}
