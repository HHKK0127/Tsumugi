// SPDX-License-Identifier: MIT OR Apache-2.0
//! `t#NNN` is accepted wherever a task id is, and normalises to `NNN`.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use tsumugi::db;
use tsumugi::store::Store;

fn call_tool(project: &Path, db: &Path, tool: &str, args: serde_json::Value) -> String {
    let mut child = Command::new(env!("CARGO_BIN_EXE_tsumugi"))
        .env("TSUMUGI_DB", db)
        .current_dir(project)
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
    let call = serde_json::json!({
        "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": {"name": tool, "arguments": args}
    });
    writeln!(stdin, "{init}").unwrap();
    writeln!(
        stdin,
        "{}",
        serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"})
    )
    .unwrap();
    writeln!(stdin, "{call}").unwrap();
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(line) {
            if value.get("id").and_then(|v| v.as_i64()) == Some(2) {
                return value["result"]["content"][0]["text"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
            }
        }
    }
    String::new()
}

#[test]
fn update_task_accepts_t_hash_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_owned();
    let db = dir.path().join("t.db");
    let (pid, id) = {
        let store = Store::new(db::connect(&db).unwrap());
        let pid = store.ensure_project(root.to_str().unwrap(), None).unwrap();
        let id = store
            .add_task(
                pid,
                "before",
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
            .id;
        (pid, id)
    };

    // A dry run proves the id resolved and the field would change; nothing is
    // written, so a stale binary cannot make the test pass by coincidence.
    let text = call_tool(
        &root,
        &db,
        "update_task",
        serde_json::json!({"task_id": format!("t#{id}"), "title": "after", "dry_run": true}),
    );
    assert!(!text.is_empty(), "update_task returned no text");
    assert!(
        text.contains("after"),
        "the t# id must resolve to task {id}: {text}"
    );
    assert!(
        !text.to_lowercase().contains("not found"),
        "the t# id must not be treated as missing: {text}"
    );

    let task = Store::new(db::connect(&db).unwrap())
        .get_task(pid, &id)
        .unwrap()
        .unwrap();
    assert_eq!(task.title, "before", "a dry run must write nothing");
}
