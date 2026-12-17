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
