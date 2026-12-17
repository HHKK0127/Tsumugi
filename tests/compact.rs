// SPDX-License-Identifier: MIT OR Apache-2.0
//! 0.3.0 A11: note/body compaction (`compact`, `compact_apply`, `uncompact`).

use std::path::Path;
use std::process::Command;

use serde_json::Value;
use tsumugi::db;
use tsumugi::store::{ImportedTask, Store, TaskUpdate};

fn setup() -> (Store, tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_str().unwrap().to_string();
    let store = Store::new(db::connect(&dir.path().join("t.db")).unwrap());
    (store, dir, root)
}

fn add(
    store: &Store,
    pid: i64,
    title: &str,
    status: &str,
    description: Option<&str>,
    note: Option<&str>,
) -> String {
    store
        .add_task(
            pid,
            title,
            description,
            Some(status),
            None,
            None,
            None,
            &[],
            None,
            note,
            None,
        )
        .unwrap()
        .id
}

fn set_updated(store: &Store, dir: &tempfile::TempDir, id: &str, at: &str) {
    let _ = store;
    let conn = rusqlite::Connection::open(dir.path().join("t.db")).unwrap();
    conn.execute(
        "UPDATE tasks SET updated_at = ?1 WHERE id = ?2",
        rusqlite::params![at, id],
    )
    .unwrap();
}

fn run(root: &str, db: &Path, args: &[&str]) -> (String, String, i32) {
    let out = Command::new(env!("CARGO_BIN_EXE_tsumugi"))
        .args(["--root", root, "--db", db.to_str().unwrap()])
        .args(args)
        .output()
        .unwrap();
    (
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
        out.status.code().unwrap_or(-1),
    )
}

#[test]
fn compact_candidates_filter_rules() {
    let (store, dir, root) = setup();
    let pid = store.ensure_project(&root, None).unwrap();
    let long = "x".repeat(300);
    let long_note = format!("{long}\nTAIL");
    let old = "2020-01-01T00:00:00Z";

    let done = add(&store, pid, "old done", "done", None, Some(&long_note));
    let archived = add(&store, pid, "old archived", "archived", None, Some(&long));
    let in_progress = add(
        &store,
        pid,
        "old in progress",
        "in_progress",
        None,
        Some(&long),
    );
    let short = add(&store, pid, "old short", "done", None, Some("short body"));
    let recent = add(&store, pid, "recent done", "done", None, Some(&long));
    let desc_only = add(&store, pid, "long description", "done", Some(&long), None);
    let sr_short = add(
        &store,
        pid,
        "source ref short",
        "done",
        None,
        Some("ai-todo:#9\n\nshort"),
    );
    let sr_long = add(
        &store,
        pid,
        "source ref long",
        "done",
        None,
        Some(&format!("ai-todo:#145\n\n{long}")),
    );
    for id in [
        &done,
        &archived,
        &in_progress,
        &short,
        &desc_only,
        &sr_short,
        &sr_long,
    ] {
        set_updated(&store, &dir, id, old);
    }
    let candidates = store
        .compact_candidates(pid, "2021-01-01T00:00:07Z", 100)
        .unwrap();
    let ids: Vec<&str> = candidates.iter().map(|c| c.id.as_str()).collect();
    for expected in [&done, &archived, &desc_only, &sr_long] {
        assert!(
            ids.contains(&expected.as_str()),
            "missing {expected}: {ids:?}"
        );
    }
    for excluded in [&in_progress, &short, &recent, &sr_short] {
        assert!(
            !ids.contains(&excluded.as_str()),
            "unexpected {excluded}: {ids:?}"
        );
    }
    let found = candidates.iter().find(|c| c.id == done).unwrap();
    assert!(found.body.contains("TAIL"), "candidate returns full body");
    assert!(found.chars >= 300);
}

