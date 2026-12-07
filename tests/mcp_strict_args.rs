// SPDX-License-Identifier: MIT OR Apache-2.0
//! 0.2.4: every MCP tool rejects unknown arguments with `INVALID_PARAMS`
//! (-32602) and names the arguments it does accept.

use std::io::Write;
use std::process::{Command, Stdio};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tsumugi")
}

/// One representative argument set per tool: the required fields only, plus a
/// bogus key that must be rejected before the handler runs.
fn cases() -> Vec<(&'static str, serde_json::Value)> {
    use serde_json::json;
    vec![
        ("add_task", json!({"title": "x"})),
        ("add_subtask", json!({"title": "x", "parent_id": "1"})),
        ("list_tasks", json!({})),
        ("get_active_tasks", json!({})),
        ("start_task", json!({"task_id": "1"})),
        ("complete_task", json!({"task_ids": ["1"]})),
        ("archive_task", json!({"task_ids": ["1"]})),
        ("unarchive_task", json!({"task_ids": ["1"]})),
        ("restore_task", json!({"task_ids": ["1"]})),
        ("purge_task", json!({"task_ids": ["1"]})),
        ("update_task", json!({"task_id": "1"})),
        ("delete_task", json!({"task_ids": ["1"]})),
        ("add_note", json!({"task_id": "1", "note": "n"})),
        ("import_comments", json!({})),
        ("sync_comments", json!({})),
        ("hook_install", json!({})),
        ("auto_archive", json!({})),
        ("activity", json!({})),
        ("views", json!({"action": "list"})),
        ("export_markdown", json!({})),
        ("import_markdown", json!({"path": "x.md"})),
        ("find_duplicates", json!({})),
        ("merge_tasks", json!({"keep_id": "1", "merge_ids": ["2"]})),
        ("unmerge", json!({"task_id": "1"})),
        ("ready", json!({})),
        ("unblocks", json!({"task_id": "1"})),
        ("critical_path", json!({})),
        ("graph", json!({})),
        ("stats", json!({})),
        ("project_info", json!({})),
        ("list_projects", json!({})),
        ("use_project", json!({"root": "/tmp/x"})),
        ("errors", json!({})),
    ]
}

#[test]
fn every_tool_rejects_unknown_arguments_with_invalid_params() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let db = dir.path().join("t.db");
    let log = dir.path().join("errors.log");
    let cfg = dir.path().join("cfg");
    std::fs::create_dir_all(&cfg).unwrap();

    let mut child = Command::new(bin())
        .env("TSUMUGI_DB", &db)
        .env("TSUMUGI_ERROR_LOG", &log)
        .env("XDG_CONFIG_HOME", &cfg)
        .current_dir(&project)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let init = serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": "2025-11-25", "capabilities": {},
                   "clientInfo": {"name": "t", "version": "1"}}
    });
    writeln!(stdin, "{init}").unwrap();
    writeln!(
        stdin,
        "{}",
        serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"})
    )
    .unwrap();

    let cases = cases();
    for (index, (tool, args)) in cases.iter().enumerate() {
        let mut arguments = args.clone();
        arguments["__unknown__"] = serde_json::Value::Bool(true);
        writeln!(
            stdin,
            "{}",
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": 100 + index,
                "method": "tools/call",
                "params": {"name": tool, "arguments": arguments}
            })
        )
        .unwrap();
    }
    drop(stdin);

    let out = child.wait_with_output().unwrap();
    let mut seen = std::collections::BTreeSet::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let Some(id) = value.get("id").and_then(|v| v.as_u64()) else {
            continue;
        };
        if !(100..100 + cases.len() as u64).contains(&id) {
            continue;
        }
        let index = (id - 100) as usize;
        let tool = cases[index].0;
        seen.insert(tool);
        let error = value
            .get("error")
            .unwrap_or_else(|| panic!("{tool}: expected a JSON-RPC error, got {value}"));
        assert_eq!(error["code"], -32602, "{tool}: {error}");
        let message = error["message"].as_str().unwrap_or_default();
        assert!(message.starts_with("INVALID_PARAMS:"), "{tool}: {message}");
        assert!(
            message.contains("unknown field `__unknown__`"),
            "{tool}: {message}"
        );
        if tool != "list_projects" {
            // serde lists the accepted names ("expected one of `a`, ..." for
            // three or more, "expected `a` or `b`" for two).
            assert!(
                message.contains("expected one of") || message.contains("expected `"),
                "{tool}: the accepted names must be listed: {message}"
            );
        }
    }
    assert_eq!(
        seen.len(),
        cases.len(),
        "missing responses for: {:?}",
        cases
            .iter()
            .map(|(tool, _)| *tool)
            .filter(|tool| !seen.contains(tool))
            .collect::<Vec<_>>()
    );
}
