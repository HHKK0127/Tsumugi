// SPDX-License-Identifier: MIT OR Apache-2.0
//! 0.3.0: the deprecated argument names must not appear in any MCP tool schema.
//! (`task_id` -> `task_ids` array, `note` -> `body`). Old names are still
//! accepted at runtime as hidden aliases until 0.4.0.

use std::io::Write;
use std::process::{Command, Stdio};

use serde_json::{json, Value};

fn tools(db: &std::path::Path) -> Vec<Value> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_tsumugi"))
        .env("TSUMUGI_DB", db)
        .env("TSUMUGI_ERROR_LOG", db.with_extension("log"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    writeln!(
        stdin,
        "{}",
        json!({"jsonrpc":"2.0","id":1,"method":"initialize",
            "params":{"protocolVersion":"2025-11-25","capabilities":{},
                      "clientInfo":{"name":"t","version":"1"}}})
    )
    .unwrap();
    writeln!(
        stdin,
        "{}",
        json!({"jsonrpc":"2.0","method":"notifications/initialized"})
    )
    .unwrap();
    writeln!(
        stdin,
        "{}",
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}})
    )
    .unwrap();
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if let Ok(value) = serde_json::from_str::<Value>(line) {
            if value.get("id").and_then(|v| v.as_i64()) == Some(2) {
                return value["result"]["tools"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
            }
        }
    }
    Vec::new()
}

fn warnings(result: &Value) -> Vec<String> {
    let text = result["content"][0]["text"].as_str().unwrap_or_default();
    if let Ok(value) = serde_json::from_str::<Value>(text) {
        if let Some(list) = value.get("warnings").and_then(|w| w.as_array()) {
            return list
                .iter()
                .map(|v| v.as_str().unwrap_or_default().to_string())
                .collect();
        }
    }
    text.lines()
        .filter_map(|line| line.strip_prefix("warn: "))
        .map(str::to_string)
        .collect()
}

#[test]
fn no_deprecated_task_id_or_note_in_tool_schemas() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let tools = tools(&db);
    assert_eq!(tools.len(), 37);
    let mut offenders = Vec::new();
    for tool in &tools {
        let name = tool["name"].as_str().unwrap_or_default();
        let Some(props) = tool["inputSchema"]["properties"].as_object() else {
            continue;
        };
        for old in ["task_id", "note"] {
            if props.contains_key(old) {
                offenders.push(format!("{name}.{old}"));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "deprecated argument names still in schemas (move to hidden Option aliases): {offenders:?}"
    );
}

#[test]
fn deprecated_aliases_warn_and_match_new_tokens() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let log = dir.path().join("e.log");
    let project = dir.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let call = |tool: &str, args: Value| -> Value {
        let mut child = Command::new(env!("CARGO_BIN_EXE_tsumugi"))
            .env("TSUMUGI_DB", &db)
            .env("TSUMUGI_ERROR_LOG", &log)
            .current_dir(&project)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc":"2.0","id":1,"method":"initialize",
                "params":{"protocolVersion":"2025-11-25","capabilities":{},
                          "clientInfo":{"name":"t","version":"1"}}})
        )
        .unwrap();
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc":"2.0","method":"notifications/initialized"})
        )
        .unwrap();
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call",
                "params":{"name":tool,"arguments":args}})
        )
        .unwrap();
        drop(stdin);
        let out = child.wait_with_output().unwrap();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            if let Ok(value) = serde_json::from_str::<Value>(line) {
                if value.get("id").and_then(|v| v.as_i64()) == Some(2) {
                    return value["result"].clone();
                }
            }
        }
        Value::Null
    };

    let added = call("add_task", json!({"title": "t1", "body": "body text"}));
    assert_ne!(added["isError"], true, "{added}");
    // Task id is 1; old task_id alias works and warns.
    let old = call("get_task", json!({"task_id": "1"}));
    assert_ne!(old["isError"], true, "{old}");
    let old_warnings = warnings(&old);
    assert!(
        old_warnings
            .iter()
            .any(|w| w == "deprecated: task_id -> task_ids"),
        "{old_warnings:?}"
    );
    let new = call("get_task", json!({"task_ids": ["1"]}));
    assert_ne!(new["isError"], true, "{new}");
    assert!(warnings(&new).is_empty());

    // Old note alias works and warns; body does not.
    let old_note = call("add_note", json!({"task_id": "1", "note": "old note"}));
    assert_ne!(old_note["isError"], true, "{old_note}");
    let old_note_warnings = warnings(&old_note);
    assert!(
        old_note_warnings
            .iter()
            .any(|w| w == "deprecated: task_id -> task_ids"),
        "{old_note_warnings:?}"
    );
    assert!(
        old_note_warnings
            .iter()
            .any(|w| w == "deprecated: note -> body"),
        "{old_note_warnings:?}"
    );

    // New and old together are VALIDATION.
    let both = call("get_task", json!({"task_ids": ["1"], "task_id": "1"}));
    assert_eq!(both["isError"], true, "{both}");
    assert_eq!(both["structuredContent"]["error"]["code"], "VALIDATION");
    let both_note = call(
        "add_note",
        json!({"task_ids": ["1"], "body": "x", "note": "y"}),
    );
    assert_eq!(both_note["isError"], true, "{both_note}");
    assert_eq!(
        both_note["structuredContent"]["error"]["code"],
        "VALIDATION"
    );

    // Fingerprint canonicalization: old and new args produce the same dry-run token.
    let a = call(
        "update_task",
        json!({"task_id": "1", "note": "n", "dry_run": true}),
    );
    let b = call(
        "update_task",
        json!({"task_ids": ["1"], "body": "n", "dry_run": true}),
    );
    assert_ne!(a["isError"], true, "{a}");
    assert_ne!(b["isError"], true, "{b}");
    assert_eq!(
        a["structuredContent"]["plan_token"], b["structuredContent"]["plan_token"],
        "aliases must hash identically: {a} vs {b}"
    );

    // ID spellings are normalized before hashing too: 1 / #1 / t#1 / 001 and
    // the deprecated task_id alias all produce the same dry-run token.
    let mut tokens = Vec::new();
    for args in [
        json!({"task_ids": ["1"], "dry_run": true}),
        json!({"task_ids": ["#1"], "dry_run": true}),
        json!({"task_ids": ["t#1"], "dry_run": true}),
        json!({"task_ids": ["001"], "dry_run": true}),
        json!({"task_id": "#1", "dry_run": true}),
    ] {
        let result = call("start_task", args);
        assert_ne!(result["isError"], true, "{result}");
        tokens.push(
            result["structuredContent"]["plan_token"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
        );
    }
    assert!(
        tokens.iter().all(|token| token == &tokens[0]),
        "id spellings must hash identically: {tokens:?}"
    );
}