#[test]
fn compact_apply_archives_and_uncompact_restores() {
    use tsumugi::invariants;
    let (store, dir, root) = setup();
    let pid = store.ensure_project(&root, None).unwrap();
    let long = format!("{}\\n{}", "a".repeat(150), "z".repeat(150));
    let id = add(
        &store,
        pid,
        "long body",
        "done",
        Some("original description"),
        Some(&format!("ai-todo:#145\n\n{long}")),
    );
    store.add_note(pid, &id, "second note").unwrap();
    let before = store.get_task(pid, &id).unwrap().unwrap();
    assert_eq!(before.notes.len(), 2);

    let plan = store.compact_plan(pid, &id, "  brief summary  ").unwrap();
    assert_eq!(plan.notes, 2);
    assert_eq!(plan.summary, "brief summary");
    assert!(plan.old_chars > 300);
    let err = store
        .compact_apply(pid, &id, "   ")
        .unwrap_err()
        .to_string();
    assert!(err.contains("summary must not be empty"), "{err}");
    let outcome = store.compact_apply(pid, &id, "  brief summary  ").unwrap();
    assert_eq!(outcome.notes, 2);
    assert_eq!(outcome.summary_chars, "brief summary".len());

    let after = store.get_task(pid, &id).unwrap().unwrap();
    assert_eq!(after.description, None);
    assert_eq!(after.notes.len(), 1);
    assert_eq!(after.notes[0].body, "ai-todo:#145\n\nbrief summary");
    assert_eq!(after.version, before.version + 1);
    assert!(store.is_compacted(pid, &id).unwrap());
    let detail = tsumugi::ops::task_detail_json(&store, pid, &root, &id)
        .unwrap()
        .unwrap();
    assert_eq!(detail["compacted"], true);
    assert_eq!(detail["source_ref"], "ai-todo:#145");

    let activity = store.activity(pid, Some(&id), None, 10).unwrap();
    let compact_row = activity
        .iter()
        .find(|row| row.action == "compact")
        .expect("compact activity row");
    assert_eq!(compact_row.field.as_deref(), Some("body"));
    assert_eq!(compact_row.new_value.as_deref(), Some("brief summary"));
    let archived = compact_row.old_value.as_deref().unwrap();
    assert!(archived.contains("original description"), "{archived}");
    assert!(archived.contains("ai-todo:#145"), "{archived}");
    assert!(archived.contains("second note"), "{archived}");
    assert!(
        archived.len() > 300,
        "full original must be stored, not truncated: {}",
        archived.len()
    );

    // Double compaction, empty summary, and non-terminal tasks are refused.
    let err = store
        .compact_apply(pid, &id, "again")
        .unwrap_err()
        .to_string();
    assert!(err.contains("already compacted"), "{err}");
    let other = add(&store, pid, "active", "in_progress", None, Some(&long));
    let err = store
        .compact_apply(pid, &other, "x")
        .unwrap_err()
        .to_string();
    assert!(err.contains("done/archived"), "{err}");
    // Invariants: compacted summary non-empty and original recoverable.
    let conn = rusqlite::Connection::open(dir.path().join("t.db")).unwrap();
    let violations = invariants::run_all(&conn).unwrap();
    assert!(
        !violations.iter().any(|v| v.check.starts_with("COMPACTED_")),
        "clean compaction invariant violations: {violations:?}"
    );

    let up = store.uncompact_plan(pid, &id).unwrap();
    assert_eq!(up.notes, 2);
    let restored = store.uncompact(pid, &id).unwrap();
    assert_eq!(restored.notes, 2);
    assert!(!store.is_compacted(pid, &id).unwrap());
    let back = store.get_task(pid, &id).unwrap().unwrap();
    assert_eq!(back.description.as_deref(), Some("original description"));
    assert_eq!(back.notes.len(), 2);
    assert_eq!(back.notes[0].body, before.notes[0].body);
    assert_eq!(back.notes[0].created_at, before.notes[0].created_at);
    assert_eq!(back.notes[1].body, "second note");
    let err = store.uncompact(pid, &id).unwrap_err().to_string();
    assert!(err.contains("not compacted"), "{err}");

    // Corrupting the archive makes invariants fire.
    store.compact_apply(pid, &id, "second summary").unwrap();
    conn.execute(
        "UPDATE activity_log SET new_value = '' WHERE action = 'compact' AND task_id = ?1",
        rusqlite::params![id],
    )
    .unwrap();
    let violations = invariants::run_all(&conn).unwrap();
    assert!(violations
        .iter()
        .any(|v| v.check == "COMPACTED_SUMMARY_EMPTY"));
    conn.execute(
        "UPDATE activity_log SET new_value = 'ok', old_value = '' WHERE action = 'compact' AND task_id = ?1",
        rusqlite::params![id],
    )
    .unwrap();
    let violations = invariants::run_all(&conn).unwrap();
    assert!(violations
        .iter()
        .any(|v| v.check == "COMPACTED_ORIGINAL_MISSING"));
}

