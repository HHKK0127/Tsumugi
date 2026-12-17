// SPDX-License-Identifier: MIT OR Apache-2.0
//! 0.2.14: MCP twins for compact / compact_apply / uncompact, pagination,
//! and dry-run zero-write behaviour.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{json, Value};
use tsumugi::db;
use tsumugi::store::Store;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tsumugi")
}

fn call(project: &Path, db: &Path, log: &Path, tool: &str, args: Value) -> Value {
    let mut child = Command::new(bin())
        .env("TSUMUGI_DB", db)
        .env("TSUMUGI_ERROR_LOG", log)
        .current_dir(project)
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
}

fn text(result: &Value) -> String {
    result["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

fn setup() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf, Store, i64) {
    let dir = tempfile::tempdir().unwrap();
    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let db = dir.path().join("t.db");
    let log = dir.path().join("e.log");
    let store = Store::new(db::connect(&db).unwrap());
    let pid = store.ensure_project(proj.to_str().unwrap(), None).unwrap();
    (dir, proj, db, log, store, pid)
}

#[test]
fn mcp_compact_tools_are_callable_and_dry_run_writes_nothing() {
    let (_dir, proj, db, log, store, pid) = setup();
    let _ = &store;
    let long = "m".repeat(300);
    let mut ids = Vec::new();
    for i in 0..3 {
        let id = store
            .add_task(
                pid,
                &format!("mcp task {i}"),
                None,
                Some("done"),
                None,
                None,
                None,
                &[],
                None,
                Some(&long),
                None,
            )
            .unwrap()
            .id;
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute(
            "UPDATE tasks SET updated_at = '2020-01-01T00:00:00Z'
              WHERE project_id = ?1 AND id = ?2",
            rusqlite::params![pid, id],
        )
        .unwrap();
        ids.push(id);
    }

    // compact is paginated with total/truncated, JSON mode and text mode.
    let json_result = call(
        &proj,
        &db,
        &log,
        "compact",
        json!({"older_than": 30, "limit": 1, "offset": 0, "json": true}),
    );
    assert_ne!(json_result["isError"], true, "{json_result}");
    let value: Value = serde_json::from_str(&text(&json_result)).unwrap();
    assert_eq!(value["total"], 3, "{value}");
    assert_eq!(value["truncated"], true, "{value}");
    assert_eq!(value["records"].as_array().unwrap().len(), 1, "{value}");
    assert!(value["records"][0]["body"]
        .as_str()
        .unwrap()
        .starts_with("mmm"));
    let text_result = call(
        &proj,
        &db,
        &log,
        "compact",
        json!({"older_than": 30, "limit": 2, "offset": 2}),
    );
    let txt = text(&text_result);
    assert!(txt.contains("total=3"), "{txt}");
    assert!(txt.contains("truncated=false"), "{txt}");
    let second = call(
        &proj,
        &db,
        &log,
        "compact",
        json!({"older_than": 30, "limit": 1, "offset": 1, "json": true}),
    );
    let value2: Value = serde_json::from_str(&text(&second)).unwrap();
    assert_eq!(value2["total"], 3);
    assert_eq!(value2["truncated"], true);
    assert_eq!(value2["records"].as_array().unwrap().len(), 1);

    // compact_apply dry-run returns a token and writes nothing.
    let dry = call(
        &proj,
        &db,
        &log,
        "compact_apply",
        json!({"task_id": ids[0], "summary": "short", "dry_run": true}),
    );
    assert_ne!(dry["isError"], true, "{dry}");
    let token = dry["structuredContent"]["plan_token"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(token.len(), 64, "{dry}");
    let current = store.get_task(pid, &ids[0]).unwrap().unwrap();
    assert_eq!(current.notes.len(), 1);
    assert_eq!(current.notes[0].body.len(), 300);

    // Wrong token is PLAN_TOKEN_MISMATCH and writes nothing.
    let wrong = call(
        &proj,
        &db,
        &log,
        "compact_apply",
        json!({"task_id": ids[0], "summary": "short", "plan_token": "0".repeat(64)}),
    );
    assert_eq!(wrong["isError"], true, "{wrong}");
    assert_eq!(
        wrong["structuredContent"]["error"]["code"], "PLAN_TOKEN_MISMATCH",
        "{wrong}"
    );
    assert_eq!(
        store.get_task(pid, &ids[0]).unwrap().unwrap().notes[0]
            .body
            .len(),
        300
    );

    // Matching token applies; get_task exposes compacted: true.
    let applied = call(
        &proj,
        &db,
        &log,
        "compact_apply",
        json!({"task_id": ids[0], "summary": "short", "plan_token": token}),
    );
    assert_ne!(applied["isError"], true, "{applied}");
    let detail = call(&proj, &db, &log, "get_task", json!({"task_id": ids[0]}));
    assert_eq!(detail["structuredContent"]["compacted"], true, "{detail}");
    assert_eq!(
        store.get_task(pid, &ids[0]).unwrap().unwrap().notes[0].body,
        "short"
    );

    // uncompact dry-run then apply restores the original note.
    let udry = call(
        &proj,
        &db,
        &log,
        "uncompact",
        json!({"task_id": ids[0], "dry_run": true}),
    );
    assert_ne!(udry["isError"], true, "{udry}");
    let utoken = udry["structuredContent"]["plan_token"]
        .as_str()
        .unwrap()
        .to_string();
    let restored = call(
        &proj,
        &db,
        &log,
        "uncompact",
        json!({"task_id": ids[0], "plan_token": utoken}),
    );
    assert_ne!(restored["isError"], true, "{restored}");
    let after = store.get_task(pid, &ids[0]).unwrap().unwrap();
    assert_eq!(after.notes[0].body.len(), 300);
}
