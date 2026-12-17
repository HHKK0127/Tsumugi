// SPDX-License-Identifier: MIT OR Apache-2.0
//! 0.2.8: every MCP tool argument that shapes a write must change the
//! `plan_token`. The expected field list per tool is hardcoded here, so adding
//! an argument to a tool fails the schema check until the field list and a
//! variant pair are added here too.

use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{json, Value};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tsumugi")
}

fn call_tool_result(project: &Path, db: &Path, log: &Path, tool: &str, args: Value) -> Value {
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
    let init = json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": "2025-11-25", "capabilities": {},
                   "clientInfo": {"name": "t", "version": "1"}}
    });
    let call = json!({
        "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": {"name": tool, "arguments": args}
    });
    writeln!(stdin, "{init}").unwrap();
    writeln!(
        stdin,
        "{}",
        json!({"jsonrpc":"2.0","method":"notifications/initialized"})
    )
    .unwrap();
    writeln!(stdin, "{call}").unwrap();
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

fn tools_list(project: &Path, db: &Path, log: &Path) -> Vec<Value> {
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
    for msg in [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize",
            "params":{"protocolVersion":"2025-11-25","capabilities":{},
                      "clientInfo":{"name":"t","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
    ] {
        writeln!(stdin, "{msg}").unwrap();
    }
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

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("git must be installed");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A git-backed project with TODO/FIXME source files.
fn setup() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let proj = dir.path().join("proj");
    std::fs::create_dir_all(proj.join("src")).unwrap();
    std::fs::write(proj.join("src/a.rs"), "// TODO: alpha\n// FIXME: beta\n").unwrap();
    std::fs::write(proj.join("src/b.rs"), "// TODO: gamma\n// FIXME: delta\n").unwrap();
    std::fs::write(proj.join("README.md"), "demo\n").unwrap();
    git(&proj, &["init", "-q"]);
    git(&proj, &["config", "user.email", "t@example.com"]);
    git(&proj, &["config", "user.name", "t"]);
    git(&proj, &["add", "."]);
    git(&proj, &["commit", "-qm", "init"]);
    let db = dir.path().join("t.db");
    let log = dir.path().join("e.log");
    (dir, proj, db, log)
}

fn id_of(proj: &Path, db: &Path, title: &str) -> String {
    let conn = rusqlite::Connection::open(db).unwrap();
    conn.query_row(
        "SELECT t.id FROM tasks t JOIN projects p ON p.id = t.project_id
          WHERE p.root = ?1 AND t.title = ?2",
        rusqlite::params![proj.to_str().unwrap(), title],
        |row| row.get(0),
    )
    .unwrap()
}

fn add(proj: &Path, db: &Path, log: &Path, title: &str) -> String {
    let result = call_tool_result(proj, db, log, "add_task", json!({"title": title}));
    assert_ne!(result["isError"], true, "{result}");
    id_of(proj, db, title)
}

fn version_of(proj: &Path, db: &Path, log: &Path, id: &str) -> i64 {
    let result = call_tool_result(proj, db, log, "get_task", json!({"task_ids": [id]}));
    result["structuredContent"]["version"]
        .as_i64()
        .unwrap_or_else(|| panic!("no version for {id}: {result}"))
}

fn token_of(result: &Value) -> String {
    let token = result["structuredContent"]["plan_token"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert_eq!(token.len(), 64, "dry-run must carry a plan_token: {result}");
    token
}

/// The fields declared in this test: transport/presentation fields (not part
/// of the request fingerprint) are common to several tools; every other field
/// needs a variant pair below.
const TRANSPORT: &[&str] = &[
    "dry_run",
    "plan_token",
    "project",
    "apply",
    "json",
    "quiet",
    "yes",
];

/// Every field of every `dry_run` tool (from `tools/list`).
const EXPECTED_FIELDS: &[(&str, &[&str])] = &[
    (
        "add_task",
        &[
            "assignee",
            "blocks",
            "description",
            "dry_run",
            "due",
            "force",
            "body",
            "parent_id",
            "plan_token",
            "priority",
            "project",
            "quiet",
            "status",
            "tags",
            "title",
        ],
    ),
    (
        "add_subtask",
        &[
            "assignee",
            "blocks",
            "description",
            "dry_run",
            "due",
            "force",
            "body",
            "parent_id",
            "plan_token",
            "priority",
            "project",
            "quiet",
            "status",
            "tags",
            "title",
        ],
    ),
    (
        "add_note",
        &["body", "dry_run", "plan_token", "project", "task_ids"],
    ),
    (
        "compact_apply",
        &["dry_run", "plan_token", "project", "summary", "task_ids"],
    ),
    (
        "archive_task",
        &[
            "dry_run",
            "expected_version",
            "plan_token",
            "project",
            "reason",
            "task_ids",
            "with_subtasks",
        ],
    ),
    (
        "auto_archive",
        &["apply", "dry_run", "plan_token", "project"],
    ),
    (
        "complete_task",
        &[
            "dry_run",
            "expected_version",
            "plan_token",
            "project",
            "reason",
            "task_ids",
            "with_subtasks",
        ],
    ),
    (
        "delete_task",
        &[
            "dry_run",
            "force",
            "plan_token",
            "project",
            "purge",
            "task_ids",
            "with_subtasks",
        ],
    ),
    (
        "export_markdown",
        &[
            "check",
            "dest",
            "dry_run",
            "notes",
            "plan_token",
            "project",
            "reflow",
        ],
    ),
    ("hook_install", &["dry_run", "plan_token", "project"]),
    (
        "import_comments",
        &[
            "apply",
            "dry_run",
            "force",
            "kinds",
            "paths",
            "plan_token",
            "project",
        ],
    ),
    (
        "import_markdown",
        &[
            "allow_lossy",
            "dry_run",
            "path",
            "plan_token",
            "project",
            "replace",
            "yes",
        ],
    ),
    (
        "merge_tasks",
        &[
            "dry_run",
            "due",
            "keep_id",
            "merge_ids",
            "plan_token",
            "priority",
            "project",
        ],
    ),
    (
        "purge_task",
        &["dry_run", "force", "plan_token", "project", "task_ids"],
    ),
    (
        "restore_task",
        &[
            "dry_run",
            "plan_token",
            "project",
            "task_ids",
            "with_subtasks",
        ],
    ),
    (
        "start_task",
        &[
            "dry_run",
            "expected_version",
            "force",
            "plan_token",
            "project",
            "reason",
            "task_ids",
        ],
    ),
    (
        "sync_comments",
        &[
            "apply",
            "dry_run",
            "from_git",
            "full",
            "paths",
            "plan_token",
            "project",
        ],
    ),
    (
        "unarchive_task",
        &[
            "dry_run",
            "expected_version",
            "plan_token",
            "project",
            "task_ids",
        ],
    ),
    ("unmerge", &["dry_run", "plan_token", "project", "task_ids"]),
    (
        "update_task",
        &[
            "add_tags",
            "assignee",
            "blockers_add",
            "blockers_remove",
            "defer_until",
            "description",
            "dry_run",
            "due",
            "expected_version",
            "force",
            "body",
            "parent_id",
            "plan_token",
            "priority",
            "project",
            "relates_add",
            "relates_remove",
            "remove_tags",
            "set_tags",
            "status",
            "supersedes",
            "task_ids",
            "title",
        ],
    ),
    (
        "uncompact",
        &["dry_run", "plan_token", "project", "task_ids"],
    ),
    ("use_project", &["dry_run", "plan_token", "root"]),
    (
        "views",
        &[
            "action",
            "dry_run",
            "json",
            "name",
            "plan_token",
            "project",
            "query",
        ],
    ),
];

fn expected_fields(tool: &str) -> &'static [&'static str] {
    EXPECTED_FIELDS
        .iter()
        .find(|(name, _)| *name == tool)
        .map(|(_, fields)| *fields)
        .unwrap_or_else(|| panic!("no expected field list for {tool}"))
}

fn with_field(base: &Value, field: &str, value: &Option<Value>) -> Value {
    let mut out = base.clone();
    match value {
        Some(value) => out[field] = value.clone(),
        None => {
            out.as_object_mut().unwrap().remove(field);
        }
    }
    out
}

#[allow(clippy::type_complexity)]
type Variant = (&'static str, Option<Value>, Option<Value>);

/// For every payload field in `variants`, change only that argument and assert
/// the dry-run tokens differ; also assert the variant list covers exactly the
/// non-transport fields of the tool's schema.
fn assert_variants(
    proj: &Path,
    db: &Path,
    log: &Path,
    tool: &str,
    base: Value,
    variants: &[Variant],
) {
    let expected_payload: BTreeSet<String> = expected_fields(tool)
        .iter()
        .filter(|field| !TRANSPORT.contains(field))
        .map(|field| field.to_string())
        .collect();
    let provided: BTreeSet<String> = variants.iter().map(|(f, _, _)| f.to_string()).collect();
    assert_eq!(
        provided, expected_payload,
        "{tool}: every non-transport field needs a variant pair"
    );
    for (field, a, b) in variants {
        let mut base_dry = base.clone();
        base_dry["dry_run"] = json!(true);
        let args_a = with_field(&base_dry, field, a);
        let args_b = with_field(&base_dry, field, b);
        let ra = call_tool_result(proj, db, log, tool, args_a);
        let rb = call_tool_result(proj, db, log, tool, args_b);
        assert_ne!(ra["isError"], true, "{tool}.{field}: first dry-run: {ra}");
        assert_ne!(rb["isError"], true, "{tool}.{field}: second dry-run: {rb}");
        assert_ne!(
            token_of(&ra),
            token_of(&rb),
            "{tool}.{field}: changing only {field} must change plan_token"
        );
    }
}

// The hardcoded list must match `tools/list` exactly, for every tool with a
// `dry_run` argument (21 tools; AddTaskArgs serves add_task and add_subtask).
#[test]
fn dry_run_tool_fields_match_the_hardcoded_list() {
    let (_dir, proj, db, log) = setup();
    let tools = tools_list(&proj, &db, &log);
    let mut with_dry_run = BTreeSet::new();
    for tool in &tools {
        let name = tool["name"].as_str().unwrap_or_default().to_string();
        let props = &tool["inputSchema"]["properties"];
        if props.get("dry_run").is_some() {
            let actual: BTreeSet<String> = props.as_object().unwrap().keys().cloned().collect();
            let expected: BTreeSet<String> = expected_fields(&name)
                .iter()
                .map(|f| f.to_string())
                .collect();
            assert_eq!(
                actual, expected,
                "{name}: schema fields differ from the hardcoded list; update EXPECTED_FIELDS and add a variant pair"
            );
            with_dry_run.insert(name);
        }
    }
    let expected_tools: BTreeSet<String> = EXPECTED_FIELDS
        .iter()
        .map(|(name, _)| name.to_string())
        .collect();
    assert_eq!(with_dry_run, expected_tools);
    assert_eq!(with_dry_run.len(), 23);
}

#[test]
fn every_field_changes_the_plan_token() {
    let (_dir, proj, db, log) = setup();
    for title in ["one", "two", "three", "four", "five", "six", "seven"] {
        add(&proj, &db, &log, title);
    }
    // 4 is merged into 3, 5 is merged into 2; 6 and 7 are soft-deleted.
    let merged = call_tool_result(
        &proj,
        &db,
        &log,
        "merge_tasks",
        json!({"keep_id": "3", "merge_ids": ["4"]}),
    );
    assert_ne!(merged["isError"], true, "{merged}");
    let merged = call_tool_result(
        &proj,
        &db,
        &log,
        "merge_tasks",
        json!({"keep_id": "2", "merge_ids": ["5"]}),
    );
    assert_ne!(merged["isError"], true, "{merged}");
    for id in ["6", "7"] {
        let deleted = call_tool_result(&proj, &db, &log, "delete_task", json!({"task_ids": [id]}));
        assert_ne!(deleted["isError"], true, "{deleted}");
    }
    let v1 = version_of(&proj, &db, &log, "1");

    // add_task / add_subtask (shared AddTaskArgs)
    let add_variants: Vec<Variant> = vec![
        ("title", Some(json!("x")), Some(json!("y"))),
        ("description", Some(json!("d1")), Some(json!("d2"))),
        ("parent_id", Some(json!("1")), Some(json!("2"))),
        ("tags", Some(json!(["t1"])), Some(json!(["t2"]))),
        ("priority", Some(json!("low")), Some(json!("high"))),
        ("due", Some(json!("2026-01-01")), Some(json!("2026-01-02"))),
        ("assignee", Some(json!("a1")), Some(json!("a2"))),
        ("status", Some(json!("todo")), Some(json!("done"))),
        ("body", Some(json!("n1")), Some(json!("n2"))),
        ("blocks", Some(json!(["2"])), Some(json!(["3"]))),
        ("force", Some(json!(false)), Some(json!(true))),
    ];
    assert_variants(
        &proj,
        &db,
        &log,
        "add_task",
        json!({"title": "new"}),
        &add_variants,
    );
    assert_variants(
        &proj,
        &db,
        &log,
        "add_subtask",
        json!({"parent_id": "1", "title": "sub"}),
        &add_variants,
    );

    assert_variants(
        &proj,
        &db,
        &log,
        "add_note",
        json!({"task_ids": ["1"], "body": "n0"}),
        &[
            ("task_ids", Some(json!(["1"])), Some(json!(["2"]))),
            ("body", Some(json!("n1")), Some(json!("n2"))),
        ],
    );

    // compact_apply needs done/archived tasks with a body; uncompact needs
    // compacted ones. Tasks 8/9 are done+noted; 10/11 are then compacted.
    for title in ["compact-a", "compact-b", "uncompact-a", "uncompact-b"] {
        let r = call_tool_result(
            &proj,
            &db,
            &log,
            "add_task",
            json!({"title": title, "status": "done", "body": "body"}),
        );
        assert_ne!(r["isError"], true, "{title}: {r}");
    }
    let compact_a = id_of(&proj, &db, "compact-a");
    let compact_b = id_of(&proj, &db, "compact-b");
    let uncompact_a = id_of(&proj, &db, "uncompact-a");
    let uncompact_b = id_of(&proj, &db, "uncompact-b");
    for id in [&uncompact_a, &uncompact_b] {
        let r = call_tool_result(
            &proj,
            &db,
            &log,
            "compact_apply",
            json!({"task_ids": [id], "summary": "pre"}),
        );
        assert_ne!(r["isError"], true, "{id}: {r}");
    }
    assert_variants(
        &proj,
        &db,
        &log,
        "compact_apply",
        json!({"task_ids": [compact_a], "summary": "s0"}),
        &[
            (
                "task_ids",
                Some(json!([compact_a])),
                Some(json!([compact_b])),
            ),
            ("summary", Some(json!("s1")), Some(json!("s2"))),
        ],
    );
    assert_variants(
        &proj,
        &db,
        &log,
        "uncompact",
        json!({"task_ids": [uncompact_a]}),
        &[(
            "task_ids",
            Some(json!([uncompact_a])),
            Some(json!([uncompact_b])),
        )],
    );

    assert_variants(
        &proj,
        &db,
        &log,
        "archive_task",
        json!({"task_ids": ["1"]}),
        &[
            ("task_ids", Some(json!(["1"])), Some(json!(["2"]))),
            ("expected_version", None, Some(json!(v1))),
            ("reason", None, Some(json!("r1"))),
            ("with_subtasks", Some(json!(false)), Some(json!(true))),
        ],
    );
    assert_variants(
        &proj,
        &db,
        &log,
        "unarchive_task",
        json!({"task_ids": ["1"]}),
        &[
            ("task_ids", Some(json!(["1"])), Some(json!(["2"]))),
            ("expected_version", None, Some(json!(v1))),
        ],
    );
    assert_variants(
        &proj,
        &db,
        &log,
        "complete_task",
        json!({"task_ids": ["1"]}),
        &[
            ("task_ids", Some(json!(["1"])), Some(json!(["2"]))),
            ("expected_version", None, Some(json!(v1))),
            ("reason", None, Some(json!("r1"))),
            ("with_subtasks", Some(json!(false)), Some(json!(true))),
        ],
    );
    assert_variants(
        &proj,
        &db,
        &log,
        "start_task",
        json!({"task_ids": ["1"], "force": true, "reason": "r0"}),
        &[
            ("task_ids", Some(json!(["1"])), Some(json!(["2"]))),
            ("expected_version", None, Some(json!(v1))),
            ("force", Some(json!(false)), Some(json!(true))),
            ("reason", Some(json!("r0")), Some(json!("r1"))),
        ],
    );
    assert_variants(
        &proj,
        &db,
        &log,
        "restore_task",
        json!({"task_ids": ["1"]}),
        &[
            ("task_ids", Some(json!(["1"])), Some(json!(["2"]))),
            ("with_subtasks", Some(json!(false)), Some(json!(true))),
        ],
    );
    assert_variants(
        &proj,
        &db,
        &log,
        "purge_task",
        json!({"task_ids": ["6"]}),
        &[
            ("task_ids", Some(json!(["6"])), Some(json!(["7"]))),
            ("force", Some(json!(false)), Some(json!(true))),
        ],
    );
    assert_variants(
        &proj,
        &db,
        &log,
        "delete_task",
        json!({"task_ids": ["6"]}),
        &[
            ("task_ids", Some(json!(["6"])), Some(json!(["7"]))),
            ("with_subtasks", Some(json!(false)), Some(json!(true))),
            ("purge", Some(json!(false)), Some(json!(true))),
            ("force", Some(json!(false)), Some(json!(true))),
        ],
    );
    assert_variants(
        &proj,
        &db,
        &log,
        "update_task",
        json!({"task_ids": ["1"]}),
        &[
            ("task_ids", Some(json!(["1"])), Some(json!(["2"]))),
            ("title", Some(json!("t1")), Some(json!("t2"))),
            ("description", Some(json!("d1")), Some(json!("d2"))),
            ("status", Some(json!("blocked")), Some(json!("done"))),
            ("priority", Some(json!("low")), Some(json!("high"))),
            ("due", Some(json!("2026-01-01")), Some(json!("2026-01-02"))),
            ("assignee", Some(json!("a1")), Some(json!("a2"))),
            ("parent_id", Some(json!(null)), Some(json!("2"))),
            ("add_tags", Some(json!(["x"])), Some(json!(["y"]))),
            ("remove_tags", Some(json!(["x"])), Some(json!(["y"]))),
            ("set_tags", Some(json!(["x"])), Some(json!(["y"]))),
            ("blockers_add", Some(json!(["2"])), Some(json!(["3"]))),
            ("blockers_remove", Some(json!(["2"])), Some(json!(["3"]))),
            ("relates_add", Some(json!(["2"])), Some(json!(["3"]))),
            ("relates_remove", Some(json!(["2"])), Some(json!(["3"]))),
            ("supersedes", Some(json!("2")), Some(json!("3"))),
            ("expected_version", None, Some(json!(v1))),
            ("force", Some(json!(false)), Some(json!(true))),
            (
                "defer_until",
                Some(json!("2030-01-01T00:00:00Z")),
                Some(json!("2031-01-01T00:00:00Z")),
            ),
            ("body", Some(json!("n1")), Some(json!("n2"))),
        ],
    );
    assert_variants(
        &proj,
        &db,
        &log,
        "views",
        json!({"action": "save", "name": "v1", "query": "status:todo"}),
        &[
            ("action", Some(json!("save")), Some(json!("delete"))),
            ("name", Some(json!("v1")), Some(json!("v2"))),
            (
                "query",
                Some(json!("status:todo")),
                Some(json!("priority:high")),
            ),
        ],
    );
    assert_variants(
        &proj,
        &db,
        &log,
        "merge_tasks",
        json!({"keep_id": "1", "merge_ids": ["3"]}),
        &[
            ("keep_id", Some(json!("1")), Some(json!("2"))),
            ("merge_ids", Some(json!(["2"])), Some(json!(["3"]))),
            ("due", Some(json!("keep")), Some(json!("earliest"))),
            ("priority", Some(json!("keep")), Some(json!("max"))),
        ],
    );
    assert_variants(
        &proj,
        &db,
        &log,
        "unmerge",
        json!({"task_ids": ["4"]}),
        &[("task_ids", Some(json!(["4"])), Some(json!(["5"])))],
    );
    assert_variants(&proj, &db, &log, "hook_install", json!({}), &[]);
    assert_variants(&proj, &db, &log, "auto_archive", json!({}), &[]);
    assert_variants(
        &proj,
        &db,
        &log,
        "use_project",
        json!({"root": "/tmp/tsumugi-a"}),
        &[(
            "root",
            Some(json!("/tmp/tsumugi-a")),
            Some(json!("/tmp/tsumugi-b")),
        )],
    );
    assert_variants(
        &proj,
        &db,
        &log,
        "export_markdown",
        json!({"notes": "full"}),
        &[
            ("check", Some(json!(false)), Some(json!(true))),
            ("dest", None, Some(json!("custom.md"))),
            ("notes", Some(json!("full")), Some(json!("first"))),
            ("reflow", Some(json!(false)), Some(json!(true))),
        ],
    );
    assert_variants(
        &proj,
        &db,
        &log,
        "import_comments",
        json!({}),
        &[
            ("force", Some(json!(false)), Some(json!(true))),
            ("kinds", Some(json!(["TODO"])), Some(json!(["FIXME"]))),
            (
                "paths",
                Some(json!(["src/a.rs"])),
                Some(json!(["src/b.rs"])),
            ),
        ],
    );
    assert_variants(
        &proj,
        &db,
        &log,
        "sync_comments",
        json!({"full": true, "from_git": "staged"}),
        &[
            ("from_git", Some(json!("staged")), Some(json!("HEAD"))),
            ("full", Some(json!(false)), Some(json!(true))),
            (
                "paths",
                Some(json!(["src/a.rs"])),
                Some(json!(["src/b.rs"])),
            ),
        ],
    );

    // import_markdown needs an empty project so `replace=false` previews too.
    let dir2 = tempfile::tempdir().unwrap();
    let proj2 = dir2.path().join("proj");
    std::fs::create_dir_all(&proj2).unwrap();
    let doc = "<!-- generated by tsumugi; do not edit -->\n<!-- format: 2 -->\n## todo\n- [ ] `#001` Imported task\n";
    std::fs::write(proj2.join("a.md"), doc).unwrap();
    std::fs::write(proj2.join("b.md"), doc).unwrap();
    let db2 = dir2.path().join("t.db");
    let log2 = dir2.path().join("e.log");
    assert_variants(
        &proj2,
        &db2,
        &log2,
        "import_markdown",
        json!({"path": "a.md"}),
        &[
            ("path", Some(json!("a.md")), Some(json!("b.md"))),
            ("allow_lossy", Some(json!(false)), Some(json!(true))),
            ("replace", Some(json!(false)), Some(json!(true))),
        ],
    );
}

// `project` picks the project id (already in the token); changing to another
// project changes the token even though `project` is not in the fingerprint.
#[test]
fn project_argument_changes_the_token() {
    let (_dir, proj, db, log) = setup();
    let dir2 = tempfile::tempdir().unwrap();
    let other = dir2.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    // Register the second project so it has a different id.
    let r = call_tool_result(
        &other,
        &db,
        &log,
        "add_task",
        json!({"title": "other task"}),
    );
    assert_ne!(r["isError"], true, "{r}");
    let a = call_tool_result(
        &proj,
        &db,
        &log,
        "add_task",
        json!({"title": "x", "dry_run": true}),
    );
    let b = call_tool_result(
        &proj,
        &db,
        &log,
        "add_task",
        json!({"title": "x", "project": other.to_str().unwrap(), "dry_run": true}),
    );
    assert_ne!(token_of(&a), token_of(&b));
}