// 0.3.0 A11: a `--replace` boundary resets the compacted marker; old compact
// activity rows before the replace row belong to the replaced task.
#[test]
fn compact_marker_respects_replace_boundary() {
    let (store, _dir, root) = setup();
    let pid = store.ensure_project(&root, None).unwrap();
    let id = add(
        &store,
        pid,
        "old task",
        "done",
        None,
        Some(&"o".repeat(300)),
    );
    store.compact_apply(pid, &id, "old summary").unwrap();
    assert!(store.is_compacted(pid, &id).unwrap());

    store
        .apply_import(
            pid,
            true,
            &[ImportedTask {
                id: id.clone(),
                title: "replacement task".to_string(),
                status: "done".to_string(),
                parent_id: None,
                sources: Vec::new(),
            }],
        )
        .unwrap();
    let fresh = store.get_task(pid, &id).unwrap().unwrap();
    assert_eq!(fresh.title, "replacement task");
    assert!(
        !store.is_compacted(pid, &id).unwrap(),
        "pre-replace compact marker must not mark the replacement task"
    );
    let err = store.uncompact(pid, &id).unwrap_err().to_string();
    assert!(err.contains("not compacted"), "{err}");

    // The replacement task can be compacted and uncompacted normally.
    store.add_note(pid, &id, "fresh original body").unwrap();
    let outcome = store.compact_apply(pid, &id, "fresh summary").unwrap();
    assert_eq!(outcome.notes, 1);
    let restored = store.uncompact(pid, &id).unwrap();
    assert_eq!(restored.notes, 1);
    let task = store.get_task(pid, &id).unwrap().unwrap();
    assert_eq!(task.notes[0].body, "fresh original body");
}

// 0.2.14 stage 2: --limit/--offset with total and truncated in the response.
#[test]
fn compact_pagination_reports_total_and_truncated() {
    let (store, dir, root) = setup();
    let pid = store.ensure_project(&root, None).unwrap();
    let long = "p".repeat(300);
    let mut ids = Vec::new();
    for i in 0..3 {
        let id = add(
            &store,
            pid,
            &format!("page task {i}"),
            "done",
            None,
            Some(&long),
        );
        set_updated(&store, &dir, &id, "2020-01-01T00:00:00Z");
        ids.push(id);
    }
    let db = dir.path().join("t.db");

    let (out, err, code) = run(
        &root,
        &db,
        &[
            "compact",
            "--older-than",
            "30",
            "--limit",
            "2",
            "--offset",
            "0",
            "--json",
        ],
    );
    assert_eq!(code, 0, "{err}");
    let first: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(first["total"], 3, "{out}");
    assert_eq!(first["truncated"], true, "{out}");
    assert_eq!(first["records"].as_array().unwrap().len(), 2, "{out}");
    let first_ids: Vec<String> = first["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap().to_string())
        .collect();

    let (out, err, code) = run(
        &root,
        &db,
        &[
            "compact",
            "--older-than",
            "30",
            "--limit",
            "2",
            "--offset",
            "2",
            "--json",
        ],
    );
    assert_eq!(code, 0, "{err}");
    let second: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(second["total"], 3, "{out}");
    assert_eq!(second["truncated"], false, "{out}");
    let second_records = second["records"].as_array().unwrap();
    assert_eq!(second_records.len(), 1, "{out}");
    let second_id = second_records[0]["id"].as_str().unwrap();
    assert!(!first_ids.iter().any(|id| id == second_id), "{out}");
    assert!(ids.contains(&second_id.to_string()));

    // Human output carries the same fields.
    let (out, err, code) = run(
        &root,
        &db,
        &["compact", "--older-than", "30", "--limit", "1"],
    );
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("total=3"), "{out}");
    assert!(out.contains("truncated=true"), "{out}");
}

