// SPDX-License-Identifier: MIT OR Apache-2.0
//! B9: graph rendering, `critical_path --all-projects`, and `TSUMUGI_TOOLS`.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use tsumugi::db;
use tsumugi::graph::{escape, Format};
use tsumugi::store::Store;

fn setup() -> (Store, PathBuf, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("t.db");
    let store = Store::new(db::connect(&db_path).unwrap());
    (store, db_path, dir)
}

fn add(store: &Store, pid: i64, title: &str) -> String {
    store
        .add_task(
            pid,
            title,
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
        .id
}

/// True when a label has no raw hostile character. `#` is allowed only as the
/// start of a `#<digits>;` entity.
fn label_is_safe(label: &str) -> bool {
    let chars: Vec<char> = label.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '#' {
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_ascii_alphanumeric() {
                j += 1;
            }
            if j == i + 1 || j >= chars.len() || chars[j] != ';' {
                return false;
            }
            i = j + 1;
            continue;
        }
        if matches!(
            c,
            '"' | '[' | ']' | '(' | ')' | '`' | ';' | '|' | '\\' | '<'
        ) {
            return false;
        }
        i += 1;
    }
    true
}

/// Structural mermaid validation: every non-comment, non-empty line is a
/// `flowchart` header, a `subgraph`/`end`, a node `n<gid>["..."]`, or an edge
/// `n<gid> --> n<gid>`; brackets/quotes balance and no label holds a raw
/// hostile character. Returns an error string on any violation.
fn validate_mermaid(text: &str) -> Result<(), String> {
    let mut subgraphs = 0i32;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("%%") {
            continue;
        }
        if line == "flowchart TD" {
            continue;
        }
        if line.starts_with("subgraph ") {
            if !line.ends_with(']') {
                return Err(format!("bad subgraph: {line}"));
            }
            subgraphs += 1;
            continue;
        }
        if line == "end" {
            subgraphs -= 1;
            if subgraphs < 0 {
                return Err(format!("unbalanced end: {text}"));
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix('n') {
            if let Some((lhs, rhs)) = rest.split_once(" --> n") {
                if !lhs.chars().all(|c| c.is_ascii_digit())
                    || !rhs.chars().all(|c| c.is_ascii_digit())
                {
                    return Err(format!("bad edge: {line}"));
                }
                continue;
            }
        }
        let (alias, label) = line
            .split_once("[\"")
            .ok_or_else(|| format!("bad node line: {line}"))?;
        if !alias
            .strip_prefix('n')
            .is_some_and(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_digit()))
        {
            return Err(format!("bad alias: {line}"));
        }
        let label = label
            .strip_suffix("\"]")
            .ok_or_else(|| format!("bad label terminator: {line}"))?;
        // The label is `#<id> <title>`; only the title is escaped.
        let rest = label
            .strip_prefix('#')
            .ok_or_else(|| format!("label must start with '#': {line}"))?;
        let (id, title) = rest.split_once(' ').unwrap_or((rest, ""));
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit() || c == '.') {
            return Err(format!("bad task id in label: {line}"));
        }
        if !label_is_safe(title) {
            return Err(format!("raw hostile character in title: {line}"));
        }
    }
    if subgraphs != 0 {
        return Err(format!("unbalanced subgraphs: {text}"));
    }
    Ok(())
}

// B9-1: every hostile character is escaped, in both dialects.
#[test]
fn escaping_covers_all_characters() {
    let raw = "a\"b[c]d(e)f`g#h;i|j\\k<l\nm\tt";
    let mermaid = escape(Format::Mermaid, raw);
    let dot = escape(Format::Dot, raw);
    // Mermaid uses numeric entity references for every hostile character.
    for entity in [
        "#quot;", "#91;", "#93;", "#40;", "#41;", "#96;", "#35;", "#59;", "#124;", "#92;", "#60;",
    ] {
        assert!(mermaid.contains(entity), "missing {entity}: {mermaid}");
    }
    // Dot backslash-escapes each one.
    for escaped in [
        "\\\"", "\\[", "\\]", "\\(", "\\)", "\\`", "\\#", "\\;", "\\|", "\\\\",
    ] {
        assert!(dot.contains(escaped), "missing {escaped}: {dot}");
    }
    // Whitespace (newline/tab) collapses to a single space.
    assert!(!mermaid.contains('\n') && !mermaid.contains('\t'));
    assert!(!dot.contains('\n') && !dot.contains('\t'));
    assert!(mermaid.contains("l m t"), "whitespace collapsed: {mermaid}");
}

