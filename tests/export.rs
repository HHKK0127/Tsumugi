// SPDX-License-Identifier: MIT OR Apache-2.0
//! Export/import acceptance tests (spec 3.7, conditions 19-39).

use std::path::{Path, PathBuf};
use std::process::Command;

use tsumugi::config::Config;
use tsumugi::db;
use tsumugi::export;
use tsumugi::ops::export_path;
use tsumugi::store::Store;

fn setup() -> (Store, tempfile::TempDir, PathBuf, i64) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let store = Store::new(db::connect(&path).unwrap());
    let root = dir.path().to_path_buf();
    let pid = store.ensure_project(root.to_str().unwrap(), None).unwrap();
    (store, dir, root, pid)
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

fn content_of(store: &Store, pid: i64, root: &Path) -> String {
    let cfg = Config::default();
    export::export_markdown(store, pid, root, &cfg, false, false).unwrap();
    std::fs::read_to_string(export_path(root, &cfg)).unwrap()
}

// 37: empty project exports successfully, header only.
#[test]
fn empty_project_exports_header_only() {
    let (store, _d, root, pid) = setup();
    let content = content_of(&store, pid, &root);
    assert!(content.contains("<!-- format: 2 -->"));
    assert!(content.contains("<!-- gid:"));
    assert!(!content.contains("## "), "no sections for an empty project");
}

// 19 + 26: a second export is unchanged and does not touch mtime.
#[test]
fn second_export_is_unchanged_and_keeps_mtime() {
    let (store, _d, root, pid) = setup();
    for title in ["a", "b", "c"] {
        add(&store, pid, title);
    }
    let cfg = Config::default();
    export::export_markdown(&store, pid, &root, &cfg, false, false).unwrap();
    let path = export_path(&root, &cfg);
    let mtime1 = std::fs::metadata(&path).unwrap().modified().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));

    let outcome = export::export_markdown(&store, pid, &root, &cfg, false, false).unwrap();
    assert!(!outcome.changed, "second export must be unchanged");
    let mtime2 = std::fs::metadata(&path).unwrap().modified().unwrap();
    assert_eq!(mtime1, mtime2, "unchanged export must not rewrite the file");
}

// 17: --check reports "changed" when out of date, without writing.
#[test]
fn check_reports_out_of_date_without_writing() {
    let (store, _d, root, pid) = setup();
    add(&store, pid, "one");
    let cfg = Config::default();
    let path = export_path(&root, &cfg);
    let outcome = export::export_markdown(&store, pid, &root, &cfg, true, false).unwrap();
    assert!(outcome.changed);
    assert!(!path.exists(), "check must not write");
}

// 21 (cond 24): mixed-width ids still align their closing backtick.
#[test]
fn mixed_width_ids_align() {
    let (store, _d, root, pid) = setup();
    for i in 0..10 {
        add(&store, pid, &format!("task {i}"));
    }
    let content = content_of(&store, pid, &root);
    let cols: Vec<usize> = content
        .lines()
        .filter(|l| l.starts_with("- ["))
        .filter_map(|l| l.rfind('`'))
        .collect();
    assert!(cols.len() >= 10);
    assert!(
        cols.iter().all(|c| *c == cols[0]),
        "backticks must align: {cols:?}"
    );
}

// 25 (cond 22): adding a wider id grows the id width in the header.
#[test]
fn id_width_grows_with_more_digits() {
    let (store, _d, root, pid) = setup();
    for i in 0..99 {
        add(&store, pid, &format!("task {i}"));
    }
    let before = content_of(&store, pid, &root);
    assert!(before.contains("idw: 2"), "{before}");
    add(&store, pid, "task 100");
    let after = content_of(&store, pid, &root);
    assert!(
        after.contains("idw: 3"),
        "idw must grow at 100 tasks:\n{after}"
    );
}

// 32 (cond 29) + 36: deep ids cap gid at 12 and drop zero-padding.
#[test]
fn deep_ids_cap_gid_and_drop_padding() {
    let (store, _d, root, pid) = setup();
    // Force very wide render ids with 4 nested levels of wide segments.
    store
        .import_task(pid, "1000", "root", "todo", None, None, None, "medium")
        .unwrap();
    store
        .import_task(
            pid,
            "1000.2000",
            "mid",
            "todo",
            Some("1000"),
            None,
            None,
            "medium",
        )
        .unwrap();
    store
        .import_task(
            pid,
            "1000.2000.3000",
            "leaf",
            "todo",
            Some("1000.2000"),
            None,
            None,
            "medium",
        )
        .unwrap();
    let content = content_of(&store, pid, &root);
    assert!(content.contains("<!-- gid: 12 -->"), "{content}");
    assert!(
        content.contains("<!-- idw: 1 -->"),
        "zero-padding must be dropped:\n{content}"
    );
}

