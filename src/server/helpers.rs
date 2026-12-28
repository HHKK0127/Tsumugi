// SPDX-License-Identifier: MIT OR Apache-2.0
//! Shared server helpers: results, errors, state records, preview tokens.

use super::*;

pub(super) fn text_result(text: impl Into<String>) -> Result<CallToolResult, McpError> {
    Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
}

/// A success result that also carries `structuredContent` (the post-mutation
/// `version`, so the caller can continue without re-reading).
pub(super) fn text_result_with(
    text: impl Into<String>,
    structured: serde_json::Value,
) -> Result<CallToolResult, McpError> {
    let mut result = CallToolResult::success(vec![ContentBlock::text(text)]);
    result.structured_content = Some(structured);
    Ok(result)
}

/// Canonical JSON of the request arguments that shape the write, so the
/// plan_token covers every input (not only what the preview text prints).
/// Transport/presentation fields are dropped so a dry run and its apply hash
/// the same request.
pub(super) fn args_fingerprint<T: serde::Serialize>(args: &T) -> String {
    let mut value = serde_json::to_value(args).unwrap_or(serde_json::Value::Null);
    if let Some(map) = value.as_object_mut() {
        for key in [
            "dry_run",
            "apply",
            "plan_token",
            "project",
            "json",
            "quiet",
            "yes",
        ] {
            map.remove(key);
        }
        // Canonicalize deprecated aliases before hashing: old `task_id: "1"`
        // and new `task_ids: ["1"]` (and `note`/`body`) must hash identically.
        if let Some(old) = map.remove("task_id") {
            if !old.is_null() && matches!(map.get("task_ids"), None | Some(serde_json::Value::Null))
            {
                let ids = match old {
                    serde_json::Value::String(s) => vec![serde_json::Value::String(s)],
                    serde_json::Value::Array(a) => a,
                    other => vec![other],
                };
                map.insert("task_ids".to_string(), serde_json::Value::Array(ids));
            }
        }
        if let Some(old) = map.remove("note") {
            if !old.is_null() && matches!(map.get("body"), None | Some(serde_json::Value::Null)) {
                map.insert("body".to_string(), old);
            }
        }
        normalize_fingerprint_ids(&mut value);
        canonicalize_json_keys(&mut value);
    }
    serde_json::to_string(&value).unwrap_or_default()
}

/// Task-id fields accept `1`, `#1`, `t#1`, and zero-padded spellings; hash
/// the canonical id so equivalent dry-run/apply requests get the same token.
fn normalize_fingerprint_ids(value: &mut serde_json::Value) {
    let Some(map) = value.as_object_mut() else {
        return;
    };
    for (key, child) in map.iter_mut() {
        if matches!(
            key.as_str(),
            "task_ids"
                | "task_id"
                | "merge_ids"
                | "keep_id"
                | "parent_id"
                | "blocks"
                | "blockers_add"
                | "blockers_remove"
                | "relates_add"
                | "relates_remove"
                | "supersedes"
        ) {
            normalize_id_value(child);
        }
    }
}

fn normalize_id_value(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::String(text) => *text = crate::id::clean(text),
        serde_json::Value::Array(items) => {
            for item in items {
                normalize_id_value(item);
            }
        }
        serde_json::Value::Object(map) => {
            for child in map.values_mut() {
                normalize_id_value(child);
            }
        }
        _ => {}
    }
}

fn canonicalize_json_keys(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            let entries = std::mem::take(map);
            let mut sorted: Vec<(String, serde_json::Value)> = entries.into_iter().collect();
            sorted.sort_by(|a, b| a.0.cmp(&b.0));
            for (key, mut child) in sorted {
                canonicalize_json_keys(&mut child);
                map.insert(key, child);
            }
        }
        serde_json::Value::Array(values) => {
            for child in values {
                canonicalize_json_keys(child);
            }
        }
        _ => {}
    }
}