// B9-1: hostile titles do not break either output.
#[test]
fn hostile_titles_do_not_break_the_graph() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    let a = add(&store, pid, "a\"b[c]d(e)f`g#h;i|j");
    let b = add(&store, pid, "line1\nline2\twith tab");
    store
        .add_blockers(pid, &b, std::slice::from_ref(&a))
        .unwrap();

    let (project, _t) = store.graph(pid, 16, 300, false).unwrap();
    let mermaid = tsumugi::graph::render(Format::Mermaid, std::slice::from_ref(&project), false);
    validate_mermaid(&mermaid).unwrap();
    let dot = tsumugi::graph::render(Format::Dot, std::slice::from_ref(&project), false);
    assert!(dot.starts_with("// project: "), "{dot}");
    assert!(dot.contains("n0 [label=\"#1 "), "{dot}");
    assert!(dot.contains("n0 -> n1;"), "{dot}");
}

// B9-1: more than max-nodes reports truncation in the body.
#[test]
fn max_nodes_truncates() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    for i in 0..10 {
        add(&store, pid, &format!("t{i}"));
    }
    let (project, truncated) = store.graph(pid, 16, 4, false).unwrap();
    assert!(truncated);
    assert_eq!(project.nodes.len(), 4);
    let mermaid =
        tsumugi::graph::render(Format::Mermaid, std::slice::from_ref(&project), truncated);
    assert!(mermaid.contains("truncated"), "{mermaid}");
}

// B9-1: --all-projects splits into subgraphs.
#[test]
fn all_projects_subgraphs() {
    let (store, _db, _dir) = setup();
    let p1 = store.ensure_project("/p1", None).unwrap();
    let p2 = store.ensure_project("/p2", None).unwrap();
    add(&store, p1, "a");
    add(&store, p2, "b");
    let (projects, _t) = store.graph_all(16, 300, false).unwrap();
    assert_eq!(projects.len(), 2);
    let mermaid = tsumugi::graph::render(Format::Mermaid, &projects, false);
    assert_eq!(mermaid.matches("subgraph ").count(), 2, "{mermaid}");
    validate_mermaid(&mermaid).unwrap();
    let dot = tsumugi::graph::render(Format::Dot, &projects, false);
    assert_eq!(dot.matches("subgraph cluster_").count(), 2, "{dot}");
}

// B9-2: --all-projects returns the longest chain and its project id.
#[test]
fn critical_path_all_projects() {
    let (store, _db, _dir) = setup();
    let p1 = store.ensure_project("/p1", None).unwrap();
    let p2 = store.ensure_project("/p2", None).unwrap();
    // p1: a 3-chain; p2: a 2-chain.
    let a = add(&store, p1, "a");
    let b = add(&store, p1, "b");
    let c = add(&store, p1, "c");
    store
        .add_blockers(p1, &b, std::slice::from_ref(&a))
        .unwrap();
    store
        .add_blockers(p1, &c, std::slice::from_ref(&b))
        .unwrap();
    let d = add(&store, p2, "d");
    let e = add(&store, p2, "e");
    store
        .add_blockers(p2, &e, std::slice::from_ref(&d))
        .unwrap();

    let cp = store.critical_path_all().unwrap();
    assert_eq!(cp.project_id, p1, "the longer project wins");
    assert_eq!(cp.length, 3);
}

// B9-3: `TSUMUGI_TOOLS` filters at registration; unknown names fail startup.
fn list_and_call(env: &[(&str, &str)], tool: &str) -> (Vec<String>, serde_json::Value) {
    let dir = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_tsumugi"))
        .env("TSUMUGI_DB", dir.path().join("t.db"))
        .env("TSUMUGI_ERROR_LOG", dir.path().join("errors.log"))
        .current_dir(dir.path())
        .envs(env.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for msg in [
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize",
            "params":{"protocolVersion":"2025-11-25","capabilities":{},
                      "clientInfo":{"name":"t","version":"1"}}}),
        serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
        serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/call",
            "params":{"name":tool,"arguments":{"title":"x"}}}),
    ] {
        writeln!(stdin, "{msg}").unwrap();
    }
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    let mut names = Vec::new();
    let mut call = serde_json::Value::Null;
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(line) {
            match value.get("id").and_then(|v| v.as_i64()) {
                Some(2) => {
                    names = value["result"]["tools"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|t| t["name"].as_str().unwrap().to_string())
                        .collect();
                }
                Some(3) => call = value,
                _ => {}
            }
        }
    }
    (names, call)
}

#[test]
fn tool_filter_limits_and_rejects_unknown() {
    let (names, call) = list_and_call(&[("TSUMUGI_TOOLS", "ready,list_tasks")], "add_task");
    assert_eq!(names.len(), 2, "{names:?}");
    assert!(names.contains(&"ready".to_string()));
    assert!(names.contains(&"list_tasks".to_string()));
    // A filtered-out tool is `tool not found`.
    let err = call["error"]["message"].as_str().unwrap_or_default();
    assert!(err.contains("tool not found"), "{call}");

    // An unknown name fails startup.
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_tsumugi"))
        .env("TSUMUGI_DB", dir.path().join("t.db"))
        .env("TSUMUGI_TOOLS", "ready,nope")
        .current_dir(dir.path())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!out.status.success(), "startup must fail");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("UNKNOWN_TOOL_FILTER"), "{stderr}");
}

