// SPDX-License-Identifier: MIT OR Apache-2.0
//! M11: signature aggregation, the ledger, triage, and replay.

use std::path::Path;
use std::process::Command;

use tsumugi::errors::{self, ErrorCode, ErrorRecord, Logger, RecordInput, TriageOptions};
use tsumugi::hash::sha1_hex;

fn logger(dir: &Path) -> Logger {
    Logger::with_path(dir.join("errors.log"))
}

fn ledger_path(dir: &Path) -> std::path::PathBuf {
    dir.join("errors.signatures.json")
}

fn record(logger: &Logger, tool: &str, code: ErrorCode, message: &str) {
    logger.record(RecordInput {
        tool,
        code,
        message,
        task_id: None,
        args: None,
        args_truncated: false,
        project_root: None,
        backtrace: None,
        schema_version: 7,
    });
}

fn sig_of(message: &str) -> String {
    let rec = ErrorRecord {
        at: tsumugi::models::now_iso(),
        actor: "t".into(),
        tool: "t".into(),
        code: "INTERNAL".into(),
        message: message.into(),
        task_id: None,
        backtrace: None,
        args: None,
        args_truncated: false,
        project_root: None,
        sigv: 1,
        schema_version: 7,
    };
    errors::signature(&rec)
}

// M11-1: seven identical failures collapse to one signature, count = 7.
#[test]
fn identical_failures_collapse() {
    let dir = tempfile::tempdir().unwrap();
    let logger = logger(dir.path());
    for _ in 0..7 {
        record(
            &logger,
            "merge_tasks",
            ErrorCode::VersionConflict,
            "conflict on #12",
        );
    }
    let (list, _) =
        errors::triage(&logger, &ledger_path(dir.path()), &TriageOptions::default()).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].count, 7);
}

// M11-2: differences only in numbers / ids / paths / time share a signature.
#[test]
fn volatile_parts_are_normalised() {
    assert_eq!(sig_of("task #12 not found"), sig_of("task #99 not found"));
    assert_eq!(
        sig_of("read /a/b.rs failed"),
        sig_of("read /x/y/z.rs failed")
    );
    assert_eq!(
        sig_of("at 2026-12-05T03:11:20Z boom"),
        sig_of("at 2026-01-01T00:00:00Z boom")
    );
    assert_eq!(sig_of("version 7 != 6"), sig_of("version 99 != 3"));
    assert_eq!(sig_of("hash deadbeefcafe0"), sig_of("hash 00112233445566"));
}

// M11-3: different messages or frames are different signatures.
#[test]
fn distinct_failures_are_distinct() {
    assert_ne!(sig_of("alpha failed"), sig_of("beta failed"));
    let mut a = ErrorRecord {
        at: "t".into(),
        actor: "a".into(),
        tool: "x".into(),
        code: "INTERNAL".into(),
        message: "boom".into(),
        task_id: None,
        backtrace: Some("   0: crate::a::b\n      at ./src/a.rs:1:2".into()),
        args: None,
        args_truncated: false,
        project_root: None,
        sigv: 1,
        schema_version: 7,
    };
    let sig_a = errors::signature(&a);
    a.backtrace = Some("   0: crate::c::d\n      at ./src/c.rs:9:9".into());
    assert_ne!(
        sig_a,
        errors::signature(&a),
        "different frame, different sig"
    );
}

// M11-4: triage hides fixed / wontfix signatures.
#[test]
fn triage_excludes_resolved() {
    let dir = tempfile::tempdir().unwrap();
    let logger = logger(dir.path());
    let ledger = ledger_path(dir.path());
    record(&logger, "a", ErrorCode::Internal, "one");
    record(&logger, "b", ErrorCode::Internal, "two");
    let (list, _) = errors::triage(&logger, &ledger, &TriageOptions::default()).unwrap();
    assert_eq!(list.len(), 2);
    errors::set_status(&ledger, &list[0].sig, "fixed", "done", None).unwrap();
    errors::set_status(&ledger, &list[1].sig, "wontfix", "by design", None).unwrap();
    let (after, _) = errors::triage(&logger, &ledger, &TriageOptions::default()).unwrap();
    assert!(after.is_empty(), "resolved signatures are hidden");
}