/// Resolve the new `task_ids` array or the deprecated `task_id` string.
/// Both together (even with an empty array) are rejected; the old alias emits
/// `deprecated: task_id -> task_ids`.
pub(super) fn resolve_task_ids(
    store: &Store,
    task_ids: Option<&[String]>,
    task_id: Option<&str>,
) -> Result<Vec<String>, &'static str> {
    match (task_ids, task_id) {
        (Some(_), Some(_)) => Err("task_id and task_ids cannot be combined"),
        (Some(ids), None) => {
            if ids.is_empty() {
                Err("task_ids must not be empty")
            } else {
                Ok(ids.to_vec())
            }
        }
        (None, Some(old)) => {
            store.warn_deprecated("task_id", "task_ids");
            Ok(vec![old.to_string()])
        }
        (None, None) => Err("task_ids is required"),
    }
}

/// Resolve a single-target tool's id (`task_ids` must contain exactly one).
pub(super) fn resolve_single_task_id(
    store: &Store,
    task_ids: Option<&[String]>,
    task_id: Option<&str>,
) -> Result<String, &'static str> {
    let mut ids = resolve_task_ids(store, task_ids, task_id)?;
    if ids.len() != 1 {
        return Err("task_ids must contain exactly one task id");
    }
    Ok(ids.remove(0))
}

/// Optional single-task filter (activity): no field means no filter.
pub(super) fn resolve_optional_single_task_id(
    store: &Store,
    task_ids: Option<&[String]>,
    task_id: Option<&str>,
) -> Result<Option<String>, &'static str> {
    if task_ids.is_none() && task_id.is_none() {
        return Ok(None);
    }
    let mut ids = resolve_task_ids(store, task_ids, task_id)?;
    if ids.len() != 1 {
        return Err("task_ids must contain exactly one task id");
    }
    Ok(Some(ids.remove(0)))
}

/// Resolve the new `body` string or the deprecated `note` string. Both
/// together are rejected; the old alias emits `deprecated: note -> body`.
pub(super) fn resolve_body(
    store: &Store,
    body: Option<&str>,
    note: Option<&str>,
) -> Result<Option<String>, &'static str> {
    match (body, note) {
        (Some(_), Some(_)) => Err("note and body cannot be combined"),
        (Some(body), None) => Ok(Some(body.to_string())),
        (None, Some(note)) => {
            store.warn_deprecated("note", "body");
            Ok(Some(note.to_string()))
        }
        (None, None) => Ok(None),
    }
}