// B9/0.2.14: unfiltered, all 37 tools are visible.
#[test]
fn all_tools_visible_by_default() {
    let (names, _call) = list_and_call(&[], "ready");
    assert_eq!(names.len(), 37, "{names:?}");
}

// B9/0.3.0: TSUMUGI_TOOLS presets are opt-in; the default stays all 37.
#[test]
fn tool_presets_select_documented_sets() {
    let (read, call) = list_and_call(&[("TSUMUGI_TOOLS", "read")], "add_task");
    let read_set: std::collections::BTreeSet<String> = read.into_iter().collect();
    let expected_read: std::collections::BTreeSet<String> = [
        "activity",
        "errors",
        "find_duplicates",
        "get_active_tasks",
        "get_task",
        "list_projects",
        "list_tasks",
        "project_info",
        "ready",
        "stats",
        "unblocks",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    assert_eq!(read_set, expected_read);
    for excluded in [
        "compact",
        "compact_apply",
        "uncompact",
        "graph",
        "critical_path",
        "add_task",
    ] {
        assert!(!read_set.contains(excluded), "{excluded} leaked into read");
    }
    let err = call["error"]["message"].as_str().unwrap_or_default();
    assert!(err.contains("tool not found"), "{call}");

    let (readwrite, _) = list_and_call(&[("TSUMUGI_TOOLS", "readwrite")], "ready");
    assert_eq!(readwrite.len(), 25, "{readwrite:?}");
    for included in ["get_task", "add_task", "update_task", "add_note", "views"] {
        assert!(
            readwrite.contains(&included.to_string()),
            "{included} missing from readwrite"
        );
    }
    for excluded in [
        "compact",
        "compact_apply",
        "uncompact",
        "graph",
        "critical_path",
        "hook_install",
        "import_markdown",
        "export_markdown",
    ] {
        assert!(
            !readwrite.contains(&excluded.to_string()),
            "{excluded} leaked into readwrite"
        );
    }

    let (full, _) = list_and_call(&[("TSUMUGI_TOOLS", "full")], "ready");
    assert_eq!(full.len(), 37, "{full:?}");
    assert!(full.contains(&"compact".to_string()));
    assert!(full.contains(&"graph".to_string()));

    // A preset token composes with explicit names in a comma list.
    let (composed, _) = list_and_call(&[("TSUMUGI_TOOLS", "read,graph")], "graph");
    assert_eq!(composed.len(), 12, "{composed:?}");
    assert!(composed.contains(&"graph".to_string()));
}

// Point 2: the validator actually rejects raw hostile characters, so the
// escaping tests above are meaningful. Each raw character must fail.
#[test]
fn validator_rejects_raw_characters() {
    for raw in ['"', '[', ']', '(', ')', '`', ';', '|', '\\', '<'] {
        let text = format!("flowchart TD\n    n0[\"#1 a{raw}b\"]\n");
        assert!(
            validate_mermaid(&text).is_err(),
            "validator accepted raw {raw:?}"
        );
    }
    // A raw `#` that is not a `#<name>;` entity is also rejected.
    let text = "flowchart TD\n    n0[\"#1 a#b\"]\n";
    assert!(validate_mermaid(text).is_err(), "validator accepted raw #");
    // And a well-formed entity is accepted.
    let ok = "flowchart TD\n    n0[\"#1 a#35;b\"]\n";
    assert!(validate_mermaid(ok).is_ok(), "{ok}");
}

// Point 4: nodes dropped by --max-nodes do not leave dangling edges.
#[test]
fn max_nodes_drops_edges_to_dropped_nodes() {
    let (store, _db, _dir) = setup();
    let pid = store.ensure_project("/p", None).unwrap();
    // a -> b -> c -> d, keep only the first two nodes.
    let a = add(&store, pid, "a");
    let b = add(&store, pid, "b");
    let c = add(&store, pid, "c");
    let d = add(&store, pid, "d");
    store
        .add_blockers(pid, &b, std::slice::from_ref(&a))
        .unwrap();
    store
        .add_blockers(pid, &c, std::slice::from_ref(&b))
        .unwrap();
    store
        .add_blockers(pid, &d, std::slice::from_ref(&c))
        .unwrap();

    let (project, truncated) = store.graph(pid, 16, 2, false).unwrap();
    assert!(truncated);
    assert_eq!(project.nodes.len(), 2);
    // No edge references a dropped node.
    for (from, to) in &project.edges {
        assert!(*from < project.nodes.len() && *to < project.nodes.len());
    }
    // a -> b survives; b -> c (c dropped) does not.
    assert_eq!(project.edges.len(), 1, "{:?}", project.edges);
}
