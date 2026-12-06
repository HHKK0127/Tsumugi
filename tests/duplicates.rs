// SPDX-License-Identifier: MIT OR Apache-2.0
//! `duplicates`: the threshold comparison is inclusive (`>=`), and the CLI
//! prints the exact total.

use std::process::Command;

use tsumugi::db;
use tsumugi::similarity::{similarity, SimConfig, SimInput};
use tsumugi::store::Store;

fn setup() -> (Store, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(db::connect(&dir.path().join("t.db")).unwrap());
    (store, dir)
}

fn add(store: &Store, pid: i64, title: &str) -> String {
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
        .unwrap()
        .id
}

// The comparison is `>=`: a pair whose score equals the threshold is returned,
// and a pair just above the threshold is not.
#[test]
fn duplicates_threshold_is_inclusive() {
    let (store, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let a_title = "alpha beta gamma delta";
    let b_title = "alpha beta gamma epsilon";
    let a = add(&store, pid, a_title);
    let b = add(&store, pid, b_title);

    let cfg = SimConfig::default();
    assert_eq!(cfg.suggest_threshold, 0.50, "the default suggest threshold");

    let score = similarity(
        &SimInput {
            title: a_title.into(),
            ..Default::default()
        },
        &SimInput {
            title: b_title.into(),
            ..Default::default()
        },
        &cfg,
    );

    let is_pair = |threshold: f64| {
        store
            .find_duplicates(pid, &cfg, threshold, usize::MAX, true)
            .unwrap()
            .iter()
            .any(|p| (p.a == a && p.b == b) || (p.a == b && p.b == a))
    };

    assert!(
        is_pair(score),
        "score == threshold must be included (>= is inclusive)"
    );
    assert!(
        !is_pair(score + 0.001),
        "score < threshold must be excluded"
    );
    assert!(is_pair(0.0), "threshold 0 includes everything");
}

// The CLI prints the exact total, and `--limit` reports how many were hidden.
#[test]
fn duplicates_cli_reports_the_total() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let root = dir.path().to_str().unwrap().to_string();
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        add(&store, pid, "alpha beta gamma delta");
        add(&store, pid, "alpha beta gamma epsilon");
        add(&store, pid, "alpha beta gamma zeta");
    }

    let run = |extra: &[&str]| {
        let mut args = vec!["--root", &root, "duplicates"];
        args.extend_from_slice(extra);
        let out = Command::new(env!("CARGO_BIN_EXE_tsumugi"))
            .env("TSUMUGI_DB", &db)
            .args(&args)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).to_string()
    };

    let all = run(&[]);
    let pairs = all.lines().filter(|l| l.contains("<->")).count();
    assert!(pairs >= 2, "{all}");
    assert_eq!(
        all.lines().last().unwrap(),
        format!("{pairs} pairs (all)"),
        "{all}"
    );

    let limited = run(&["--limit", "1"]);
    assert_eq!(
        limited.lines().last().unwrap(),
        format!("1 pairs (limited from {pairs})"),
        "{limited}"
    );
}
