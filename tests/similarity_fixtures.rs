// SPDX-License-Identifier: MIT OR Apache-2.0
//! Similarity thresholds are validated against the fixture corpus (spec 5).

use serde::Deserialize;
use tsumugi::similarity::{similarity, SimConfig, SimInput};

#[derive(Debug, Deserialize)]
struct Row {
    a: String,
    b: String,
    same_file: bool,
    label: String,
}

fn load() -> Vec<Row> {
    let text = std::fs::read_to_string("tests/fixtures/similarity.jsonl")
        .expect("fixture corpus must exist");
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("valid fixture line"))
        .collect()
}

fn score(row: &Row, cfg: &SimConfig) -> f64 {
    let mut a = SimInput {
        title: row.a.clone(),
        ..Default::default()
    };
    let mut b = SimInput {
        title: row.b.clone(),
        ..Default::default()
    };
    if row.same_file {
        let file = "f".to_string();
        a.files.insert(file.clone());
        b.files.insert(file);
    }
    similarity(&a, &b, cfg)
}

fn metrics(rows: &[Row], cfg: &SimConfig) -> (f64, f64) {
    let (mut tp, mut fp, mut missing) = (0, 0, 0);
    for row in rows {
        let positive = row.label != "diff";
        let predicted = score(row, cfg) >= cfg.suggest_threshold;
        match (predicted, positive) {
            (true, true) => tp += 1,
            (true, false) => fp += 1,
            (false, true) => missing += 1,
            (false, false) => {}
        }
    }
    let precision = tp as f64 / (tp + fp).max(1) as f64;
    let recall = tp as f64 / (tp + missing).max(1) as f64;
    (precision, recall)
}

#[test]
fn fixture_corpus_is_well_formed() {
    let rows = load();
    assert!(rows.len() >= 30, "want >= 30 fixtures, got {}", rows.len());
    let dup = rows.iter().filter(|r| r.label == "dup").count();
    let near = rows.iter().filter(|r| r.label == "near").count();
    let diff = rows.iter().filter(|r| r.label == "diff").count();
    assert!(
        dup >= 12 && near >= 8 && diff >= 5,
        "bad mix: dup={dup} near={near} diff={diff}"
    );
}

#[test]
fn reversal_pairs_stay_below_auto_threshold() {
    // Guards against lowering `auto` until a reversal (add <-> remove) would be
    // auto-merged by mistake. Reversal pairs are the lexical near-identical ones.
    let cfg = SimConfig::default();
    let reversals = [
        (
            "add logging to the parser",
            "remove logging from the parser",
        ),
        ("enable the feature flag", "disable the feature flag"),
        ("increase the retry count", "decrease the retry count"),
        ("sort the list ascending", "sort the list descending"),
        ("start the background worker", "stop the background worker"),
        (
            "open the database connection",
            "close the database connection",
        ),
    ];
    for (a, b) in reversals {
        let input_a = SimInput {
            title: a.into(),
            ..Default::default()
        };
        let input_b = SimInput {
            title: b.into(),
            ..Default::default()
        };
        let score = similarity(&input_a, &input_b, &cfg);
        assert!(
            score < cfg.auto_threshold,
            "reversal {a:?} <> {b:?} scored {score:.3} >= auto {}",
            cfg.auto_threshold
        );
    }
}

#[test]
fn threshold_meets_precision_recall() {
    let rows = load();

    // Diagnostic table: pick the threshold with the best F1 among those that
    // satisfy the gate (recall >= 0.8 and precision >= 0.7).
    let mut best = (0.0f64, 0.0f64, 0.0f64, 0.0f64); // (f1, p, r, t)
    let mut t = 0.30f64;
    while t <= 0.90 + 1e-9 {
        let probe = SimConfig {
            suggest_threshold: t,
            ..SimConfig::default()
        };
        let (p, r) = metrics(&rows, &probe);
        if r >= 0.8 && p >= 0.7 {
            let f1 = 2.0 * p * r / (p + r);
            println!("t={t:.2} p={p:.3} r={r:.3} f1={f1:.3}");
            if f1 > best.0 {
                best = (f1, p, r, t);
            }
        }
        t += 0.02;
    }
    println!(
        "BEST f1={:.3} p={:.3} r={:.3} @ t={:.2}",
        best.0, best.1, best.2, best.3
    );

    let cfg = SimConfig::default();
    let (precision, recall) = metrics(&rows, &cfg);
    println!(
        "chosen suggest={:.2} precision={precision:.3} recall={recall:.3}",
        cfg.suggest_threshold
    );
    assert!(recall >= 0.8, "recall {recall:.3} < 0.8");
    assert!(precision >= 0.7, "precision {precision:.3} < 0.7");
}
