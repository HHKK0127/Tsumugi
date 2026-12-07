// SPDX-License-Identifier: MIT OR Apache-2.0
//! C1: a relative `export_path` resolves against the project root, not the cwd.

use std::path::Path;
use std::process::Command;

fn run(cwd: &Path, db: &Path, cfg: &Path, root: &str, args: &[&str]) -> (String, String, i32) {
    let mut full = vec!["--root", root];
    full.extend_from_slice(args);
    let out = Command::new(env!("CARGO_BIN_EXE_tsumugi"))
        .current_dir(cwd)
        .env("TSUMUGI_DB", db)
        .env("XDG_CONFIG_HOME", cfg)
        .args(&full)
        .output()
        .unwrap();
    (
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
        out.status.code().unwrap_or(-1),
    )
}

#[test]
fn relative_export_path_resolves_against_root() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    let other = dir.path().join("other");
    let cfg = dir.path().join("cfg");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    std::fs::create_dir_all(cfg.join("tsumugi")).unwrap();
    std::fs::write(
        cfg.join("tsumugi/config.json"),
        "{\"export_path\":\"docs/todo.md\"}\n",
    )
    .unwrap();
    let db = dir.path().join("t.db");
    let root_s = root.to_str().unwrap();

    let (_o, e, c) = run(&root, &db, &cfg, root_s, &["add_task", "x"]);
    assert_eq!(c, 0, "{e}");

    // Export from a DIFFERENT cwd.
    let (o, e, c) = run(&other, &db, &cfg, root_s, &["export"]);
    assert_eq!(c, 0, "{o} {e}");
    assert!(root.join("docs/todo.md").exists(), "must write under root");
    assert!(
        !other.join("docs/todo.md").exists(),
        "must not write under the cwd"
    );
}
