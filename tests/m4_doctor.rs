// SPDX-License-Identifier: MIT OR Apache-2.0
//! M4: `doctor` diagnostics, `--fix`, and the M11 doctor integration.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use rusqlite::Connection;
use tsumugi::config::Config;
use tsumugi::db;
use tsumugi::doctor::{self, Diagnostic};
use tsumugi::errors::{self, ErrorCode, Logger, RecordInput, TriageOptions};
use tsumugi::hash::sha1_hex;
use tsumugi::store::Store;

struct Fixture {
    dir: tempfile::TempDir,
    db: PathBuf,
    root: PathBuf,
    pid: i64,
}

fn healthy() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    // Pre-create the default export directory (doctor also creates it when
    // missing, but the fixture keeps the tree explicit).
    std::fs::create_dir_all(root.join("docs")).unwrap();
    let db = dir.path().join("t.db");
    let store = Store::new(db::connect(&db).unwrap());
    let pid = store.ensure_project(root.to_str().unwrap(), None).unwrap();
    store
        .add_task(
            pid,
            "a",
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
        .unwrap();
    Fixture { dir, db, root, pid }
}

/// Set `id_sort` to `''` (the CHECK forbids it, so bypass it for the test).
fn set_id_sort_empty(db: &Path) {
    let conn = Connection::open(db).unwrap();
    conn.pragma_update(None, "ignore_check_constraints", true)
        .unwrap();
    conn.execute("UPDATE tasks SET id_sort = '' WHERE id = '1'", [])
        .unwrap();
}

fn logger(f: &Fixture) -> Logger {
    Logger::with_path(f.dir.path().join("errors.log"))
}

fn diagnose(f: &Fixture, fix: bool) -> Vec<Diagnostic> {
    let ledger = f.dir.path().join("errors.signatures.json");
    doctor::run(&f.db, &f.root, &Config::default(), &logger(f), &ledger, fix).unwrap()
}

fn codes(diagnostics: &[Diagnostic]) -> Vec<&'static str> {
    diagnostics.iter().map(|d| d.code).collect()
}

// M4-5: a healthy project reports OK and no errors.
#[test]
fn healthy_is_ok() {
    let f = healthy();
    let diagnostics = diagnose(&f, false);
    assert!(diagnostics.is_empty(), "{:?}", codes(&diagnostics));
    let text = doctor::render(&diagnostics);
    assert!(text.contains("ok OK"), "{text}");
    assert!(text.contains("0 error, 0 warn"), "{text}");
    assert!(!doctor::has_error(&diagnostics));
}

// doctor creates the export parent when missing instead of warning forever.
#[test]
fn export_parent_is_created() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    // Deliberately no `docs/` here.
    let db = dir.path().join("t.db");
    let store = Store::new(db::connect(&db).unwrap());
    store.ensure_project(root.to_str().unwrap(), None).unwrap();
    let ledger = dir.path().join("errors.signatures.json");
    let logger = Logger::with_path(dir.path().join("errors.log"));
    let diagnostics = doctor::run(&db, &root, &Config::default(), &logger, &ledger, false).unwrap();
    assert!(
        !codes(&diagnostics).contains(&"EXPORT_PARENT_MISSING"),
        "{:?}",
        codes(&diagnostics)
    );
    assert!(
        root.join("docs").is_dir(),
        "doctor should create the export parent"
    );
}

