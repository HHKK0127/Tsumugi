// SPDX-License-Identifier: MIT OR Apache-2.0
//! C8: `ensure_project` is race-safe (processes, not threads).

use std::process::{Command, Stdio};

#[test]
fn ensure_project_survives_concurrent_inserts() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let cfg = dir.path().join("cfg");
    std::fs::create_dir_all(&cfg).unwrap();
    let bin = env!("CARGO_BIN_EXE_tsumugi");

    // Migrate the database first (a separate race is not under test here).
    let a = dir.path().join("a");
    let _ = Command::new(bin)
        .env("TSUMUGI_DB", &db)
        .env("XDG_CONFIG_HOME", &cfg)
        .args(["--root", a.to_str().unwrap(), "list"])
        .output()
        .unwrap();

    // 20 processes racing to create the SAME new project.
    let proj = dir.path().join("proj");
    let mut children = Vec::new();
    for _ in 0..20 {
        children.push(
            Command::new(bin)
                .env("TSUMUGI_DB", &db)
                .env("XDG_CONFIG_HOME", &cfg)
                .args(["--root", proj.to_str().unwrap(), "list"])
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
    }
    let mut errors = String::new();
    for child in children {
        let out = child.wait_with_output().unwrap();
        if !out.status.success() {
            errors.push_str(&String::from_utf8_lossy(&out.stderr));
        }
    }
    assert!(!errors.contains("UNIQUE"), "UNIQUE constraint: {errors}");
    assert!(errors.is_empty(), "errors: {errors}");
}
