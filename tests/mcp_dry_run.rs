// SPDX-License-Identifier: MIT OR Apache-2.0
//! 0.2.4: `dry_run: true` writes nothing for archive / complete / delete /
//! merge / purge (the same snapshot before and after).

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tsumugi")
}

fn cli(cwd: &Path, db: &Path, cfg: &Path, args: &[&str]) -> (String, i32) {
    let out = Command::new(bin())
        .current_dir(cwd)
        .env("TSUMUGI_DB", db)
        .env("XDG_CONFIG_HOME", cfg)
        .args(args)
        .output()
        .unwrap();
    (
        String::from_utf8_lossy(&out.stdout).to_string(),
        out.status.code().unwrap_or(-1),
    )
}

fn call_tool(
    project: &Path,
    db: &Path,
    log: &Path,
    cfg: &Path,
    tool: &str,
    args: serde_json::Value,
) -> String {
    let mut child = Command::new(bin())
        .env("TSUMUGI_DB", db)
        .env("TSUMUGI_ERROR_LOG", log)
        .env("XDG_CONFIG_HOME", cfg)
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

fn snapshot(cwd: &Path, db: &Path, cfg: &Path, log: &Path) -> String {
    let (list, code) = cli(cwd, db, cfg, &["list", "--all", "--format", "plain"]);
    assert_eq!(code, 0, "list failed: {list}");
    let stats = call_tool(
        cwd,
        db,
        log,
        cfg,
        "stats",
        serde_json::json!({"json": true}),
    );
    assert!(!stats.is_empty(), "stats returned nothing");
    format!("{list}\n--stats--\n{stats}")
}

#[test]
fn dry_run_writes_nothing_for_the_five_write_tools() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let db = dir.path().join("t.db");
    let log = dir.path().join("errors.log");
    let cfg = dir.path().join("cfg");
    std::fs::create_dir_all(&cfg).unwrap();
    let root = project.to_str().unwrap();
    let cwd = project.as_path();

    for title in ["a", "b", "c", "d"] {
        let (out, code) = cli(cwd, &db, &cfg, &["--root", root, "add_task", title]);
        assert_eq!(code, 0, "add {title}: {out}");
    }

    let before = snapshot(cwd, &db, &cfg, &log);
    assert!(before.contains("#001"), "{before}");

    let cases = [
        (
            "archive_task",
            serde_json::json!({"task_ids": ["2"], "dry_run": true}),
        ),
        (
            "complete_task",
            serde_json::json!({"task_ids": ["1"], "dry_run": true}),
        ),
        (
            "delete_task",
            serde_json::json!({"task_ids": ["3"], "dry_run": true}),
        ),
        (
            "merge_tasks",
            serde_json::json!({"keep_id": "1", "merge_ids": ["2"], "dry_run": true}),
        ),
        (
            "purge_task",
            serde_json::json!({"task_ids": ["4"], "force": true, "dry_run": true}),
        ),
    ];
    for (tool, args) in &cases {
        let response = call_tool(cwd, &db, &log, &cfg, tool, args.clone());
        assert!(
            response.contains("dry-run"),
            "{tool}: expected a dry-run preview, got {response:?}"
        );
        let after = snapshot(cwd, &db, &cfg, &log);
        assert_eq!(after, before, "{tool} wrote despite dry_run=true");
    }

    // The snapshot must be sensitive to a real write (otherwise the test above
    // could pass vacuously).
    let response = call_tool(
        cwd,
        &db,
        &log,
        &cfg,
        "archive_task",
        serde_json::json!({"task_ids": ["2"]}),
    );
    assert!(response.contains("Archived"), "{response}");
    let after = snapshot(cwd, &db, &cfg, &log);
    assert_ne!(after, before, "a real archive must change the snapshot");
}
