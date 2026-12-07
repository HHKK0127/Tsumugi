// SPDX-License-Identifier: MIT OR Apache-2.0
//! 0.2.4: `list --all --status ...` is a conflict, not an implicit override.

use std::path::Path;
use std::process::Command;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tsumugi")
}

fn run(cwd: &Path, db: &Path, cfg: &Path, args: &[&str]) -> (String, String, i32) {
    let out = Command::new(bin())
        .current_dir(cwd)
        .env("TSUMUGI_DB", db)
        .env("XDG_CONFIG_HOME", cfg)
        .args(args)
        .output()
        .unwrap();
    (
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
        out.status.code().unwrap_or(-1),
    )
}

#[test]
fn all_and_status_cannot_be_combined() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let db = dir.path().join("t.db");
    let cfg = dir.path().join("cfg");
    std::fs::create_dir_all(&cfg).unwrap();
    let root = project.to_str().unwrap();
    let cwd = project.as_path();

    let (out, err, code) = run(cwd, &db, &cfg, &["--root", root, "add_task", "x"]);
    assert_eq!(code, 0, "{out} {err}");

    let (out, err, code) = run(
        cwd,
        &db,
        &cfg,
        &["--root", root, "list", "--all", "--status", "done"],
    );
    assert_eq!(code, 2, "stdout={out} stderr={err}");
    assert!(out.is_empty(), "no snapshot on conflict: {out}");
    assert!(err.contains("OUTPUT_MODE_CONFLICT"), "{err}");
    assert!(
        err.contains("remove --all or remove --status"),
        "the fix must be named: {err}"
    );

    // The existing single-mode forms are unchanged.
    let (out, err, code) = run(cwd, &db, &cfg, &["--root", root, "list", "--all"]);
    assert_eq!(code, 0, "{out} {err}");
    assert!(out.contains("\"id\""), "{out}");

    let (out, err, code) = run(
        cwd,
        &db,
        &cfg,
        &["--root", root, "list", "--status", "done"],
    );
    assert_eq!(code, 0, "{out} {err}");
}