// 35 (cond 23): a CRLF file is still recognised as unchanged.
#[test]
fn crlf_file_is_still_unchanged() {
    let (store, _d, root, pid) = setup();
    add(&store, pid, "crlf task");
    let cfg = Config::default();
    let path = export_path(&root, &cfg);
    export::export_markdown(&store, pid, &root, &cfg, false, false).unwrap();

    // Rewrite the file with CRLF line endings, as a Windows checkout would.
    let lf = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, lf.replace('\n', "\r\n")).unwrap();

    let outcome = export::export_markdown(&store, pid, &root, &cfg, false, false).unwrap();
    assert!(!outcome.changed, "CRLF must not defeat unchanged");
}

// 31 (cond 28): a generated header without a format line is an error.
#[test]
fn missing_format_line_is_an_error() {
    let (_store, _d, root, _pid) = setup();
    let cfg = Config::default();
    let path = export_path(&root, &cfg);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        "<!-- generated by tsumugi; do not edit -->\n<!-- gid: 4 -->\n",
    )
    .unwrap();
    let err = export::export_markdown(&_store, _pid, &root, &cfg, false, false)
        .unwrap_err()
        .to_string();
    assert!(err.contains("unknown format"), "{err}");
}

// 29 (cond 26): a format-1 file migrates to format 2.
#[test]
fn format1_file_migrates() {
    let (store, _d, root, pid) = setup();
    let cfg = Config::default();
    let path = export_path(&root, &cfg);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        "<!-- generated by opencode-todo; do not edit -->\n\n## todo\n\n- [ ] **#1** legacy task\n",
    )
    .unwrap();

    let outcome = export::export_markdown(&store, pid, &root, &cfg, false, false).unwrap();
    assert!(outcome.migrated, "should report migration");
    let content = std::fs::read_to_string(&path).unwrap();
    assert!(content.contains("<!-- format: 2 -->"));
    assert!(
        !content.contains("**#1**"),
        "format 1 body must be replaced"
    );
}

// 22: import refuses a non-empty project without replace.
#[test]
fn import_refuses_non_empty_without_replace() {
    let (store, _d, root, pid) = setup();
    add(&store, pid, "existing");
    let cfg = Config::default();
    let path = export_path(&root, &cfg);
    export::export_markdown(&store, pid, &root, &cfg, false, false).unwrap();

    let err = export::import_markdown(&store, pid, &path, true, false)
        .unwrap_err()
        .to_string();
    assert!(err.contains("not empty"), "{err}");
}

// Soak finding (0.2.10): --replace deletes every task row in the project,
// including subtasks; the preview count must match that, not just the roots.
#[test]
fn replace_preview_counts_subtasks() {
    let (store, _d, root, pid) = setup();
    add(&store, pid, "parent");
    store
        .add_task(
            pid,
            "child",
            None,
            None,
            None,
            None,
            None,
            &[],
            Some("1"),
            None,
            None,
        )
        .unwrap();
    let cfg = Config::default();
    export::export_markdown(&store, pid, &root, &cfg, false, false).unwrap();
    let path = export_path(&root, &cfg);
    let preview = export::preview_import(&store, pid, &path, true, true).unwrap();
    assert_eq!(
        preview.existing, 2,
        "replace must count subtasks that the DELETE removes"
    );
    let message = export::import_markdown(&store, pid, &path, true, true).unwrap();
    assert!(
        message.contains("replaced 2 task(s)"),
        "write message must report the same count: {message}"
    );
    let activity = store.activity(pid, None, None, 100).unwrap();
    let replace_row = activity
        .iter()
        .find(|r| r.action == "replace")
        .expect("replace marker expected");
    assert_eq!(
        replace_row.new_value.as_deref(),
        Some("deleted=2 imported=2"),
        "marker must carry the deleted/imported counts"
    );
}

