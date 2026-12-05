//! M5: the output contract (json / jsonl / porcelain, fields, paging).

use serde_json::Value;
use tsumugi::output::{self, Mode};

fn rec(id: &str, title: &str, due: Option<&str>) -> output::Record {
    output::record(vec![
        ("id", Value::from(id)),
        ("title", Value::from(title)),
        (
            "due",
            due.map(Value::from).unwrap_or(Value::Null),
        ),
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
    let keys: Vec<&str> = value["records"][0].as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys, vec!["id", "title", "due"]);
}

// M5-3: --fields projects, and unknown fields are rejected.
#[test]
fn fields_project_and_validate() {
    let records = vec![rec("1", "a", None)];
    let fields = vec!["id".to_string(), "title".to_string()];
    let text = output::render(Mode::Json, &records, 1, false, &fields);
    let value: Value = serde_json::from_str(&text).unwrap();
    let keys: Vec<&str> = value["records"][0].as_object().unwrap().keys().map(String::as_str).collect();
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
    let text = output::render_error(Mode::Json, "BLOCKED", "blocked by #2", Some("use force")).unwrap();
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
    assert_eq!(output::resolve_mode(true, true, false).unwrap_err(), "OUTPUT_MODE_CONFLICT");
    assert_eq!(output::resolve_mode(false, false, true).unwrap(), Mode::Porcelain);
    assert_eq!(output::resolve_mode(false, false, false).unwrap(), Mode::Default);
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

// M5-9: limit / offset drive total and truncated.
#[test]
fn paginate_reports_total_and_truncated() {
    let records = vec![rec("1", "a", None), rec("2", "b", None), rec("3", "c", None)];
    let (slice, total, truncated) = output::paginate(records.clone(), Some(2), None);
    assert_eq!(total, 3);
    assert_eq!(slice.len(), 2);
    assert!(truncated);
    let (slice, total, truncated) = output::paginate(records.clone(), None, Some(1));
    assert_eq!(total, 3);
    assert_eq!(slice.len(), 2);
    assert!(truncated);
    let (slice, total, truncated) = output::paginate(records, Some(10), None);
    assert_eq!(total, 3);
    assert_eq!(slice.len(), 3);
    assert!(!truncated);
}