// M4-1: each error code is detected (one broken database per code).
#[test]
fn every_error_code_is_detected() {
    // INTEGRITY: truncate the database (drop the WAL first).
    {
        let f = healthy();
        let _ = std::fs::remove_file(f.db.with_extension("db-wal"));
        let _ = std::fs::remove_file(f.db.with_extension("db-shm"));
        let bytes = std::fs::read(&f.db).unwrap();
        std::fs::write(&f.db, &bytes[..bytes.len() / 2]).unwrap();
        let diagnostics = diagnose(&f, false);
        assert!(
            codes(&diagnostics).contains(&"INTEGRITY"),
            "{:?}",
            codes(&diagnostics)
        );
        assert!(doctor::has_error(&diagnostics));
    }
    // DB_NEWER.
    {
        let f = healthy();
        Connection::open(&f.db)
            .unwrap()
            .pragma_update(None, "user_version", 99)
            .unwrap();
        assert!(codes(&diagnose(&f, false)).contains(&"DB_NEWER"));
    }
    // MERGED_INTO_SELF.
    {
        let f = healthy();
        Connection::open(&f.db)
            .unwrap()
            .execute(
                "UPDATE tasks SET merged_into = id, status = 'merged' WHERE id = '1'",
                [],
            )
            .unwrap();
        assert!(codes(&diagnose(&f, false)).contains(&"MERGED_INTO_SELF"));
    }
    // MERGED_INTO_INVALID.
    {
        let f = healthy();
        Connection::open(&f.db)
            .unwrap()
            .execute(
                "UPDATE tasks SET merged_into = 'ghost', status = 'merged' WHERE id = '1'",
                [],
            )
            .unwrap();
        assert!(codes(&diagnose(&f, false)).contains(&"MERGED_INTO_INVALID"));
    }
    // FK_BROKEN.
    {
        let f = healthy();
        let conn = Connection::open(&f.db).unwrap();
        conn.pragma_update(None, "foreign_keys", "OFF").unwrap();
        conn.execute(
            "INSERT INTO task_blockers(project_id, task_id, blocker_id) VALUES(?1, '1', 'ghost')",
            [f.pid],
        )
        .unwrap();
        assert!(codes(&diagnose(&f, false)).contains(&"FK_BROKEN"));
    }
    // BLOCKER_CYCLE (self loop).
    {
        let f = healthy();
        Connection::open(&f.db)
            .unwrap()
            .execute(
                "INSERT INTO task_blockers(project_id, task_id, blocker_id) VALUES(?1, '1', '1')",
                [f.pid],
            )
            .unwrap();
        assert!(codes(&diagnose(&f, false)).contains(&"BLOCKER_CYCLE"));
    }
    // ID_SORT_EMPTY.
    {
        let f = healthy();
        set_id_sort_empty(&f.db);
        assert!(codes(&diagnose(&f, false)).contains(&"ID_SORT_EMPTY"));
    }
    // ARCHIVED_REASON_WITHOUT_ARCHIVE.
    {
        let f = healthy();
        Connection::open(&f.db)
            .unwrap()
            .execute(
                "UPDATE tasks SET archived_reason = 'manual' WHERE id = '1'",
                [],
            )
            .unwrap();
        assert!(codes(&diagnose(&f, false)).contains(&"ARCHIVED_REASON_WITHOUT_ARCHIVE"));
    }
    // PANIC_SEEN.
    {
        let f = healthy();
        logger(&f).record(RecordInput {
            tool: "x",
            code: ErrorCode::Panic,
            message: "boom",
            task_id: None,
            args: None,
            args_truncated: false,
            project_root: None,
            backtrace: Some("   0: a::b\n"),
            schema_version: 7,
        });
        assert!(codes(&diagnose(&f, false)).contains(&"PANIC_SEEN"));
    }
}

// M4-2: warnings alone exit zero.
#[test]
fn warnings_only_are_not_errors() {
    let f = healthy();
    // A source pointing at a file that does not exist.
    Connection::open(&f.db)
        .unwrap()
        .execute(
            "INSERT INTO task_sources(project_id, task_id, file, line, kind, hash, last_seen)
             VALUES(?1, '1', 'gone.rs', 1, 'TODO', 'h', '2026-01-01T00:00:00Z')",
            [f.pid],
        )
        .unwrap();
    let diagnostics = diagnose(&f, false);
    assert!(codes(&diagnostics).contains(&"SOURCE_MISSING"));
    assert!(!doctor::has_error(&diagnostics), "warnings only");
}

// M4-3: a plain doctor run writes neither the DB nor the log.
#[test]
fn doctor_without_fix_writes_nothing() {
    let f = healthy();
    let logger = logger(&f);
    logger.record(RecordInput {
        tool: "x",
        code: ErrorCode::Internal,
        message: "boom",
        task_id: None,
        args: None,
        args_truncated: false,
        project_root: None,
        backtrace: None,
        schema_version: 7,
    });
    let db_before = sha1_hex(&std::fs::read(&f.db).unwrap());
    let log_before = sha1_hex(&std::fs::read(logger.path()).unwrap());
    let _ = diagnose(&f, false);
    assert_eq!(
        sha1_hex(&std::fs::read(&f.db).unwrap()),
        db_before,
        "db must not change"
    );
    assert_eq!(
        sha1_hex(&std::fs::read(logger.path()).unwrap()),
        log_before,
        "log must not change"
    );
}