// 30 (cond 27): export -> import round-trips title/status/source and numbers ids.
#[test]
fn roundtrip_preserves_title_status_and_source() {
    let (store, _d, root, pid) = setup();
    store
        .add_task(
            pid,
            "round trip",
            None,
            Some("in_progress"),
            None,
            None,
            None,
            &[],
            None,
            None,
            Some(("src/x.rs", 3, "TODO", "round trip")),
        )
        .unwrap();
    let cfg = Config::default();
    let path = export_path(&root, &cfg);
    export::export_markdown(&store, pid, &root, &cfg, false, false).unwrap();

    // Import into a fresh project.
    let dir2 = tempfile::tempdir().unwrap();
    let store2 = Store::new(db::connect(&dir2.path().join("t2.db")).unwrap());
    let pid2 = store2
        .ensure_project(dir2.path().to_str().unwrap(), None)
        .unwrap();
    export::import_markdown(&store2, pid2, &path, true, true).unwrap();

    let tasks = store2
        .list_tasks(pid2, None, None, true, None, false)
        .unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].title, "round trip");
    assert_eq!(tasks[0].status, "in_progress");
    assert_eq!(tasks[0].id, "1", "zero-padded id must become numeric");
    assert_eq!(
        store2.task_source_locations(pid2, &tasks[0].id).unwrap(),
        vec![("src/x.rs".to_string(), Some(3))]
    );
}

// 33: an opencode-todo-generated format-1 header is accepted by import.
#[test]
fn import_accepts_opencode_todo_header() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(db::connect(&dir.path().join("t.db")).unwrap());
    let pid = store.ensure_project("/p", None).unwrap();
    let file = dir.path().join("in.md");
    std::fs::write(
        &file,
        "<!-- generated by opencode-todo; do not edit -->\n\n## todo\n\n- [ ] **#1** imported\n",
    )
    .unwrap();
    export::import_markdown(&store, pid, &file, true, false).unwrap();
    let tasks = store
        .list_tasks(pid, None, None, true, None, false)
        .unwrap();
    assert_eq!(tasks[0].title, "imported");
}

// 39 (cond 20): two separate processes produce byte-identical output.
#[test]
fn export_is_deterministic_across_processes() {
    let (store, dir, root, pid) = setup();
    for title in ["alpha", "beta", "gamma", "delta"] {
        add(&store, pid, title);
    }
    store
        .add_task(
            pid,
            "child",
            None,
            None,
            None,
            None,
            None,
            &[],
            Some("1"),
            None,
            None,
        )
        .unwrap();
    let db_path = dir.path().join("t.db");
    let config_home = dir.path().join("cfg");

    let run = || -> Vec<u8> {
        let bin = env!("CARGO_BIN_EXE_tsumugi");
        let out = Command::new(bin)
            .arg("export")
            .env("TSUMUGI_DB", &db_path)
            .env("TSUMUGI_PROJECT", &root)
            .env("XDG_CONFIG_HOME", &config_home)
            .output()
            .unwrap();
        assert!(out.status.success(), "export must exit 0: {:?}", out.stderr);
        std::fs::read(root.join("docs/todo.md")).unwrap()
    };

    let first = run();
    let second = run();
    assert_eq!(
        first, second,
        "export must be byte-identical across processes"
    );
}

// 40: replace import keeps activity_log and records an import row.
#[test]
fn replace_import_keeps_activity_and_records_import() {
    let (store, _d, root, pid) = setup();
    add(&store, pid, "old task");
    assert!(store
        .activity(pid, None, None, 100)
        .unwrap()
        .iter()
        .any(|r| r.action == "add"));

    let file = root.join("in.md");
    std::fs::write(
        &file,
        "<!-- generated by tsumugi; do not edit -->\n<!-- format: 2 -->\n<!-- idw: 2 -->\n<!-- gid: 4 -->\n<!-- hash: x -->\n\n## todo\n\n- [ ] `#01` new task\n",
    )
    .unwrap();

    export::import_markdown(&store, pid, &file, true, true).unwrap();

    let tasks = store
        .list_tasks(pid, None, None, true, None, false)
        .unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].title, "new task");

    let activity = store.activity(pid, None, None, 100).unwrap();
    assert!(
        activity.iter().any(|r| r.action == "add"),
        "prior history must survive the replace"
    );
    assert!(
        activity.iter().any(|r| r.action == "import"),
        "the import must be recorded"
    );
    let replace_row = activity
        .iter()
        .find(|r| r.action == "replace")
        .unwrap_or_else(|| panic!("replace must leave an action=replace marker"));
    assert_eq!(
        replace_row.new_value.as_deref(),
        Some("deleted=1 imported=1")
    );
    assert!(replace_row.task_id.is_none(), "replace is project-level");

    // Per-task activity (and `show`) includes the replace marker ahead of the
    // old task-1 history, so readers can tell the old rows are another task.
    let per_task = store.activity(pid, Some("1"), None, 100).unwrap();
    let replace_pos = per_task
        .iter()
        .position(|r| r.action == "replace")
        .expect("task activity must include the project-level replace marker");
    let old_add_pos = per_task
        .iter()
        .position(|r| r.action == "add")
        .expect("old task-1 history must still be present");
    assert!(
        replace_pos < old_add_pos,
        "newest-first: replace marker must appear before old history: {per_task:?}"
    );
}

