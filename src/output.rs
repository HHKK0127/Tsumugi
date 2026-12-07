// SPDX-License-Identifier: MIT OR Apache-2.0
//! M5 output contract: `--json` / `--jsonl` / `--porcelain`, `--fields`,
//! `--limit` / `--offset`.
//!
//! Every renderer keeps the default (human) output byte-identical; the
//! structured modes share one record shape so agents never parse prose.
//! Records are `serde_json::Map`s, which preserve insertion order (the
//! `preserve_order` feature), so key order is the struct's declaration order.

use serde_json::{Map, Value};

/// The current output contract version.
pub const VERSION: u64 = 1;

/// How a command should format its result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Default,
    Json,
    Jsonl,
    Porcelain,
}

impl Mode {
    pub fn is_structured(self) -> bool {
        self != Mode::Default
    }
    /// True for the modes that wrap errors in JSON.
    pub fn is_json_like(self) -> bool {
        matches!(self, Mode::Json | Mode::Jsonl)
    }
}

/// Resolve the output mode; more than one of json/jsonl/porcelain is a conflict.
pub fn resolve_mode(json: bool, jsonl: bool, porcelain: bool) -> Result<Mode, String> {
    let chosen = [json, jsonl, porcelain].iter().filter(|b| **b).count();
    if chosen > 1 {
        return Err("OUTPUT_MODE_CONFLICT".to_string());
    }
    Ok(if json {
        Mode::Json
    } else if jsonl {
        Mode::Jsonl
    } else if porcelain {
        Mode::Porcelain
    } else {
        Mode::Default
    })
}

/// A single structured record. Build with [`record`] to keep key order stable.
pub type Record = Map<String, Value>;

/// Build a record from ordered `(key, value)` pairs.
pub fn record(pairs: Vec<(&str, Value)>) -> Record {
    let mut map = Map::new();
    for (key, value) in pairs {
        map.insert(key.to_string(), value);
    }
    map
}

/// JSON null (kept explicit, never omitted).
pub fn null() -> Value {
    Value::Null
}

/// Validate requested `--fields` against the known set.
pub fn validate_fields(fields: &[String], valid: &[&str]) -> Result<(), (String, String)> {
    for field in fields {
        if !valid.contains(&field.as_str()) {
            return Err((
                "UNKNOWN_FIELD".to_string(),
                format!("valid fields: {}", valid.join(", ")),
            ));
        }
    }
    Ok(())
}

/// Apply `--limit` / `--offset`, returning the slice, the full total, and
/// whether the returned slice is smaller than `total`.
pub fn paginate(
    records: Vec<Record>,
    limit: Option<usize>,
    offset: Option<usize>,
) -> (Vec<Record>, usize, bool) {
    let total = records.len();
    let offset = offset.unwrap_or(0);
    let mut slice: Vec<Record> = records.into_iter().skip(offset).collect();
    if let Some(limit) = limit {
        slice.truncate(limit);
    }
    // `truncated` means "there is more after this page", so it must count the
    // skipped rows: `offset + slice.len() < total`.
    let truncated = offset + slice.len() < total;
    (slice, total, truncated)
}

/// Project a record onto `fields` (in the requested order).
fn project(record: &Record, fields: &[String]) -> Record {
    let mut out = Map::new();
    for field in fields {
        let value = record.get(field).cloned().unwrap_or(Value::Null);
        out.insert(field.clone(), value);
    }
    out
}

/// Render records in the chosen mode. `fields` selects/orders columns.
pub fn render(
    mode: Mode,
    records: &[Record],
    total: usize,
    truncated: bool,
    fields: &[String],
) -> String {
    match mode {
        Mode::Default => String::new(), // callers keep their own default output
        Mode::Json => {
            let projected: Vec<Record> = records
                .iter()
                .map(|r| {
                    if fields.is_empty() {
                        r.clone()
                    } else {
                        project(r, fields)
                    }
                })
                .collect();
            let mut root = Map::new();
            root.insert("v".to_string(), Value::from(VERSION));
            root.insert("total".to_string(), Value::from(total));
            root.insert("truncated".to_string(), Value::Bool(truncated));
            root.insert(
                "records".to_string(),
                Value::Array(projected.into_iter().map(Value::Object).collect()),
            );
            Value::Object(root).to_string()
        }
        Mode::Jsonl => {
            let mut lines: Vec<String> = records
                .iter()
                .map(|r| {
                    let projected = if fields.is_empty() {
                        r.clone()
                    } else {
                        project(r, fields)
                    };
                    let mut with_v = Map::new();
                    with_v.insert("v".to_string(), Value::from(VERSION));
                    for (k, val) in projected {
                        with_v.insert(k, val);
                    }
                    Value::Object(with_v).to_string()
                })
                .collect();
            let mut summary = Map::new();
            summary.insert("v".to_string(), Value::from(VERSION));
            summary.insert("summary".to_string(), Value::Bool(true));
            summary.insert("total".to_string(), Value::from(total));
            summary.insert("truncated".to_string(), Value::Bool(truncated));
            lines.push(Value::Object(summary).to_string());
            lines.join("\n")
        }
        Mode::Porcelain => {
            let columns: Vec<String> = if fields.is_empty() {
                records
                    .first()
                    .map(|r| r.keys().cloned().collect())
                    .unwrap_or_default()
            } else {
                fields.to_vec()
            };
            let escape = |s: &str| {
                s.replace('\\', "\\\\")
                    .replace('\t', "\\t")
                    .replace('\r', "\\r")
                    .replace('\n', "\\n")
            };
            records
                .iter()
                .map(|r| {
                    columns
                        .iter()
                        .map(|c| match r.get(c) {
                            Some(Value::String(s)) => escape(s),
                            Some(Value::Null) | None => String::new(),
                            Some(other) => escape(&other.to_string()),
                        })
                        .collect::<Vec<_>>()
                        .join("\t")
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
    }
}

/// A structured error envelope for json/jsonl modes, or `None` for default.
pub fn render_error(mode: Mode, code: &str, message: &str, hint: Option<&str>) -> Option<String> {
    if !mode.is_json_like() {
        return None;
    }
    let mut error = Map::new();
    error.insert("code".to_string(), Value::from(code));
    error.insert("message".to_string(), Value::from(message));
    error.insert(
        "hint".to_string(),
        hint.map(Value::from).unwrap_or(Value::Null),
    );
    let mut root = Map::new();
    root.insert("v".to_string(), Value::from(VERSION));
    root.insert("error".to_string(), Value::Object(error));
    Some(Value::Object(root).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn records(n: usize) -> Vec<Record> {
        (0..n)
            .map(|i| {
                let mut m = Map::new();
                m.insert("i".to_string(), Value::from(i as u64));
                m
            })
            .collect()
    }

    #[test]
    fn paginate_truncated_counts_the_offset() {
        // offset + slice.len() == total: nothing remains, so not truncated.
        let (slice, total, truncated) = paginate(records(10), Some(10), Some(5));
        assert_eq!(total, 10);
        assert_eq!(slice.len(), 5);
        assert!(!truncated, "offset 5 + 5 == total, nothing more");

        // A real cut.
        let (slice, _, truncated) = paginate(records(10), Some(3), Some(5));
        assert_eq!(slice.len(), 3);
        assert!(truncated);

        // Offset at the end: empty, not truncated.
        let (slice, _, truncated) = paginate(records(10), Some(10), Some(10));
        assert!(slice.is_empty());
        assert!(!truncated);

        // No limit: never truncated.
        let (slice, _, truncated) = paginate(records(4), None, Some(1));
        assert_eq!(slice.len(), 3);
        assert!(!truncated);
    }
}
