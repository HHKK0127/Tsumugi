// SPDX-License-Identifier: MIT OR Apache-2.0
//! Round-trip: the zero-padded id the export and the sidebar display (`#001`)
//! must `show` the same task as the bare id (`1`).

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
    let mut full = vec!["--root", root];
    full.extend_from_slice(args);
    // Isolate the config too, so `export` writes under the temp root instead of
    // a real `~/.config/tsumugi/config.json`.
    let config_home = db.parent().unwrap().join("config");
    let out = Command::new(env!("CARGO_BIN_EXE_tsumugi"))
        .env("TSUMUGI_DB", db)
        .env("XDG_CONFIG_HOME", &config_home)
        .args(&full)
        .output()
        .unwrap();
    (
        String::from_utf8_lossy(&out.stdout).to_string(),
        out.status.code().unwrap_or(-1),
    )
}

fn add(store: &Store, pid: i64, title: &str, parent: Option<&str>) -> String {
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
            parent,
            None,
            None,
        )
        .unwrap()
        .id
}

/// Zero-pad every dotted segment to three digits (`1` -> `001`, `1.2` -> `001.002`).
fn pad3(id: &str) -> String {
    id.split('.')
        .map(|seg| format!("{seg:0>3}"))
        .collect::<Vec<_>>()
        .join(".")
}

// A padded id is the same task as the bare id, byte-for-byte.
#[test]
fn padded_ids_show_the_same_task() {
    let (_dir, root, db) = setup();
    let ids;
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        let a = add(&store, pid, "one", None);
        let b = add(&store, pid, "two", None);
        // A nested id, so the dotted normalisation is exercised too.
        let child = add(&store, pid, "child", Some(&a));
        let _ = b;
        ids = vec![a, child];
    }

    for id in &ids {
        let (canonical, code) = run(&root, &db, &["show", id]);
        assert_eq!(code, 0, "show {id} failed");
        assert!(!canonical.is_empty());

        for spelling in [
            format!("#{id}"),
            format!("t#{id}"),
            format!("T#{id}"),
            format!("#{}", pad3(id)),
            pad3(id),
            format!("t#{}", pad3(id)),
        ] {
            let (out, code) = run(&root, &db, &["show", &spelling]);
            assert_eq!(code, 0, "show {spelling} must succeed");
            assert_eq!(
                out, canonical,
                "show {spelling} must equal show {id} byte-for-byte"
            );
        }
    }
}

// Every id in `list --all` round-trips through its displayed (padded) spelling,
// and so does every id the export actually prints.
#[test]
fn every_listed_id_round_trips_through_the_display() {
    let (_dir, root, db) = setup();
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        for i in 0..7 {
            let parent = add(&store, pid, &format!("task {i}"), None);
            add(&store, pid, &format!("sub {i}"), Some(&parent));
        }
    }

    let (listed, code) = run(&root, &db, &["list", "--all", "--format", "json"]);
    assert_eq!(code, 0, "list --all failed");
    let parsed: serde_json::Value = serde_json::from_str(&listed).unwrap();
    let tasks = parsed["tasks"].as_array().unwrap();
    assert!(!tasks.is_empty());

    for task in tasks {
        let id = task["id"].as_str().unwrap();
        let display = task["display_id"]
            .as_str()
            .unwrap_or_else(|| panic!("list row has no display_id: {task}"));
        assert!(
            display.starts_with('#'),
            "display_id must start with #: {display}"
        );
        let (canonical, code) = run(&root, &db, &["show", id]);
        assert_eq!(code, 0, "show {id} failed");
        // The server's display form must round-trip.
        let (by_display, code) = run(&root, &db, &["show", display]);
        assert_eq!(code, 0, "show {display} (display_id) must succeed");
        assert_eq!(
            by_display, canonical,
            "display_id {display} must match show {id}"
        );
        // A fully padded (3-digit per segment) spelling must also round-trip.
        let (padded, code) = run(&root, &db, &["show", &format!("#{}", pad3(id))]);
        assert_eq!(code, 0, "show #{} must succeed", pad3(id));
        assert_eq!(padded, canonical, "padded #{id} must match show {id}");
    }

    // `--format plain` uses the same display form as the JSON `display_id`.
    let (plain, code) = run(&root, &db, &["list", "--all", "--format", "plain"]);
    assert_eq!(code, 0, "list --format plain failed");
    let plain_ids: Vec<&str> = plain
        .lines()
        .filter_map(|l| l.split('\t').next())
        .filter(|c| c.starts_with('#'))
        .collect();
    let json_ids: Vec<&str> = tasks
        .iter()
        .map(|t| t["display_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        plain_ids.len(),
        json_ids.len(),
        "plain/json id count differs"
    );
    for (p, j) in plain_ids.iter().zip(json_ids.iter()) {
        assert_eq!(p, j, "plain and json display forms must agree");
    }

    // The export prints its own padded spelling; read it back and show each.
    let (_, code) = run(&root, &db, &["export"]);
    assert_eq!(code, 0, "export failed");
    let export_path = PathBuf::from(&root).join("docs").join("todo.md");
    let content = std::fs::read_to_string(&export_path).unwrap();
    let mut seen = 0;
    for line in content.lines() {
        // Only task lines, and only the id column (the first backtick pair);
        // note bodies may contain unrelated backticked text.
        let trimmed = line.trim_start();
        if !(trimmed.starts_with("- [ ]") || trimmed.starts_with("- [x]")) {
            continue;
        }
        let Some(open) = line.find('`') else { continue };
        let after = &line[open + 1..];
        let Some(close) = after.find('`') else {
            continue;
        };
        let displayed = after[..close].trim(); // e.g. "#01" or "#001.02"
        let Some(bare) = displayed.strip_prefix('#') else {
            continue;
        };
        let (out, code) = run(&root, &db, &["show", &format!("#{bare}")]);
        assert_eq!(code, 0, "show {displayed} (from the export) must succeed");
        assert!(!out.is_empty());
        seen += 1;
    }
    assert!(seen > 0, "the export printed no task lines");
}

// `resolve` uses the same normalisation, so a padded ai-todo id resolves too.
#[test]
fn resolve_normalises_leading_zeros() {
    let (_dir, root, db) = setup();
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        let id = store
            .add_task(
                pid,
                "imported",
                None,
                None,
                None,
                None,
                None,
                &[],
                None,
                Some("ai-todo:#239"),
                None,
            )
            .unwrap()
            .id;
        assert_eq!(id, "1");
    }

    for spelling in ["239", "#239", "0239", "ai-todo:#239", "ai-todo:#0239"] {
        let (out, code) = run(&root, &db, &["resolve", spelling]);
        assert_eq!(code, 0, "resolve {spelling} failed");
        assert_eq!(out.trim(), "1", "resolve {spelling} -> 1");
    }
}