// 0.2.14 stage 3: compact is scoped to the current project only.
#[test]
fn compact_is_project_scoped() {
    let (store, dir, root) = setup();
    let pid = store.ensure_project(&root, None).unwrap();
    let long = "s".repeat(300);
    let current = add(&store, pid, "current old task", "done", None, Some(&long));
    set_updated(&store, &dir, &current, "2020-01-01T00:00:00Z");

    let other_pid = store.ensure_project("/other/project", None).unwrap();
    // Give the other project a distinct task id (2) so leakage is visible.
    let _ = store
        .add_task(
            other_pid,
            "other placeholder",
            None,
            Some("todo"),
            None,
            None,
            None,
            &[],
            None,
            None,
            None,
        )
        .unwrap();
    let other = store
        .add_task(
            other_pid,
            "other old task",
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
    assert_eq!(other, "2");
    {
        let conn = rusqlite::Connection::open(dir.path().join("t.db")).unwrap();
        conn.execute(
            "UPDATE tasks SET updated_at = '2020-01-01T00:00:00Z'
              WHERE project_id = ?1 AND id = ?2",
            rusqlite::params![other_pid, other],
        )
        .unwrap();
    }

    let all = store
        .compact_candidates(pid, "2021-01-01T00:00:00Z", 100)
        .unwrap();
    let ids: Vec<&str> = all.iter().map(|c| c.id.as_str()).collect();
    assert!(ids.contains(&current.as_str()), "{ids:?}");
    assert!(!ids.contains(&"2"), "{ids:?}");
    assert_eq!(ids.len(), 1, "other project must not leak: {ids:?}");

    let db = dir.path().join("t.db");
    let (out, err, code) = run(&root, &db, &["compact", "--older-than", "30", "--json"]);
    assert_eq!(code, 0, "{err}");
    let value: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(value["total"], 1, "{out}");
    assert_eq!(value["records"][0]["id"], current.as_str());
    assert_eq!(value["records"][0]["title"], "current old task");
}

// 0.2.14 stage 1: activity_log boundary helper applies to in_progress_since
// too (old task #1's status row must not leak into a --replace'd task #1).
#[test]
fn replace_boundary_resets_in_progress_since() {
    let (store, dir, root) = setup();
    let pid = store.ensure_project(&root, None).unwrap();
    let id = add(&store, pid, "old in progress", "todo", None, None);
    store
        .update_task(
            pid,
            &id,
            TaskUpdate {
                status: Some("in_progress".to_string()),
                ..Default::default()
            },
            None,
        )
        .unwrap();
    {
        let conn = rusqlite::Connection::open(dir.path().join("t.db")).unwrap();
        conn.execute(
            "UPDATE activity_log SET at = '2000-01-01T00:00:00Z'
              WHERE project_id = ?1 AND task_id = ?2
                AND action = 'status' AND new_value = 'in_progress'",
            rusqlite::params![pid, id],
        )
        .unwrap();
    }
    assert_eq!(
        store.in_progress_since(pid, &id).unwrap().as_deref(),
        Some("2000-01-01T00:00:00Z")
    );

    store
        .apply_import(
            pid,
            true,
            &[ImportedTask {
                id: id.clone(),
                title: "new in progress".to_string(),
                status: "in_progress".to_string(),
                parent_id: None,
                sources: Vec::new(),
            }],
        )
        .unwrap();
    assert_eq!(
        store.get_task(pid, &id).unwrap().unwrap().status,
        "in_progress"
    );
    assert_eq!(
        store.in_progress_since(pid, &id).unwrap(),
        None,
        "the pre-replace in_progress row belongs to the old task"
    );
    assert_eq!(
        tsumugi::ops::task_detail_json(&store, pid, &root, &id)
            .unwrap()
            .unwrap()["elapsed_seconds"],
        Value::Null
    );

    // A new in_progress transition after the replace uses the new row's time.
    store
        .update_task(
            pid,
            &id,
            TaskUpdate {
                status: Some("todo".to_string()),
                ..Default::default()
            },
            None,
        )
        .unwrap();
    store
        .update_task(
            pid,
            &id,
            TaskUpdate {
                status: Some("in_progress".to_string()),
                ..Default::default()
            },
            None,
        )
        .unwrap();
    let since = store.in_progress_since(pid, &id).unwrap().unwrap();
    assert_ne!(since, "2000-01-01T00:00:00Z");
    let detail = tsumugi::ops::task_detail_json(&store, pid, &root, &id)
        .unwrap()
        .unwrap();
    let elapsed = detail["elapsed_seconds"].as_i64().unwrap();
    assert!(
        (0..=86_400).contains(&elapsed),
        "elapsed must derive from the new row, not year 2000: {elapsed}"
    );
}

// `import_markdown` CAN create in_progress tasks: the parser takes the status
// from the `## in_progress` section and apply_import accepts it.
#[test]
fn import_markdown_creates_in_progress_status() {
    let (_store, dir, root) = setup();
    let db = dir.path().join("t.db");
    let md = dir.path().join("in.md");
    std::fs::write(
        &md,
        "<!-- generated by tsumugi; do not edit -->\n<!-- format: 2 -->\n## in_progress\n- [ ] `#001` working\n",
    )
    .unwrap();
    let (out, err, code) = run(&root, &db, &["import_markdown", md.to_str().unwrap()]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("imported 1 task(s)"), "{out}");
    let (out, err, code) = run(&root, &db, &["show", "1"]);
    assert_eq!(code, 0, "{err}");
    let value: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(value["status"], "in_progress", "{out}");
}

#[test]
fn compact_cli_dry_run_and_plan_token() {
    let (store, dir, root) = setup();
    let pid = store.ensure_project(&root, None).unwrap();
    let id = add(
        &store,
        pid,
        "cli compact",
        "done",
        None,
        Some(&format!("{}\nEND", "y".repeat(300))),
    );
    set_updated(&store, &dir, &id, "2020-01-01T00:00:00Z");
    let db = dir.path().join("t.db");

    let (out, err, code) = run(&root, &db, &["compact", "--older-than", "30", "--json"]);
    assert_eq!(code, 0, "{err}");
    let value: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(value["total"], 1, "{out}");
    assert_eq!(value["records"][0]["id"], "1");
    assert!(value["records"][0]["body"]
        .as_str()
        .unwrap()
        .contains("END"));

    // Dry-run does not write.
    let (out, err, code) = run(
        &root,
        &db,
        &["compact_apply", "1", "--summary", "sum", "--dry-run"],
    );
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("dry-run: would compact #1"), "{out}");
    let token = out
        .lines()
        .find_map(|l| l.strip_prefix("plan_token: "))
        .unwrap()
        .trim()
        .to_string();
    {
        let s = Store::new(db::connect(&db).unwrap());
        assert_eq!(s.get_task(pid, "1").unwrap().unwrap().notes.len(), 1);
        assert_eq!(
            s.get_task(pid, "1").unwrap().unwrap().notes[0].body.len(),
            304
        );
    }

    // Wrong token: mismatch, zero writes.
    let (_out, err, code) = run(
        &root,
        &db,
        &[
            "compact_apply",
            "1",
            "--summary",
            "sum",
            "--plan-token",
            &"0".repeat(64),
        ],
    );
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("PLAN_TOKEN_MISMATCH"), "{err}");
    {
        let s = Store::new(db::connect(&db).unwrap());
        assert!(s.get_task(pid, "1").unwrap().unwrap().notes[0].body.len() > 300);
    }

    // Correct token applies.
    let (out, err, code) = run(
        &root,
        &db,
        &[
            "compact_apply",
            "1",
            "--summary",
            "sum",
            "--plan-token",
            &token,
        ],
    );
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("compacted #1"), "{out}");
    {
        let s = Store::new(db::connect(&db).unwrap());
        let task = s.get_task(pid, "1").unwrap().unwrap();
        assert_eq!(task.notes.len(), 1);
        assert_eq!(task.notes[0].body, "sum");
        assert!(s.is_compacted(pid, "1").unwrap());
    }

    // Uncompact dry-run + wrong token + correct token.
    let (out, err, code) = run(&root, &db, &["uncompact", "1", "--dry-run"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("dry-run: would uncompact #1"), "{out}");
    let utoken = out
        .lines()
        .find_map(|l| l.strip_prefix("plan_token: "))
        .unwrap()
        .trim()
        .to_string();
    let (_out, err, code) = run(
        &root,
        &db,
        &["uncompact", "1", "--plan-token", &"0".repeat(64)],
    );
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("PLAN_TOKEN_MISMATCH"), "{err}");
    let (out, err, code) = run(&root, &db, &["uncompact", "1", "--plan-token", &utoken]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("uncompacted #1"), "{out}");
    {
        let s = Store::new(db::connect(&db).unwrap());
        let task = s.get_task(pid, "1").unwrap().unwrap();
        assert_eq!(task.notes.len(), 1);
        assert!(task.notes[0].body.len() > 300);
        assert!(!s.is_compacted(pid, "1").unwrap());
    }

    // Validation errors are coded + exit 2.
    let (_out, err, code) = run(&root, &db, &["compact_apply", "1", "--summary", "   "]);
    assert_eq!(code, 2, "{err}");
    assert!(
        err.contains("VALIDATION: summary must not be empty"),
        "{err}"
    );
}
