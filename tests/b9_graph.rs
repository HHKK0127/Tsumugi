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

/// Structural mermaid validation: every non-comment, non-empty line is a
/// `flowchart` header, a `subgraph`/`end`, a node `n<gid>["..."]`, or an edge
/// `n<gid> --> n<gid>`, and brackets/quotes balance.
fn validate_mermaid(text: &str) {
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
            assert!(line.ends_with(']'), "bad subgraph: {line}");
            subgraphs += 1;
            continue;
        }
        if line == "end" {
            subgraphs -= 1;
            assert!(subgraphs >= 0, "unbalanced end: {text}");
            continue;
        }
        if let Some(rest) = line.strip_prefix("n") {
            if let Some((lhs, rhs)) = rest.split_once(" --> n") {
                assert!(lhs.chars().all(|c| c.is_ascii_digit()), "{line}");
                assert!(rhs.chars().all(|c| c.is_ascii_digit()), "{line}");
                continue;
            }
        }
        // node line: n<gid>["#id title"]
        let (alias, label) = line.split_once("[\"").expect("node line");
        assert!(
            alias
                .strip_prefix('n')
                .is_some_and(|d| d.chars().all(|c| c.is_ascii_digit())),
            "bad alias: {line}"
        );
        assert!(label.ends_with("\"]"), "bad label: {line}");
    }
    assert_eq!(subgraphs, 0, "unbalanced subgraphs: {text}");
}

// B9-1: every hostile character is escaped, in both dialects.
#[test]
fn escaping_covers_all_characters() {
    let raw = "a\"b[c]d(e)f`g#h;i|j\nk\tt";
    let mermaid = escape(Format::Mermaid, raw);
    let dot = escape(Format::Dot, raw);
    // Mermaid uses numeric entity references for every hostile character.
    for entity in [
        "#quot;", "#91;", "#93;", "#40;", "#41;", "#96;", "#35;", "#59;", "#124;",
    ] {
        assert!(mermaid.contains(entity), "missing {entity}: {mermaid}");
    }
    // Dot backslash-escapes each one.
    for escaped in [
        "\\\"", "\\[", "\\]", "\\(", "\\)", "\\`", "\\#", "\\;", "\\|",
    ] {
        assert!(dot.contains(escaped), "missing {escaped}: {dot}");
    }
    // Whitespace (newline/tab) collapses to a single space.
    assert!(!mermaid.contains('\n') && !mermaid.contains('\t'));
    assert!(!dot.contains('\n') && !dot.contains('\t'));
    assert!(mermaid.contains("j k t"), "words kept: {mermaid}");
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
    validate_mermaid(&mermaid);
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
    validate_mermaid(&mermaid);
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

// B9: unfiltered, all 33 tools are visible.
#[test]
fn all_tools_visible_by_default() {
    let (names, _call) = list_and_call(&[], "ready");
    assert_eq!(names.len(), 33, "{names:?}");
}
