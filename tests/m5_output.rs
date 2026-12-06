// SPDX-License-Identifier: MIT OR Apache-2.0
//! M5: the output contract (json / jsonl / porcelain, fields, paging).

use serde_json::Value;
use tsumugi::output::{self, Mode};

fn rec(id: &str, title: &str, due: Option<&str>) -> output::Record {
    output::record(vec![
        ("id", Value::from(id)),
        ("title", Value::from(title)),
        ("due", due.map(Value::from).unwrap_or(Value::Null)),
    ])
}

// M5-1 / M5-2: json is byte-stable and key order is fixed.
#[test]
fn json_is_stable_and_ordered() {
    let records = vec![rec("1", "a", None), rec("2", "b", Some("2026-01-01"))];
    let a = output::render(Mode::Json, &records, 2, false, &[]);
    let b = output::render(Mode::Json, &records, 2, false, &[]);
    assert_eq!(a, b);
    let value: Value = serde_json::from_str(&a).unwrap();
    assert_eq!(value["v"], 1);
    assert_eq!(value["total"], 2);
    assert_eq!(value["truncated"], false);
    // Key order: id, title, due (declaration order).
    let keys: Vec<&str> = value["records"][0]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(keys, vec!["id", "title", "due"]);
}

// M5-3: --fields projects, and unknown fields are rejected.
#[test]
fn fields_project_and_validate() {
    let records = vec![rec("1", "a", None)];
    let fields = vec!["id".to_string(), "title".to_string()];
    let text = output::render(Mode::Json, &records, 1, false, &fields);
    let value: Value = serde_json::from_str(&text).unwrap();
    let keys: Vec<&str> = value["records"][0]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(keys, vec!["id", "title"]);
    let err = output::validate_fields(&["nope".to_string()], &["id", "title"]).unwrap_err();
    assert_eq!(err.0, "UNKNOWN_FIELD");
    assert!(err.1.contains("id"));
}

// M5-4: jsonl ends with a summary carrying the real total.
#[test]
fn jsonl_summary_has_total() {
    let records = vec![rec("1", "a", None), rec("2", "b", None)];
    let text = output::render(Mode::Jsonl, &records, 7, true, &[]);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "two records + summary");
    let summary: Value = serde_json::from_str(lines[2]).unwrap();
    assert_eq!(summary["summary"], true);
    assert_eq!(summary["total"], 7);
    assert_eq!(summary["truncated"], true);
    let first: Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(first["v"], 1);
}

// M5-5: json errors are a single envelope.
#[test]
fn json_error_envelope() {
    let text =
        output::render_error(Mode::Json, "BLOCKED", "blocked by #2", Some("use force")).unwrap();
    let value: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["v"], 1);
    assert_eq!(value["error"]["code"], "BLOCKED");
    assert_eq!(value["error"]["message"], "blocked by #2");
    assert_eq!(value["error"]["hint"], "use force");
    assert!(output::render_error(Mode::Default, "X", "y", None).is_none());
}

// M5-6: conflicting modes.
#[test]
fn mode_conflict() {
    assert_eq!(
        output::resolve_mode(true, true, false).unwrap_err(),
        "OUTPUT_MODE_CONFLICT"
    );
    assert_eq!(
        output::resolve_mode(false, false, true).unwrap(),
        Mode::Porcelain
    );
    assert_eq!(
        output::resolve_mode(false, false, false).unwrap(),
        Mode::Default
    );
}

// M5-7: null is explicit, never omitted.
#[test]
fn null_is_explicit() {
    let records = vec![rec("1", "a", None)];
    let text = output::render(Mode::Json, &records, 1, false, &[]);
    assert!(text.contains("\"due\":null"), "{text}");
}

// M5-8: porcelain is tab separated with fixed columns and escapes tabs.
#[test]
fn porcelain_columns_and_escaping() {
    let records = vec![output::record(vec![
        ("id", Value::from("1")),
        ("title", Value::from("a\tb")),
    ])];
    let text = output::render(Mode::Porcelain, &records, 1, false, &[]);
    assert_eq!(text, "1\ta\\tb");
}

// M5-14: carriage returns are escaped in porcelain.
#[test]
fn porcelain_escapes_carriage_return() {
    let records = vec![output::record(vec![
        ("id", Value::from("1")),
        ("title", Value::from("a\rb")),
    ])];
    let text = output::render(Mode::Porcelain, &records, 1, false, &[]);
    assert_eq!(text, "1\ta\\rb");
}

// M5-15: offset + limit still report the full total.
#[test]
fn offset_and_limit_report_full_total() {
    let records: Vec<output::Record> = (0..20).map(|i| rec(&i.to_string(), "x", None)).collect();
    let (slice, total, truncated) = output::paginate(records, Some(5), Some(10));
    assert_eq!(total, 20);
    assert_eq!(slice.len(), 5);
    assert!(truncated);
    let text = output::render(Mode::Json, &slice, total, truncated, &[]);
    let value: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["total"], 20);
    assert_eq!(value["truncated"], true);
}

// M5-16: the jsonl summary always carries `summary:true`.
#[test]
fn summary_line_is_flagged() {
    let records = vec![rec("1", "a", None)];
    let text = output::render(Mode::Jsonl, &records, 1, false, &[]);
    let last = text.lines().last().unwrap();
    let value: Value = serde_json::from_str(last).unwrap();
    assert_eq!(value["summary"], true);
}

// M5-13: stored args keys are sorted (byte-stable across preserve_order).
#[test]
fn args_keys_are_sorted() {
    let args = serde_json::json!({"title": "t", "limit": 5, "code": "X"});
    let normalized = tsumugi::errors::normalize_args(&args).unwrap().json;
    assert_eq!(normalized, r#"{"code":"X","limit":5,"title":"t"}"#);
}