// M11-8: rotating the log does not lose the ledger count.
#[test]
fn rotation_keeps_count() {
    let dir = tempfile::tempdir().unwrap();
    let logger = logger(dir.path());
    let ledger = ledger_path(dir.path());
    for _ in 0..7 {
        record(&logger, "a", ErrorCode::Internal, "boom");
    }
    let (list, _) = errors::triage(&logger, &ledger, &TriageOptions::default()).unwrap();
    assert_eq!(list[0].count, 7);
    // Simulate rotation: only one line survives.
    let one = std::fs::read_to_string(logger.path()).unwrap();
    let keep: String = one.lines().take(1).map(|l| format!("{l}\n")).collect();
    std::fs::write(logger.path(), keep).unwrap();
    let (again, _) = errors::triage(&logger, &ledger, &TriageOptions::default()).unwrap();
    assert_eq!(again[0].count, 7, "count survives rotation");
}

// M11-9: a corrupt ledger is treated as empty and regenerated.
#[test]
fn corrupt_ledger_is_recovered() {
    let dir = tempfile::tempdir().unwrap();
    let logger = logger(dir.path());
    let ledger = ledger_path(dir.path());
    record(&logger, "a", ErrorCode::Internal, "boom");
    std::fs::write(&ledger, b"{not json").unwrap();
    let (list, recovered) = errors::triage(&logger, &ledger, &TriageOptions::default()).unwrap();
    assert!(recovered, "corruption must be reported");
    assert_eq!(list.len(), 1);
    // The ledger is now valid again.
    let (_, recovered2) = errors::triage(&logger, &ledger, &TriageOptions::default()).unwrap();
    assert!(!recovered2);
}