// M4-4 + M4-7: --fix repairs the four safe items only, and logs one row.
#[test]
fn fix_repairs_safely_and_logs() {
    let f = healthy();
    let conn = Connection::open(&f.db).unwrap();
    // id_sort empty.
    drop(conn);
    set_id_sort_empty(&f.db);
    let conn = Connection::open(&f.db).unwrap();
    // self-referencing merge.
    conn.execute("UPDATE tasks SET merged_into = '1' WHERE id = '1'", [])
        .unwrap();
    // a stale archived_reason on a non-terminal (todo) task.
    conn.execute(
        "UPDATE tasks SET archived_reason = 'manual' WHERE id = '1'",
        [],
    )
    .unwrap();
    // an orphan source that must NOT be deleted.
    conn.execute(
        "INSERT INTO task_sources(project_id, task_id, file, line, kind, hash, last_seen)
         VALUES(?1, '1', 'orphan.rs', 1, 'TODO', 'h', '2026-01-01T00:00:00Z')",
        [f.pid],
    )
    .unwrap();
    drop(conn);

    let _ = diagnose(&f, true);

    let conn = Connection::open(&f.db).unwrap();
    let id_sort: String = conn
        .query_row("SELECT id_sort FROM tasks WHERE id = '1'", [], |r| r.get(0))
        .unwrap();
    assert!(!id_sort.is_empty(), "id_sort filled");
    let merged: Option<String> = conn
        .query_row("SELECT merged_into FROM tasks WHERE id = '1'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(merged.is_none(), "self-merge cleared");
    let orphan: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM task_sources WHERE file = 'orphan.rs'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(orphan, 1, "orphan source must not be deleted");
    let reason: Option<String> = conn
        .query_row(
            "SELECT archived_reason FROM tasks WHERE id = '1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(reason.is_none(), "stale archived_reason cleared");
    let fixes: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM activity_log WHERE action = 'doctor_fix'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(fixes, 1, "one doctor_fix row");
}

// M4-6: every check runs; several errors are all reported at once.
#[test]
fn all_checks_run_and_report_together() {
    let f = healthy();
    let conn = Connection::open(&f.db).unwrap();
    conn.pragma_update(None, "user_version", 99).unwrap();
    drop(conn);
    set_id_sort_empty(&f.db);
    Connection::open(&f.db)
        .unwrap()
        .execute("UPDATE tasks SET merged_into = '1' WHERE id = '1'", [])
        .unwrap();
    let found = codes(&diagnose(&f, false));
    assert!(found.contains(&"DB_NEWER"), "{found:?}");
    assert!(found.contains(&"ID_SORT_EMPTY"), "{found:?}");
    assert!(found.contains(&"MERGED_INTO_SELF"), "{found:?}");
}

// M4-9 / M5-12: --jsonl emits one object per line, then a summary.
#[test]
fn jsonl_is_line_delimited_with_summary() {
    let f = healthy();
    set_id_sort_empty(&f.db);
    let diagnostics = diagnose(&f, false);
    let records = doctor::records(&diagnostics);
    let total = records.len();
    let text = tsumugi::output::render(tsumugi::output::Mode::Jsonl, &records, total, false, &[]);
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines.len() >= 2, "at least one record + summary");
    for line in &lines[..lines.len() - 1] {
        let value: serde_json::Value = serde_json::from_str(line).unwrap();
        assert!(value.get("level").is_some(), "{line}");
        assert!(value.get("code").is_some(), "{line}");
    }
    let summary: serde_json::Value = serde_json::from_str(lines[lines.len() - 1]).unwrap();
    assert_eq!(summary["summary"], true);
    assert_eq!(summary["total"], total);
}

// M4-8: doctor runs while the server holds the database.
#[test]
fn doctor_runs_with_server_up() {
    let f = healthy();
    let bin = env!("CARGO_BIN_EXE_tsumugi");
    let mut server = Command::new(bin)
        .env("TSUMUGI_DB", &f.db)
        .current_dir(&f.root)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // Give the server a moment to open the DB.
    std::thread::sleep(std::time::Duration::from_millis(400));
    let out = Command::new(bin)
        .arg("doctor")
        .env("TSUMUGI_DB", &f.db)
        .current_dir(&f.root)
        .output()
        .unwrap();
    let _ = server.kill();
    let _ = server.wait();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() || out.status.code() == Some(1),
        "doctor must run: {stdout} / {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout.contains("error,"), "{stdout}");
}

// M11-13: a fixed signature that reappears is a REGRESSION.
#[test]
fn regression_is_detected() {
    let f = healthy();
    let logger = logger(&f);
    let ledger = f.dir.path().join("errors.signatures.json");
    logger.record(RecordInput {
        tool: "merge_tasks",
        code: ErrorCode::VersionConflict,
        message: "conflict on #12",
        task_id: Some("12"),
        args: None,
        args_truncated: false,
        project_root: None,
        backtrace: None,
        schema_version: 7,
    });
    let (list, _) = errors::triage(&logger, &ledger, &TriageOptions::default()).unwrap();
    errors::set_status(&ledger, &list[0].sig, "fixed", "done", None).unwrap();
    // The same failure happens again.
    logger.record(RecordInput {
        tool: "merge_tasks",
        code: ErrorCode::VersionConflict,
        message: "conflict on #12",
        task_id: Some("12"),
        args: None,
        args_truncated: false,
        project_root: None,
        backtrace: None,
        schema_version: 7,
    });
    let diagnostics = diagnose(&f, false);
    assert!(
        codes(&diagnostics).contains(&"REGRESSION"),
        "{:?}",
        codes(&diagnostics)
    );
}

// M11-10: `triage export` includes the doctor output.
#[test]
fn export_includes_doctor() {
    let f = healthy();
    let logger = logger(&f);
    let ledger = f.dir.path().join("errors.signatures.json");
    logger.record(RecordInput {
        tool: "x",
        code: ErrorCode::Internal,
        message: "boom",
        task_id: None,
        args: None,
        args_truncated: false,
        project_root: Some(f.root.to_str().unwrap()),
        backtrace: None,
        schema_version: 7,
    });
    let (list, _) = errors::triage(&logger, &ledger, &TriageOptions::default()).unwrap();
    let records = errors::occurrences(&logger, &list[0].sig, 10).unwrap();
    let diagnostics = diagnose(&f, false);
    let doctor_text = doctor::render(&diagnostics);
    let export = errors::render_export(&list[0], &records, &doctor_text);
    assert!(export.contains("## doctor"), "{export}");
    assert!(export.contains("error,"), "{export}");
    assert!(export.contains("## Reproduce"), "{export}");
}

// M4-10 / M4-11: a broken parent/child id_sort prefix is reported; a healthy
// hierarchy is not.
#[test]
fn id_sort_mismatch_is_reported() {
    let f = healthy();
    let store = Store::new(db::connect(&f.db).unwrap());
    let pid = store
        .ensure_project(f.root.to_str().unwrap(), None)
        .unwrap();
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
    assert!(
        !codes(&diagnose(&f, false)).contains(&"ID_SORT_MISMATCH"),
        "healthy hierarchy"
    );
    Connection::open(&f.db)
        .unwrap()
        .execute(
            "UPDATE tasks SET id_sort = '999999.000001' WHERE id = '1.1'",
            [],
        )
        .unwrap();
    assert!(codes(&diagnose(&f, false)).contains(&"ID_SORT_MISMATCH"));
}

/// Unused import guard: `Path` is used by helpers above.
#[allow(dead_code)]
fn _uses(_: &Path) {}

// 0.3.0 review follow-up: expected stale-token retries do not count as ERROR_BURST.
#[test]
fn plan_token_mismatch_does_not_trigger_error_burst() {
    let f = healthy();
    let logger = logger(&f);
    for _ in 0..4 {
        logger.record(RecordInput {
            tool: "complete_task",
            code: ErrorCode::PlanTokenMismatch,
            message: "state or arguments changed",
            task_id: Some("1"),
            args: None,
            args_truncated: false,
            project_root: None,
            backtrace: None,
            schema_version: 7,
        });
    }
    let diagnostics = diagnose(&f, false);
    assert!(
        !codes(&diagnostics).contains(&"ERROR_BURST"),
        "stale plan-token retries must not warn: {diagnostics:?}"
    );

    for _ in 0..3 {
        logger.record(RecordInput {
            tool: "list_tasks",
            code: ErrorCode::Validation,
            message: "bad args",
            task_id: None,
            args: None,
            args_truncated: false,
            project_root: None,
            backtrace: None,
            schema_version: 7,
        });
    }
    let diagnostics = diagnose(&f, false);
    assert!(
        codes(&diagnostics).contains(&"ERROR_BURST"),
        "real bursts must still warn: {diagnostics:?}"
    );
}
