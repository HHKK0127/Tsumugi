// SPDX-License-Identifier: MIT OR Apache-2.0
//! M2: the pre-commit hook serializes with flock.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use tsumugi::hooks::{self, HookOutcome};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tsumugi")
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}");
}

/// A git repo with a `docs/` dir and a database; returns (root, db, hook path).
fn fixture(dir: &Path) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
    let root = dir.join("repo");
    std::fs::create_dir_all(root.join("docs")).unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["config", "user.email", "t@example.com"]);
    git(&root, &["config", "user.name", "t"]);
    std::fs::write(root.join("README"), "hi\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "init"]);
    let db = dir.join("t.db");
    let hook = root.join(".git/hooks/pre-commit");
    hooks::hook_install(&root, Path::new(bin()), &db).unwrap();
    (root, db, hook)
}

fn run_hook(root: &Path, hook: &Path, db: &Path, timeout: Option<&str>) -> std::process::Output {
    let mut cmd = Command::new("sh");
    cmd.arg(hook)
        .current_dir(root)
        .env("TSUMUGI_DB", db)
        .stdin(Stdio::null());
    if let Some(t) = timeout {
        cmd.env("TSUMUGI_HOOK_LOCK_TIMEOUT", t);
    }
    cmd.output().unwrap()
}

// M2-1 / M2-2: a held lock makes the hook time out, warn, and exit 0.
#[test]
fn lock_timeout_is_not_fatal() {
    let dir = tempfile::tempdir().unwrap();
    let (root, db, hook) = fixture(dir.path());
    let lock = format!("{}.hook.lock", db.display());

    let mut holder = Command::new("flock")
        .args(["-x", &lock, "-c", "sleep 5"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(300));

    let start = Instant::now();
    let out = run_hook(&root, &hook, &db, Some("1"));
    let elapsed = start.elapsed();
    let _ = holder.kill();
    let _ = holder.wait();

    assert!(
        out.status.success(),
        "hook must exit 0; stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("lock timeout"),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        elapsed < Duration::from_secs(4),
        "gave up after {elapsed:?}"
    );
}

// M2-3 / M2-5: two hooks serialize; both succeed, and the lock is released.
#[test]
fn hooks_serialize_and_release() {
    let dir = tempfile::tempdir().unwrap();
    let (root, db, hook) = fixture(dir.path());

    let mut a = Command::new("sh")
        .arg(&hook)
        .current_dir(&root)
        .env("TSUMUGI_DB", &db)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut b = Command::new("sh")
        .arg(&hook)
        .current_dir(&root)
        .env("TSUMUGI_DB", &db)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    assert!(a.wait().unwrap().success());
    assert!(b.wait().unwrap().success());

    // The lock is released on exit, so a second run also succeeds.
    let again = run_hook(&root, &hook, &db, None);
    assert!(again.status.success());
}

// M2-4: without flock, the block is written unserialized.
#[test]
fn without_flock_block_is_unserialized() {
    let dir = tempfile::tempdir().unwrap();
    let (root, db, _) = fixture(dir.path());
    let outcome = hooks::hook_install_with(&root, Path::new(bin()), &db, false).unwrap();
    match outcome {
        HookOutcome::Installed { locked, .. } => assert!(!locked),
        other => panic!("unexpected {other:?}"),
    }
    let content = std::fs::read_to_string(root.join(".git/hooks/pre-commit")).unwrap();
    assert!(!content.contains("flock"), "{content}");
    assert!(content.contains("sync --apply --staged"));
}

// The hook exports with `--notes none`: it `git add`s docs/todo.md on every
// commit, so the notes (which made the file ~1.6 MB) are omitted. The CLI
// default stays `full`.
#[test]
fn hook_exports_with_notes_none() {
    let dir = tempfile::tempdir().unwrap();
    let (root, db, hook) = fixture(dir.path());
    let _ = (root, db);
    let content = std::fs::read_to_string(&hook).unwrap();
    assert!(
        content.contains("export --notes none"),
        "hook must export with --notes none:\n{content}"
    );
    assert!(
        !content.contains("export || true"),
        "the bare `export` must be replaced:\n{content}"
    );
}

// M2-6: installing twice leaves one block.
#[test]
fn install_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let (root, db, hook) = fixture(dir.path());
    hooks::hook_install(&root, Path::new(bin()), &db).unwrap();
    let content = std::fs::read_to_string(&hook).unwrap();
    let markers = content
        .lines()
        .filter(|l| l.trim_end() == "# tsumugi")
        .count();
    assert_eq!(markers, 1);
}
