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

// 0.2.9 soak follow-up: the CLI prints score/title_sim/body_sim, and
// `--min-score` rescues body-rewritten pairs that the combined score suppresses.
#[test]
fn duplicates_cli_breakdown_and_min_score() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let root = dir.path().to_str().unwrap().to_string();
    let title_a = "refactor bundle for v382 v389";
    let title_b = "refactor bundle for v372 v381";
    let body_a = "Rewrite the parser lexer and token stream for the parser module";
    let body_b = "Add pagination and sorting to the web list endpoint cache";
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        let add_with_body = |title: &str, body: &str| {
            store
                .add_task(
                    pid,
                    title,
                    Some(body),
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
        };
        add_with_body(title_a, body_a);
        add_with_body(title_b, body_b);
    }

    let run = |extra: &[&str]| {
        let mut args = vec!["--root", &root, "duplicates"];
        args.extend_from_slice(extra);
        Command::new(env!("CARGO_BIN_EXE_tsumugi"))
            .env("TSUMUGI_DB", &db)
            .args(&args)
            .output()
            .unwrap()
    };

    let out = run(&[]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{stdout}");
    assert!(
        !stdout.contains("<->"),
        "unrelated bodies must not pair at the default threshold: {stdout}"
    );

    let out = run(&["--min-score", "0.3"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{stdout}");
    let line = stdout
        .lines()
        .find(|l| l.contains("<->"))
        .unwrap_or_else(|| panic!("--min-score 0.3 must show the pair: {stdout}"));
    assert!(line.contains("score="), "{line}");
    assert!(line.contains("title_sim="), "{line}");
    assert!(line.contains("body_sim="), "{line}");
    assert!(line.contains("bonus="), "{line}");
    assert!(!line.contains("body_sim=-"), "both bodies exist: {line}");

    // Title-only pairs show `body_sim=-`.
    let dir2 = tempfile::tempdir().unwrap();
    let db2 = dir2.path().join("t.db");
    let root2 = dir2.path().to_str().unwrap().to_string();
    {
        let store = Store::new(db::connect(&db2).unwrap());
        let pid = store.ensure_project(&root2, None).unwrap();
        add(&store, pid, "alpha beta gamma delta");
        add(&store, pid, "alpha beta gamma epsilon");
    }
    let out = Command::new(env!("CARGO_BIN_EXE_tsumugi"))
        .env("TSUMUGI_DB", &db2)
        .args(["--root", &root2, "duplicates"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let line = stdout
        .lines()
        .find(|l| l.contains("<->"))
        .unwrap_or_else(|| panic!("title-only pair expected: {stdout}"));
    assert!(line.contains("body_sim=-"), "{line}");
    assert!(line.contains("bonus=0.00"), "{line}");

    // Out-of-range thresholds are a validation error (exit 2).
    let out = run(&["--min-score", "1.5"]);
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("VALIDATION"), "{stderr}");
}

// The MCP default must match the CLI: archived tasks are compared unless
// `live_only=true` is passed explicitly.
#[test]
fn find_duplicates_mcp_default_includes_archived() {
    use std::io::Write;
    use std::process::Stdio;
    use tsumugi::models::Status;

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let root = dir.path().to_str().unwrap().to_string();
    let (a, b);
    {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(&root, None).unwrap();
        a = add(&store, pid, "alpha beta gamma delta");
        b = add(&store, pid, "alpha beta gamma epsilon");
        store.set_status(pid, &b, Status::Archived, false).unwrap();
    }

    let call = |args: serde_json::Value| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_tsumugi"))
            .env("TSUMUGI_DB", &db)
            .current_dir(&root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        writeln!(
            stdin,
            "{}",
            serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize",
                "params":{"protocolVersion":"2025-11-25","capabilities":{},
                          "clientInfo":{"name":"t","version":"1"}}})
        )
        .unwrap();
        writeln!(
            stdin,
            "{}",
            serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"})
        )
        .unwrap();
        writeln!(
            stdin,
            "{}",
            serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call",
                "params":{"name":"find_duplicates","arguments":args}})
        )
        .unwrap();
        drop(stdin);
        let out = child.wait_with_output().unwrap();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
                if v.get("id").and_then(|x| x.as_i64()) == Some(2) {
                    return v["result"]["content"][0]["text"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();
                }
            }
        }
        String::new()
    };

    let default = call(serde_json::json!({"json": true}));
    assert!(
        default.contains(&a) && default.contains(&b),
        "the default must include the archived member: {default}"
    );

    let live = call(serde_json::json!({"json": true, "live_only": true}));
    assert!(
        !(live.contains(&a) && live.contains(&b)),
        "live_only=true must exclude the archived pair: {live}"
    );
}

// 0.2.9 #024: a shared template title with unrelated bodies is not a
// duplicate; the same title template with the same body still is.
#[test]
fn duplicates_compare_bodies() {
    let (store, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let cfg = SimConfig::default();
    let title_a = "refactor bundle for v382 v389";
    let title_b = "refactor bundle for v372 v381";
    let body_a = "Rewrite the parser lexer and token stream for the parser module";
    let body_b = "Add pagination and sorting to the web list endpoint cache";

    // Title alone is similar enough to be suggested.
    let title_score = similarity(
        &SimInput {
            title: title_a.into(),
            ..Default::default()
        },
        &SimInput {
            title: title_b.into(),
            ..Default::default()
        },
        &cfg,
    );
    assert!(
        title_score >= cfg.suggest_threshold,
        "fixture titles must look similar by title alone: {title_score}"
    );

    let add_with_body = |title: &str, body: &str| {
        store
            .add_task(
                pid,
                title,
                Some(body),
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
    };
    let a = add_with_body(title_a, body_a);
    let b = add_with_body(title_b, body_b);
    let pairs = store
        .find_duplicates(pid, &cfg, cfg.suggest_threshold, usize::MAX, true)
        .unwrap();
    assert!(
        !pairs
            .iter()
            .any(|p| (p.a == a && p.b == b) || (p.a == b && p.b == a)),
        "different bodies must not pair: {pairs:?}"
    );

    // Same body text: the pair is still reported.
    let c = add_with_body("refactor bundle for v392 v399", body_a);
    let pairs = store
        .find_duplicates(pid, &cfg, cfg.suggest_threshold, usize::MAX, true)
        .unwrap();
    let pair = pairs
        .iter()
        .find(|p| (p.a == a && p.b == c) || (p.a == c && p.b == a))
        .unwrap_or_else(|| panic!("matching bodies should still be paired: {pairs:?}"));
    assert!(pair.body_sim.is_some(), "both bodies exist: {pair:?}");
    assert!(pair.title_sim > 0.0, "{pair:?}");
    assert!(pair.score >= cfg.suggest_threshold, "{pair:?}");
    // score must be explainable from the printed fields.
    let body_factor = pair.body_sim.map_or(1.0, f64::sqrt);
    let reconstructed = (pair.title_sim * body_factor + pair.bonus).clamp(0.0, 1.0);
    assert!(
        (reconstructed - pair.score).abs() < 1e-12,
        "printed fields must reconstruct score: {pair:?} -> {reconstructed}"
    );
    let no_body = store
        .find_duplicates(pid, &cfg, 0.0, usize::MAX, true)
        .unwrap();
    assert!(
        no_body.iter().all(|p| p.body_sim.is_some()),
        "all tasks in this test have bodies"
    );
}