// Per-task activity exposes only the newest `replace` boundary marker, while
// the project-wide log keeps every marker.
#[test]
fn task_activity_shows_only_latest_replace_marker() {
    let (store, _d, root, pid) = setup();
    add(&store, pid, "old task");

    let first = root.join("first.md");
    std::fs::write(
        &first,
        "<!-- generated by tsumugi; do not edit -->\n<!-- format: 2 -->\n## todo\n- [ ] `#01` first replacement\n",
    )
    .unwrap();
    export::import_markdown(&store, pid, &first, true, true).unwrap();

    let second = root.join("second.md");
    std::fs::write(
        &second,
        "<!-- generated by tsumugi; do not edit -->\n<!-- format: 2 -->\n## todo\n- [ ] `#02` second a\n- [ ] `#03` second b\n",
    )
    .unwrap();
    export::import_markdown(&store, pid, &second, true, true).unwrap();

    let project_rows = store.activity(pid, None, None, 100).unwrap();
    let replace_values: Vec<&str> = project_rows
        .iter()
        .filter(|r| r.action == "replace")
        .map(|r| r.new_value.as_deref().unwrap_or(""))
        .collect();
    assert_eq!(
        replace_values,
        vec!["deleted=1 imported=2", "deleted=1 imported=1"],
        "project-wide activity keeps every replace marker, newest first"
    );

    // Task 1 was deleted and replaced twice; its history exposes only the
    // newest boundary marker.
    let task_rows = store.activity(pid, Some("1"), None, 100).unwrap();
    let task_markers: Vec<&str> = task_rows
        .iter()
        .filter(|r| r.action == "replace")
        .map(|r| r.new_value.as_deref().unwrap_or(""))
        .collect();
    assert_eq!(
        task_markers,
        vec!["deleted=1 imported=2"],
        "task activity must include only the latest replace marker"
    );
    assert!(
        task_rows.iter().any(|r| r.action == "add"),
        "old task-1 history is still present behind the marker"
    );
}