/// Build a protocol-error message for invalid tool arguments. On top of
/// serde's message, list every unexpected key, required fields missing from
/// the request, and a compact type signature derived from the tool's schema.
pub(super) fn invalid_params_message<T>(
    value: &serde_json::Value,
    error: &serde_json::Error,
) -> String
where
    T: schemars::JsonSchema + serde::de::DeserializeOwned,
{
    let original = error.to_string();
    let mut unexpected = Vec::new();
    let mut probe = value.clone();
    for _ in 0..32 {
        match serde_json::from_value::<T>(probe.clone()) {
            Ok(_) => break,
            Err(err) => {
                let message = err.to_string();
                let Some(field) = unknown_field_name(&message) else {
                    break;
                };
                if unexpected.contains(&field) {
                    break;
                }
                let Some(map) = probe.as_object_mut() else {
                    break;
                };
                if map.remove(&field).is_none() {
                    break;
                }
                unexpected.push(field);
            }
        }
    }
    let schema =
        serde_json::to_value(schemars::SchemaGenerator::default().into_root_schema_for::<T>()).ok();
    let missing = missing_required_fields(value, schema.as_ref());
    let expected = schema.as_ref().and_then(expected_schema_expression);

    let mut out = format!("INVALID_PARAMS: {original}");
    if !unexpected.is_empty() {
        out.push_str(&format!(
            "\n- unexpected: {}",
            unexpected
                .iter()
                .map(|field| format!("`{field}`"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    let missing_already_reported = unexpected.is_empty() && original.contains("missing field");
    if !missing.is_empty() && !missing_already_reported {
        out.push_str(&format!(
            "\n- missing: {}",
            missing
                .iter()
                .map(|field| format!("`{field}`"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if let Some(expected) = expected {
        out.push_str(&format!("\nExpected: {expected}"));
    }
    out
}

fn unknown_field_name(message: &str) -> Option<String> {
    let rest = message.split("unknown field `").nth(1)?;
    let name = rest.split('`').next()?;
    if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}

fn missing_required_fields(
    value: &serde_json::Value,
    schema: Option<&serde_json::Value>,
) -> Vec<String> {
    let Some(required) = schema
        .and_then(|schema| schema.get("required"))
        .and_then(|required| required.as_array())
    else {
        return Vec::new();
    };
    let Some(provided) = value.as_object() else {
        return Vec::new();
    };
    required
        .iter()
        .filter_map(|field| field.as_str())
        .filter(|field| !provided.contains_key(*field))
        .map(str::to_string)
        .collect()
}

fn expected_schema_expression(schema: &serde_json::Value) -> Option<String> {
    let properties = schema.get("properties")?.as_object()?;
    let required: Vec<&str> = schema
        .get("required")
        .and_then(|required| required.as_array())
        .map(|required| required.iter().filter_map(|field| field.as_str()).collect())
        .unwrap_or_default();
    let fields: Vec<String> = properties
        .iter()
        .map(|(name, property)| {
            let is_required = required.contains(&name.as_str());
            let mut ty = schema_type_name(property);
            if !is_required && property_allows_null(property) {
                ty = ty.trim_end_matches(" | null").to_string();
            }
            format!("{name}{}: {ty}", if is_required { "" } else { "?" })
        })
        .collect();
    Some(format!("{{ {} }}", fields.join("; ")))
}

fn property_allows_null(property: &serde_json::Value) -> bool {
    match property.get("type") {
        Some(serde_json::Value::String(ty)) => ty == "null",
        Some(serde_json::Value::Array(types)) => types.iter().any(|ty| ty == "null"),
        _ => false,
    }
}

fn schema_type_name(property: &serde_json::Value) -> String {
    let types: Vec<&str> = match property.get("type") {
        Some(serde_json::Value::String(ty)) => vec![ty.as_str()],
        Some(serde_json::Value::Array(types)) => {
            types.iter().filter_map(|ty| ty.as_str()).collect()
        }
        _ => Vec::new(),
    };
    let nullable = types.contains(&"null");
    let non_null: Vec<&str> = types.into_iter().filter(|ty| *ty != "null").collect();
    let base = match non_null.as_slice() {
        [ty] => match *ty {
            "array" => format!(
                "{}[]",
                property
                    .get("items")
                    .map(schema_type_name)
                    .unwrap_or_else(|| "unknown".to_string())
            ),
            "integer" | "number" => "number".to_string(),
            "boolean" => "boolean".to_string(),
            other => other.to_string(),
        },
        [] if nullable => "null".to_string(),
        [] => "unknown".to_string(),
        many => many.join(" | "),
    };
    if nullable && !base.contains("null") {
        format!("{base} | null")
    } else {
        base
    }
}

/// Token for a preview-based dry run: the rendered preview lines, the request
/// inputs, the project and the versions of the target tasks.
pub(super) fn preview_token(
    project_id: i64,
    versions: &[i64],
    lines: &[String],
    inputs: &str,
) -> String {
    let body = format!("{}\n--inputs--\n{inputs}", lines.join("\n"));
    crate::plan::token(project_id, versions, &body)
}

/// Token for a plan-based dry run: the rendered plan plus the request inputs.
pub(super) fn plan_token_with_inputs(
    project_id: i64,
    versions: &[i64],
    rendered: &str,
    inputs: &str,
) -> String {
    let body = format!("{rendered}\n--inputs--\n{inputs}");
    crate::plan::token(project_id, versions, &body)
}

/// Versions of `ids` in order (`-1` for a missing row), for `plan_token`.
pub(super) fn versions_of(
    store: &Store,
    project_id: i64,
    ids: &[String],
) -> Result<Vec<i64>, McpError> {
    let states = store.task_states(project_id, ids).map_err(internal)?;
    Ok(ids
        .iter()
        .map(|id| {
            states
                .iter()
                .find(|state| &state.id == id)
                .map(|state| state.version)
                .unwrap_or(-1)
        })
        .collect())
}

/// Versions of every task in the project (for whole-ledger tools).
pub(super) fn all_versions(store: &Store, project_id: i64) -> Result<Vec<i64>, McpError> {
    let tasks = store
        .list_tasks(project_id, None, None, true, None, true)
        .map_err(internal)?;
    Ok(tasks.iter().map(|task| task.version).collect())
}

/// A preview dry-run result: the rendered preview plus `structuredContent`
/// with `dry_run` and `plan_token`.
pub(super) fn dry_run_result(
    project_id: i64,
    lines: Vec<String>,
    token: String,
) -> Result<CallToolResult, McpError> {
    let text = crate::plan::render(&crate::plan::preview(project_id, lines));
    text_result_with(text, json!({ "dry_run": true, "plan_token": token }))
}

/// A plan-based dry-run result: the rendered plan plus `structuredContent`
/// with `dry_run` and `plan_token`.
pub(super) fn dry_run_plan_result(
    rendered: String,
    token: String,
) -> Result<CallToolResult, McpError> {
    text_result_with(rendered, json!({ "dry_run": true, "plan_token": token }))
}

/// Refuse an apply whose `plan_token` does not match the recomputed token
/// (`PLAN_TOKEN_MISMATCH`, zero writes). `None` when it matches or is omitted.
pub(super) fn plan_token_mismatch(
    expected: &Option<String>,
    actual: &str,
) -> Option<Result<CallToolResult, McpError>> {
    let expected = expected.as_deref()?;
    if expected == actual {
        return None;
    }
    Some(error_result_details(
        "PLAN_TOKEN_MISMATCH",
        &format!(
            "the state or arguments changed since the dry run (expected {expected}, now {actual})"
        ),
        Some("re-run with dry_run=true and pass the new plan_token"),
        json!({ "expected": expected, "actual": actual }),
    ))
}

/// `{"id","display_id","version","status"}` for one task (or `{"id"}` if gone).
pub(super) fn state_single(
    store: &Store,
    project_id: i64,
    id: &str,
) -> Result<serde_json::Value, McpError> {
    let rows = store
        .task_states(project_id, &[id.to_string()])
        .map_err(internal)?;
    Ok(match rows.into_iter().next() {
        Some(task) => state_record(&task.id, &task.status, task.version),
        None => json!({ "id": id }),
    })
}

/// One task as `{"id","display_id","version","status"}`.
pub(super) fn state_record(id: &str, status: &str, version: i64) -> serde_json::Value {
    json!({
        "id": id,
        "display_id": crate::id::display_id(id),
        "version": version,
        "status": status,
    })
}

/// `{"tasks":[{"id","display_id","version","status"},...],"count":N}`.
pub(super) fn state_many(
    store: &Store,
    project_id: i64,
    ids: &[String],
) -> Result<serde_json::Value, McpError> {
    let rows = store.task_states(project_id, ids).map_err(internal)?;
    let tasks: Vec<serde_json::Value> = rows
        .iter()
        .map(|task| state_record(&task.id, &task.status, task.version))
        .collect();
    let count = tasks.len();
    Ok(json!({ "tasks": tasks, "count": count }))
}

/// Like `state_many`, but each row carries `deleted` (soft delete does not
/// change `status`, so `delete_task` / `restore_task` need it).
pub(super) fn state_many_deleted(
    store: &Store,
    project_id: i64,
    ids: &[String],
) -> Result<serde_json::Value, McpError> {
    let rows = store.task_states(project_id, ids).map_err(internal)?;
    let tasks: Vec<serde_json::Value> = rows
        .iter()
        .map(|task| {
            let mut record = state_record(&task.id, &task.status, task.version);
            record["deleted"] = serde_json::Value::Bool(task.deleted_at.is_some());
            record
        })
        .collect();
    let count = tasks.len();
    Ok(json!({ "tasks": tasks, "count": count }))
}

/// The keep task first (`role:"keep"`), then each merged source
/// (`role:"source"`), so the caller knows which row survives.
pub(super) fn state_merge(
    store: &Store,
    project_id: i64,
    keep: &str,
    sources: &[String],
) -> Result<serde_json::Value, McpError> {
    let mut ids = vec![keep.to_string()];
    ids.extend(sources.iter().cloned());
    let rows = store.task_states(project_id, &ids).map_err(internal)?;
    let tasks: Vec<serde_json::Value> = rows
        .iter()
        .map(|task| {
            let mut record = state_record(&task.id, &task.status, task.version);
            record["role"] =
                serde_json::Value::from(if task.id == keep { "keep" } else { "source" });
            record
        })
        .collect();
    let count = tasks.len();
    Ok(json!({ "tasks": tasks, "count": count }))
}

/// Purged rows are gone, so only the count is meaningful.
pub(super) fn state_purged(purged: usize) -> serde_json::Value {
    json!({ "tasks": [], "count": purged })
}

/// Map a `plan::commit` error to a coded result. A message that starts with an
/// uppercase `CODE: ` (e.g. `VERSION_CONFLICT: ...`) uses that code; anything
/// else is `INTERNAL`. The fallback must be the catch-all: a prefix-less
/// message is an unexpected error, and guessing a "helpful" code (e.g.
/// `VALIDATION`) would mislabel it. Callers that mean a specific code carry it
/// in the message (see `plan::update` / `apply::commit`).
pub(super) fn commit_error(err: &anyhow::Error) -> Result<CallToolResult, McpError> {
    match err.downcast_ref::<crate::coded::CodedError>() {
        Some(coded) => error_result_details(coded.code, &coded.message, None, json!({})),
        None => error_result_details("INTERNAL", &format!("{err}"), None, json!({})),
    }
}

/// An error result that also carries the M5 structured envelope (with
/// `details`) in `structuredContent`, so an agent can act without a second
/// call (B7-1).
pub(super) fn error_result_details(
    code: &str,
    message: &str,
    hint: Option<&str>,
    details: serde_json::Value,
) -> Result<CallToolResult, McpError> {
    let text = match hint {
        Some(hint) => format!("error: {code}: {message} ({hint})"),
        None => format!("error: {code}: {message}"),
    };
    let mut error = serde_json::Map::new();
    error.insert("code".to_string(), serde_json::Value::from(code));
    error.insert("message".to_string(), serde_json::Value::from(message));
    error.insert(
        "hint".to_string(),
        hint.map(serde_json::Value::from)
            .unwrap_or(serde_json::Value::Null),
    );
    error.insert("details".to_string(), details);
    let mut root = serde_json::Map::new();
    root.insert(
        "v".to_string(),
        serde_json::Value::from(crate::output::VERSION),
    );
    root.insert("error".to_string(), serde_json::Value::Object(error));
    let mut result = CallToolResult::error(vec![ContentBlock::text(text)]);
    result.structured_content = Some(serde_json::Value::Object(root));
    Ok(result)
}

/// A task as an ordered M5 output record (used by the `json` modes).
pub(super) fn task_record(task: &crate::models::Task) -> crate::output::Record {
    use serde_json::Value;
    crate::output::record(vec![
        ("id", Value::from(task.id.clone())),
        ("title", Value::from(task.title.clone())),
        ("status", Value::from(task.status.clone())),
        ("priority", Value::from(task.priority.clone())),
        (
            "due",
            task.due.clone().map(Value::from).unwrap_or(Value::Null),
        ),
        (
            "assignee",
            task.assignee
                .clone()
                .map(Value::from)
                .unwrap_or(Value::Null),
        ),
        (
            "parent_id",
            task.parent_id
                .clone()
                .map(Value::from)
                .unwrap_or(Value::Null),
        ),
        ("tags", Value::from(task.tags.clone())),
        ("created_at", Value::from(task.created_at.clone())),
        ("updated_at", Value::from(task.updated_at.clone())),
        (
            "completed_at",
            task.completed_at
                .clone()
                .map(Value::from)
                .unwrap_or(Value::Null),
        ),
        ("version", Value::from(task.version)),
    ])
}

/// A `ready` row: the task record plus optional `deferred` / `context_only`
/// markers. Without the markers it is byte-identical to `task_record`.
pub(super) fn ready_record(
    task: &crate::models::Task,
    context_only: bool,
    with_deferred: bool,
    deferred: bool,
) -> crate::output::Record {
    use serde_json::Value;
    let mut record = task_record(task);
    if with_deferred {
        record.insert("deferred".to_string(), Value::from(deferred));
    }
    if context_only {
        record.insert("context_only".to_string(), Value::from(true));
    }
    record
}

/// The `why` reasons of a task as `{code, task_id?}` JSON objects (B6-2).
pub(super) fn why_values(
    store: &crate::store::Store,
    project_id: i64,
    id: &str,
    now: &str,
) -> Vec<serde_json::Value> {
    store
        .why_for(project_id, id, now)
        .unwrap_or_default()
        .into_iter()
        .map(|reason| {
            let mut map = serde_json::Map::new();
            map.insert("code".to_string(), serde_json::Value::from(reason.code));
            if let Some(task_id) = reason.task_id {
                map.insert("task_id".to_string(), serde_json::Value::from(task_id));
            }
            if let Some(reason) = reason.reason {
                map.insert("reason".to_string(), serde_json::Value::from(reason));
            }
            serde_json::Value::Object(map)
        })
        .collect()
}

/// A `stats` row: one `(dimension, key, count)`.
pub(super) fn stats_record(dimension: &str, key: &str, count: i64) -> crate::output::Record {
    use serde_json::Value;
    crate::output::record(vec![
        ("dimension", Value::from(dimension)),
        ("key", Value::from(key)),
        ("count", Value::from(count)),
    ])
}

/// Flatten a task tree into M5 records (parents first).
pub(super) fn flatten_records(tasks: &[crate::models::Task], out: &mut Vec<crate::output::Record>) {
    for task in tasks {
        out.push(task_record(task));
        flatten_records(&task.children, out);
    }
}

/// Like [`flatten_records`], but each record gains `ready` and `why`.
pub(super) fn flatten_records_why(
    store: &crate::store::Store,
    project_id: i64,
    tasks: &[crate::models::Task],
    now: &str,
    out: &mut Vec<crate::output::Record>,
) {
    for task in tasks {
        let reasons = why_values(store, project_id, &task.id, now);
        let mut record = task_record(task);
        record.insert(
            "ready".to_string(),
            serde_json::Value::Bool(task.status == "todo" && reasons.is_empty()),
        );
        record.insert("why".to_string(), serde_json::Value::Array(reasons));
        out.push(record);
        flatten_records_why(store, project_id, &task.children, now, out);
    }
}

/// The first text block of a tool result (used for error logging).
pub(super) fn first_text(result: &CallToolResult) -> Option<String> {
    result.content.iter().find_map(|block| match block {
        ContentBlock::Text(text) => Some(text.text.clone()),
        _ => None,
    })
}

/// Pull a task id out of tool arguments, if one is obviously present.
pub(super) fn extract_task_id(args: Option<&serde_json::Value>) -> Option<String> {
    let map = args?.as_object()?;
    for key in ["task_id", "keep_id", "id", "parent_id"] {
        if let Some(value) = map.get(key).and_then(|v| v.as_str()) {
            return Some(value.to_string());
        }
    }
    for key in ["task_ids", "merge_ids"] {
        if let Some(value) = map
            .get(key)
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
        {
            if let Some(s) = value.as_str() {
                return Some(s.to_string());
            }
        }
    }
    None
}

/// True when the caller asked for machine-readable JSON output.
pub(super) fn wants_json(format: &Option<String>) -> bool {
    format
        .as_deref()
        .map(|value| value.eq_ignore_ascii_case("json"))
        .unwrap_or(false)
}

/// Unexpected failures surface as protocol errors.
pub(super) fn internal(err: anyhow::Error) -> McpError {
    McpError::internal_error(format!("{err:#}"), None)
}

pub(super) fn clean_id(value: &str) -> String {
    crate::id::clean(value)
}

/// Default page size for list/active queries.
pub(super) const DEFAULT_LIMIT: usize = 50;

/// Slice `items[offset .. offset+limit]`; `limit == 0` means "everything".
pub(super) fn page<T: Clone>(items: &[T], offset: usize, limit: usize) -> Vec<T> {
    if offset >= items.len() {
        return Vec::new();
    }
    let end = if limit == 0 {
        items.len()
    } else {
        (offset + limit).min(items.len())
    };
    items[offset..end].to_vec()
}

/// A trailing hint shown only when the page does not cover every item.
pub(super) fn paging_note(offset: usize, shown: usize, total: usize) -> Option<String> {
    if shown == 0 && total > 0 {
        return Some(format!(
            "_offset {offset} is past the end ({total} tasks)._"
        ));
    }
    if offset + shown >= total {
        return None;
    }
    Some(format!(
        "_showing {}-{} of {total}; pass `offset` to page._",
        offset + 1,
        offset + shown
    ))
}

/// Re-exported so tests can reference the same open-status list.
pub fn open_statuses() -> Vec<String> {
    OPEN_STATUSES.iter().map(|s| s.to_string()).collect()
}

impl TodoServer {
    /// Persist a tool failure (never on success). Errors from logging itself are
    /// swallowed so they cannot mask the original failure.
    pub(super) fn log_tool_error(
        &self,
        tool: &str,
        args: Option<&serde_json::Value>,
        result: &Result<rmcp::model::CallToolResponse, McpError>,
    ) {
        let (code, message, task_id) = match result {
            Err(err) => (
                crate::errors::ErrorCode::classify(&err.message),
                err.message.to_string(),
                None,
            ),
            Ok(rmcp::model::CallToolResponse::Complete(res)) if res.is_error == Some(true) => {
                let message = first_text(res).unwrap_or_default();
                let mut stripped = message.as_str();
                while let Some(rest) = stripped.strip_prefix("error: ") {
                    stripped = rest;
                }
                let structured_code = res
                    .structured_content
                    .as_ref()
                    .and_then(|content| content.get("error"))
                    .and_then(|error| error.get("code"))
                    .and_then(|code| code.as_str());
                (
                    crate::errors::ErrorCode::from_structured_code(structured_code, &message),
                    stripped.to_string(),
                    extract_task_id(args),
                )
            }
            _ => return,
        };
        let root = self.resolve(None).ok().map(|(_, root, _)| root);
        let max_arg_chars = lock_config(&self.config).error_args_max_chars;
        let normalized =
            args.and_then(|args| crate::errors::normalize_args_with_limit(args, max_arg_chars));
        self.logger.record(crate::errors::RecordInput {
            tool,
            code,
            message: &message,
            task_id: task_id.as_deref(),
            args: normalized.as_ref().map(|n| n.json.as_str()),
            args_truncated: normalized.as_ref().map(|n| n.truncated).unwrap_or(false),
            project_root: root.as_deref(),
            backtrace: None,
            schema_version: self.store.schema_version(),
        });
    }

    /// Surface any warnings a mutation raised (e.g. a truncated recompute).
    ///
    /// This is an intentional M5 output-contract addition: a `json` envelope
    /// gains a `warnings` array, and every other result gets a trailing
    /// `warn: ...` line. Both success and error results carry them, so a
    /// warning is never silently dropped.
    pub(super) fn append_warnings(
        &self,
        result: &mut Result<rmcp::model::CallToolResponse, McpError>,
    ) {
        let warnings = self.store.take_warnings();
        if warnings.is_empty() {
            return;
        }
        let Ok(rmcp::model::CallToolResponse::Complete(res)) = result else {
            return;
        };
        let Some(ContentBlock::Text(text)) = res
            .content
            .iter_mut()
            .find(|b| matches!(b, ContentBlock::Text(_)))
        else {
            res.content.push(ContentBlock::text(
                warnings
                    .iter()
                    .map(|w| format!("warn: {w}\n"))
                    .collect::<String>(),
            ));
            return;
        };
        // A JSON envelope gains a structured `warnings` array; anything else
        // gets human-readable lines appended.
        if let Ok(mut value) = serde_json::from_str::<serde_json::Value>(&text.text) {
            if value.is_object() {
                value["warnings"] = serde_json::json!(warnings);
                text.text = value.to_string();
                return;
            }
        }
        for warning in warnings {
            text.text.push_str(&format!("\nwarn: {warning}"));
        }
    }
}
