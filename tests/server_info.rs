// SPDX-License-Identifier: MIT OR Apache-2.0
//! A: the MCP `initialize` handshake advertises the product name and version.

use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn initialize_reports_tsumugi() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let mut child = Command::new(env!("CARGO_BIN_EXE_tsumugi"))
        .env("TSUMUGI_DB", &db)
        .env("TSUMUGI_ERROR_LOG", dir.path().join("errors.log"))
        .current_dir(dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    writeln!(
        stdin,
        "{}",
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize",
            "params":{"protocolVersion":"2025-11-25","capabilities":{},
                      "clientInfo":{"name":"t","version":"1"}}})
    )
    .unwrap();
    drop(stdin);
    let out = child.wait_with_output().unwrap();

    let response = String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|line| {
            let value: serde_json::Value = serde_json::from_str(line).ok()?;
            (value.get("id").and_then(|v| v.as_i64()) == Some(1)).then_some(value)
        })
        .expect("an initialize response");
    let info = &response["result"]["serverInfo"];
    assert_eq!(info["name"], "tsumugi");
    assert_eq!(info["version"], env!("CARGO_PKG_VERSION"));
    // rmcp's `#[tool_handler]` macro does not expose `Implementation.title`, so
    // it is left unset rather than hard-coded.
    assert!(info.get("title").is_none(), "{info}");
}