// 41: --check --reflow compares the shrunk content and never writes.
#[test]
fn check_reflow_compares_shrunk_and_does_not_write() {
    let (store, _d, root, pid) = setup();
    add(&store, pid, "one");
    let cfg = Config::default();
    let path = export_path(&root, &cfg);
    export::export_markdown(&store, pid, &root, &cfg, false, false).unwrap();

    // Inflate the recorded gid; a reflow would shrink it back.
    let inflated: String = std::fs::read_to_string(&path)
        .unwrap()
        .lines()
        .map(|line| {
            if line.starts_with("<!-- gid:") {
                "<!-- gid: 12 -->".to_string()
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    std::fs::write(&path, &inflated).unwrap();

    let outcome = export::export_markdown(&store, pid, &root, &cfg, true, true).unwrap();
    assert!(
        outcome.changed,
        "reflow would shrink gid, so it is out of date"
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        inflated,
        "check must not write"
    );
}

// 42: a gid-capped document is still stable across repeated exports.
#[test]
fn gid_capped_output_is_stable() {
    let (store, _d, root, pid) = setup();
    store
        .import_task(pid, "1000", "root", "todo", None, None, None, "medium")
        .unwrap();
    store
        .import_task(
            pid,
            "1000.2000",
            "mid",
            "todo",
            Some("1000"),
            None,
            None,
            "medium",
        )
        .unwrap();
    store
        .import_task(
            pid,
            "1000.2000.3000",
            "leaf",
            "todo",
            Some("1000.2000"),
            None,
            None,
            "medium",
        )
        .unwrap();
    let cfg = Config::default();
    let first = export::export_markdown(&store, pid, &root, &cfg, false, false).unwrap();
    assert!(first.changed);
    let second = export::export_markdown(&store, pid, &root, &cfg, false, false).unwrap();
    assert!(!second.changed, "capped output must be stable");
}

// `--notes` trims the note lines; `first` keeps the head note and the marker.
#[test]
fn notes_mode_controls_the_note_section() {
    let (store, _d, root, pid) = setup();
    let cfg = Config::default();
    // A task whose marker lives in a later note, to prove `first` keeps it.
    let id = add(&store, pid, "with notes");
    store
        .add_note(pid, &id, "ai-todo:#777 marker note")
        .unwrap();
    for i in 0..6 {
        store
            .add_note(pid, &id, &format!("filler note {i} {}", "x".repeat(400)))
            .unwrap();
    }

    let path = export_path(&root, &cfg);
    let render = |mode| {
        export::export_markdown_with(&store, pid, &root, &cfg, false, false, mode).unwrap();
        std::fs::read_to_string(&path).unwrap()
    };

    let full = render(export::NotesMode::Full);
    let first = render(export::NotesMode::First);
    let none = render(export::NotesMode::None);

    assert!(full.contains("filler note 5"), "full keeps every note");
    assert!(
        first.contains("ai-todo:#777"),
        "first must keep the marker:\n{first}"
    );
    assert!(
        !first.contains("filler note 5"),
        "first drops the tail notes:\n{first}"
    );
    assert!(
        !none.contains("ai-todo:#777"),
        "none drops the note section"
    );
    assert!(
        none.contains("with notes"),
        "none still writes the task line"
    );
    assert!(
        first.len() < full.len(),
        "first must be smaller than full: {} vs {}",
        first.len(),
        full.len()
    );
    assert!(none.len() < first.len(), "none must be smaller than first");
}

#[test]
fn notes_mode_parse_rejects_unknown() {
    assert_eq!(
        export::NotesMode::parse(None).unwrap(),
        export::NotesMode::Full
    );
    assert_eq!(
        export::NotesMode::parse(Some("FULL")).unwrap(),
        export::NotesMode::Full
    );
    assert_eq!(
        export::NotesMode::parse(Some(" first ")).unwrap(),
        export::NotesMode::First
    );
    assert_eq!(
        export::NotesMode::parse(Some("none")).unwrap(),
        export::NotesMode::None
    );
    assert!(export::NotesMode::parse(Some("some")).is_err());
}

// The gid/idw header values are monotonic non-decreasing across re-exports
// (they only shrink under `--reflow`). This keeps the "ids never get narrower"
// property that used to be implied by the schema-level id invariants.
#[test]
fn gid_and_idw_never_shrink_without_reflow() {
    fn header_value(content: &str, key: &str) -> usize {
        content
            .lines()
            .find_map(|l| l.trim().strip_prefix(&format!("<!-- {key}: ")))
            .and_then(|rest| rest.trim_end_matches("-->").trim().parse().ok())
            .unwrap_or(0)
    }

    let (store, _d, root, pid) = setup();
    let cfg = Config::default();
    for i in 0..9 {
        add(&store, pid, &format!("task {i}"));
    }
    export::export_markdown(&store, pid, &root, &cfg, false, false).unwrap();
    let first = std::fs::read_to_string(export_path(&root, &cfg)).unwrap();
    let (mut gid, mut idw) = (header_value(&first, "gid"), header_value(&first, "idw"));

    for batch in 0..3 {
        for i in 0..40 {
            add(&store, pid, &format!("batch {batch} task {i}"));
        }
        export::export_markdown(&store, pid, &root, &cfg, false, false).unwrap();
        let content = std::fs::read_to_string(export_path(&root, &cfg)).unwrap();
        let next_gid = header_value(&content, "gid");
        let next_idw = header_value(&content, "idw");
        assert!(next_gid >= gid, "gid shrank: {gid} -> {next_gid}");
        assert!(next_idw >= idw, "idw shrank: {idw} -> {next_idw}");
        gid = next_gid;
        idw = next_idw;
    }
}

// Review follow-up: `export --check` returns nonzero (exit 1) when the file is
// out of date and 0 once it is current, without writing.
#[test]
fn export_check_cli_exit_code_reflects_out_of_date() {
    let (store, _d, root, pid) = setup();
    add(&store, pid, "one");
    drop(store);
    let db_path = _d.path().join("t.db");
    let config_home = _d.path().join("cfg");
    let run = |args: &[&str]| -> std::process::Output {
        let mut full = vec!["--root", root.to_str().unwrap()];
        full.extend_from_slice(args);
        Command::new(env!("CARGO_BIN_EXE_tsumugi"))
            .args(&full)
            .env("TSUMUGI_DB", &db_path)
            .env("XDG_CONFIG_HOME", &config_home)
            .output()
            .unwrap()
    };

    let out = run(&["export", "--check"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("out of date"),
        "{out:?}"
    );
    assert!(!root.join("docs/todo.md").exists(), "check must not write");

    let exported = run(&["export"]);
    assert!(exported.status.success(), "{exported:?}");
    let current = run(&["export", "--check"]);
    assert!(current.status.success(), "{current:?}");

    let added = run(&["add_task", "later"]);
    assert!(added.status.success(), "{added:?}");
    let stale = run(&["export", "--check"]);
    assert_eq!(stale.status.code(), Some(1), "{stale:?}");
    assert!(
        String::from_utf8_lossy(&stale.stderr).contains("out of date"),
        "{stale:?}"
    );
}
