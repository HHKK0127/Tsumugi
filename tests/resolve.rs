// SPDX-License-Identifier: MIT OR Apache-2.0
//! `resolve`: an ai-todo id maps to the tsumugi id that carries its marker.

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

fn run(root: &str, db: &Path, args: &[&str]) -> (String, i32) {
    let mut full = vec!["--root", root, "resolve"];
    full.extend_from_slice(args);
    let out = Command::new(env!("CARGO_BIN_EXE_tsumugi"))
        .env("TSUMUGI_DB", db)
        .args(&full)
        .output()
        .unwrap();
    (
        String::from_utf8_lossy(&out.stdout).trim().to_string(),
        out.status.code().unwrap_or(-1),
    )
}

fn seed(root: &str, db: &Path) -> String {
    let store = Store::new(db::connect(db).unwrap());
    let pid = store.ensure_project(root, None).unwrap();
    store
        .add_task(
            pid,
            "migrated from ai-todo",
            None,
            None,
            None,
            None,
            None,
            &[],
            None,
            Some("ai-todo:#239\n\nbody"),
            None,
        )
        .unwrap()
        .id
}

#[test]
fn resolve_maps_an_ai_todo_id_to_the_tsumugi_id() {
    let (_dir, root, db) = setup();
    let id = seed(&root, &db);
    for spelling in ["239", "#239", "ai-todo:#239"] {
        let (out, code) = run(&root, &db, &[spelling]);
        assert_eq!(code, 0, "{spelling} must resolve");
        assert_eq!(out, id, "{spelling} must print the tsumugi id");
    }
}

#[test]
fn resolve_missing_is_not_found() {
    let (_dir, root, db) = setup();
    seed(&root, &db);
    let (_, code) = run(&root, &db, &["999"]);
    assert_eq!(code, 2, "an unknown ai-todo id must be NOT_FOUND");
}
