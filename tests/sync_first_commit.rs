// SPDX-License-Identifier: MIT OR Apache-2.0
//! C5: `sync` on a repository's first commit (no `HEAD~1`) must not abort.

use std::path::Path;
use std::process::Command;

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}");
}

#[test]
fn sync_on_first_commit_succeeds() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("a.rs"), "// TODO: first\n").unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["config", "user.email", "t@example.com"]);
    git(&root, &["config", "user.name", "t"]);
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "first"]);

    let out = Command::new(env!("CARGO_BIN_EXE_tsumugi"))
        .env("TSUMUGI_DB", dir.path().join("t.db"))
        .env("XDG_CONFIG_HOME", dir.path().join("cfg"))
        .args(["--root", root.to_str().unwrap(), "sync"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("a.rs"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}