// Review follow-up: the error-log args truncation limit is configurable.
#[test]
fn args_truncation_limit_is_configurable() {
    let args = serde_json::json!({"reason": "0123456789abcdef"});
    let cfg: tsumugi::config::Config =
        serde_json::from_str(r#"{"error_args_max_chars": 5}"#).unwrap();
    assert_eq!(cfg.error_args_max_chars, 5);
    let short = errors::normalize_args_with_limit(&args, cfg.error_args_max_chars).unwrap();
    assert!(short.truncated);
    assert!(short.json.contains("01234…"), "{}", short.json);
    assert!(!short.json.contains("abcdef"), "{}", short.json);

    let full = errors::normalize_args_with_limit(&args, 0).unwrap();
    assert!(!full.truncated, "0 means unlimited");
    assert!(full.json.contains("0123456789abcdef"), "{}", full.json);
}

// M11-12: secret-looking keys are redacted in stored args.
#[test]
fn args_secrets_are_redacted() {
    let args = serde_json::json!({"token": "abc", "api_key": "xyz", "secret": "s", "title": "ok"});
    let normalized = errors::normalize_args(&args).unwrap();
    let normalized = normalized.json;
    assert!(normalized.contains("\"***\""), "{normalized}");
    assert!(!normalized.contains("abc"));
    assert!(!normalized.contains("xyz"));
    assert!(normalized.contains("\"ok\""));
}

// M11-7: resolve requires a note and an existing test path.
#[test]
fn resolve_validates_inputs() {
    let dir = tempfile::tempdir().unwrap();
    let logger = logger(dir.path());
    let ledger = ledger_path(dir.path());
    record(&logger, "a", ErrorCode::Internal, "boom");
    let (list, _) = errors::triage(&logger, &ledger, &TriageOptions::default()).unwrap();
    let sig = &list[0].sig;
    assert!(
        errors::set_status(&ledger, sig, "fixed", "  ", None).is_err(),
        "note required"
    );
    assert!(
        errors::set_status(
            &ledger,
            sig,
            "fixed",
            "ok",
            Some(Path::new("/no/such/test.rs"))
        )
        .is_err(),
        "missing test rejected"
    );
    let real = dir.path().join("t.rs");
    std::fs::write(&real, b"// test").unwrap();
    assert!(errors::set_status(&ledger, sig, "fixed", "ok", Some(&real)).is_ok());
}

// M11-11: triage / show / export leave the DB and the log unchanged.
#[test]
fn triage_does_not_write_log_or_db() {
    let dir = tempfile::tempdir().unwrap();
    let logger = logger(dir.path());
    let ledger = ledger_path(dir.path());
    record(&logger, "a", ErrorCode::Internal, "boom");
    let db = dir.path().join("t.db");
    std::fs::write(&db, b"db-bytes").unwrap();

    let log_before = sha1_hex(&std::fs::read(logger.path()).unwrap());
    let db_before = sha1_hex(&std::fs::read(&db).unwrap());

    let (list, _) = errors::triage(&logger, &ledger, &TriageOptions::default()).unwrap();
    let records = errors::occurrences(&logger, &list[0].sig, 10).unwrap();
    let _ = errors::render_show(&list[0].sig, &records);
    let _ = errors::render_export(&list[0], &records, "doctor ok");
    let _ = errors::render_triage(&list);

    assert_eq!(sha1_hex(&std::fs::read(logger.path()).unwrap()), log_before);
    assert_eq!(sha1_hex(&std::fs::read(&db).unwrap()), db_before);
}

// ---------------------------------------------------------------------- //
// replay (spawns the CLI)
// ---------------------------------------------------------------------- //

fn run_cli(cwd: &Path, envs: &[(&str, &str)], args: &[&str]) -> (bool, String, String) {
    let bin = env!("CARGO_BIN_EXE_tsumugi");
    let mut cmd = Command::new(bin);
    cmd.current_dir(cwd).args(args);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

/// Build a project with a DB containing task #1, plus a matching error record.
fn replay_fixture(dir: &Path, root: &Path) -> (String, std::path::PathBuf, std::path::PathBuf) {
    let db = dir.join("t.db");
    let store = tsumugi::store::Store::new(tsumugi::db::connect(&db).unwrap());
    let pid = store.ensure_project(root.to_str().unwrap(), None).unwrap();
    store
        .add_task(
            pid,
            "doomed",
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
    let log = dir.join("errors.log");
    let logger = Logger::with_path(&log);
    logger.record(RecordInput {
        tool: "delete_task",
        code: ErrorCode::Internal,
        message: "boom",
        task_id: Some("1"),
        args: Some(r#"{"task_ids":["1"]}"#),
        args_truncated: false,
        project_root: Some(root.to_str().unwrap()),
        backtrace: None,
        schema_version: 7,
    });
    // Populate the ledger so `replay` can find the signature.
    let ledger = dir.join("errors.signatures.json");
    let (list, _) = errors::triage(&logger, &ledger, &TriageOptions::default()).unwrap();
    (list[0].sig.clone(), db, log)
}

// M11-5: replay is a dry run by default and writes only with --apply.
#[test]
fn replay_defaults_to_dry_run() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    let (sig, db, log) = replay_fixture(dir.path(), &root);
    let envs = [
        ("TSUMUGI_DB", db.to_str().unwrap()),
        ("TSUMUGI_ERROR_LOG", log.to_str().unwrap()),
    ];

    let (ok, out, err) = run_cli(dir.path(), &envs, &["replay", &sig]);
    assert!(ok, "replay failed: {err}");
    assert!(out.contains("dry-run"), "{out}");

    let store = tsumugi::store::Store::new(tsumugi::db::connect(&db).unwrap());
    let pid = store.ensure_project(root.to_str().unwrap(), None).unwrap();
    assert!(
        store
            .get_task(pid, "1")
            .unwrap()
            .unwrap()
            .deleted_at
            .is_none(),
        "dry-run must not delete"
    );

    let (ok, _out, err) = run_cli(dir.path(), &envs, &["replay", &sig, "--apply"]);
    assert!(ok, "replay --apply failed: {err}");
    let store = tsumugi::store::Store::new(tsumugi::db::connect(&db).unwrap());
    let pid = store.ensure_project(root.to_str().unwrap(), None).unwrap();
    assert!(
        store
            .get_task(pid, "1")
            .unwrap()
            .unwrap()
            .deleted_at
            .is_some(),
        "--apply must delete"
    );
}

// M11-6: replay fails when the recorded project is gone.
#[test]
fn replay_fails_when_project_gone() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("errors.log");
    let logger = Logger::with_path(&log);
    logger.record(RecordInput {
        tool: "delete_task",
        code: ErrorCode::Internal,
        message: "boom",
        task_id: None,
        args: Some(r#"{"task_ids":["1"]}"#),
        args_truncated: false,
        project_root: Some("/definitely/gone/project"),
        backtrace: None,
        schema_version: 7,
    });
    let ledger = dir.path().join("errors.signatures.json");
    let (list, _) = errors::triage(&logger, &ledger, &TriageOptions::default()).unwrap();
    let db = dir.path().join("t.db");
    let envs = [
        ("TSUMUGI_DB", db.to_str().unwrap()),
        ("TSUMUGI_ERROR_LOG", log.to_str().unwrap()),
    ];
    let (ok, _out, err) = run_cli(dir.path(), &envs, &["replay", &list[0].sig]);
    assert!(!ok, "replay must fail");
    assert!(err.contains("project gone"), "{err}");
}
