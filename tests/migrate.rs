// SPDX-License-Identifier: MIT OR Apache-2.0
//! M1 acceptance tests: pre-migration snapshot, failure recovery, backup/restore.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use rusqlite::Connection;
use tsumugi::migrations;

const BIN: &str = env!("CARGO_BIN_EXE_tsumugi");

fn build_versioned(path: &Path, version: u32, with_row: bool) {
    let conn = Connection::open(path).unwrap();
    migrations::apply_upto(&conn, version).unwrap();
    if with_row && version >= 5 {
        conn.execute(
            "INSERT INTO projects(root, name, created_at, updated_at) VALUES('/p', 'p', 't', 't')",
            [],
        )
        .unwrap();
        let pid = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO tasks(project_id, id, id_sort, title, created_at, updated_at)
             VALUES(?1, '1', '000001', 'keep me', 't', 't')",
            rusqlite::params![pid],
        )
        .unwrap();
    }
}

fn run(args: &[&str], db: &Path, env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).env("TSUMUGI_DB", db);
    for (key, value) in env {
        cmd.env(key, value);
    }
    cmd.output().unwrap()
}

fn uv(path: &Path) -> u32 {
    migrations::user_version(&Connection::open(path).unwrap()).unwrap()
}

fn integrity(path: &Path) -> String {
    Connection::open(path)
        .unwrap()
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap()
}

fn task_count(path: &Path) -> i64 {
    Connection::open(path)
        .unwrap()
        .query_row("SELECT COUNT(*) FROM tasks", [], |r| r.get(0))
        .unwrap()
}

fn backup_dir(db: &Path) -> PathBuf {
    db.parent().unwrap().join("backup")
}

fn auto_snapshots(db: &Path) -> Vec<String> {
    let dir = backup_dir(db);
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().to_string())
                .collect()
        })
        .unwrap_or_default();
    names.retain(|name| name.starts_with('v') && name.ends_with(".db"));
    names
}

// M1-1 + M1-2: injected failure restores the db and keeps the snapshot.
#[test]
fn injected_failure_restores_db_and_keeps_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    build_versioned(&db, 6, true);
    assert_eq!(uv(&db), 6);

    let out = run(
        &["migrate"],
        &db,
        &[("TSUMUGI_INJECT_MIGRATION_FAILURE", "7")],
    );
    assert_eq!(
        out.status.code(),
        Some(2),
        "expected exit 2, stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("restored from"));

    assert_eq!(uv(&db), 6, "version must roll back");
    assert_eq!(task_count(&db), 1, "rows must be preserved");
    assert_eq!(integrity(&db), "ok");
    assert!(!auto_snapshots(&db).is_empty(), "snapshot must remain");
}

// M1-4 + M1-10: prune keeps five auto snapshots and never touches manual/pre-restore.
#[test]
fn prune_keeps_five_auto_and_keeps_manual_and_pre_restore() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    build_versioned(&db, 6, false);
    let bdir = backup_dir(&db);
    std::fs::create_dir_all(&bdir).unwrap();
    for i in 0..5 {
        std::fs::write(bdir.join(format!("v7-{i}.db")), b"x").unwrap();
    }
    std::fs::write(bdir.join("manual-1.db"), b"m").unwrap();
    std::fs::write(dir.path().join("pre-restore-1.db"), b"p").unwrap();

    let out = run(&["migrate"], &db, &[]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let autos = auto_snapshots(&db);
    assert!(autos.len() <= 5, "auto snapshots pruned: {autos:?}");
    assert!(bdir.join("manual-1.db").exists());
    assert!(dir.path().join("pre-restore-1.db").exists());
}

// M1-5: a held lock makes a second migration exit 1.
#[test]
fn concurrent_migration_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    build_versioned(&db, 6, false);

    let lock_path = dir.path().join("t.db.migrate.lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        assert_eq!(
            unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
    }

    let out = run(&["migrate"], &db, &[("TSUMUGI_LOCK_TIMEOUT_SECS", "1")]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("another process is migrating"));
}

// M1-7: restore refuses a newer db without --force, and accepts it with --force.
#[test]
fn restore_rejects_newer_without_force() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    build_versioned(&db, 7, false);

    let newer = dir.path().join("newer.db");
    {
        let conn = Connection::open(&newer).unwrap();
        conn.execute_batch("CREATE TABLE t(x)").unwrap();
        conn.pragma_update(None, "user_version", 999i64).unwrap();
    }

    let out = run(&["restore", newer.to_str().unwrap()], &db, &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("pass --force"));

    let forced = run(&["restore", newer.to_str().unwrap(), "--force"], &db, &[]);
    assert!(
        forced.status.success(),
        "{}",
        String::from_utf8_lossy(&forced.stderr)
    );
    assert_eq!(uv(&db), 999);
}

// M1-9: a restore leaves no -wal sidecar behind.
#[test]
fn restore_leaves_no_wal() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    build_versioned(&db, 7, true);

    let backup_out = run(&["backup"], &db, &[]);
    assert!(backup_out.status.success());
    let stdout = String::from_utf8_lossy(&backup_out.stdout).to_string();
    let bak = stdout
        .split_whitespace()
        .last()
        .map(PathBuf::from)
        .expect("backup path");

    // Dirty the db so a -wal exists.
    {
        let conn = Connection::open(&db).unwrap();
        conn.execute(
            "INSERT INTO projects(root, name, created_at, updated_at) VALUES('/q', 'q', 't', 't')",
            [],
        )
        .unwrap();
    }

    let out = run(&["restore", bak.to_str().unwrap(), "--force"], &db, &[]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !dir.path().join("t.db-wal").exists(),
        "wal must not survive a restore"
    );
}

// M1-3 (restore path): a corrupt backup is rejected.
#[test]
fn restore_rejects_corrupt_backup() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    build_versioned(&db, 7, false);
    let corrupt = dir.path().join("corrupt.db");
    std::fs::write(&corrupt, b"this is not a sqlite database").unwrap();

    let out = run(&["restore", corrupt.to_str().unwrap()], &db, &[]);
    assert!(!out.status.success(), "corrupt backup must be refused");
}

// M1-11: an over-large free-space requirement aborts before migration.
#[test]
fn insufficient_space_aborts_before_migration() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    build_versioned(&db, 6, true);

    let out = run(
        &["migrate"],
        &db,
        &[("TSUMUGI_MIN_FREE_BYTES", "999999999999999")],
    );
    assert_eq!(
        out.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("insufficient disk space"));
    assert_eq!(uv(&db), 6, "db must be untouched");
    assert_eq!(task_count(&db), 1);
    assert_eq!(integrity(&db), "ok");
}

// M1-12: a running server blocks restore unless --force.
#[test]
fn restore_refused_while_server_running() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    build_versioned(&db, 7, true);

    let bak = dir.path().join("bak.db");
    Connection::open(&db)
        .unwrap()
        .execute_batch(&format!("VACUUM INTO '{}'", bak.display()))
        .unwrap();

    // Simulate a running server holding the shared lock.
    let lock_path = dir.path().join("t.db.server.lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        assert_eq!(
            unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) },
            0
        );
    }

    let refused = run(&["restore", bak.to_str().unwrap()], &db, &[]);
    assert_eq!(refused.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("server is running"));

    let forced = run(&["restore", bak.to_str().unwrap(), "--force"], &db, &[]);
    assert!(
        forced.status.success(),
        "{}",
        String::from_utf8_lossy(&forced.stderr)
    );
    let stderr = String::from_utf8_lossy(&forced.stderr);
    assert!(
        stderr.contains("stale") || stderr.contains("restart"),
        "{stderr}"
    );
}

// M1-13: an injected restore failure is reported, keeps pre-restore, and leaves
// the database as it was before the attempt.
#[test]
fn restore_failure_is_reported_and_db_kept() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    build_versioned(&db, 6, true);

    let out = run(
        &["migrate"],
        &db,
        &[
            ("TSUMUGI_INJECT_MIGRATION_FAILURE", "7"),
            ("TSUMUGI_INJECT_RESTORE_FAILURE", "1"),
        ],
    );
    assert_eq!(
        out.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("pre-restore-"), "{stderr}");

    let pre: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.starts_with("pre-restore-"))
        .collect();
    assert!(!pre.is_empty(), "pre-restore file must exist");

    assert_eq!(uv(&db), 6, "db content must be unchanged");
    assert_eq!(task_count(&db), 1);
    assert_eq!(integrity(&db), "ok");
}

fn seed_counts(db: &Path) {
    let conn = Connection::open(db).unwrap();
    conn.execute(
        "INSERT INTO projects(root, name, created_at, updated_at) VALUES('/p', 'p', 't', 't')",
        [],
    )
    .unwrap();
    let pid = conn.last_insert_rowid();
    let rows: [(&str, &str, &str, Option<&str>); 5] = [
        ("1", "live todo", "todo", None),
        ("2", "live done", "done", None),
        ("3", "archived", "archived", None),
        ("4", "merged", "merged", None),
        ("5", "deleted", "todo", Some("2026-01-01T00:00:00Z")),
    ];
    for (id, title, status, deleted_at) in rows {
        conn.execute(
            "INSERT INTO tasks(project_id, id, id_sort, title, status, deleted_at, created_at, updated_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, 't', 't')",
            rusqlite::params![pid, id, id, title, status, deleted_at],
        )
        .unwrap();
    }
}

// 0.2.9 #022: `restore --dry-run` prints the backup/current task breakdown
// (live / archived / deleted) and writes nothing.
#[test]
fn restore_dry_run_reports_counts_without_writing() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    build_versioned(&db, 7, false);
    seed_counts(&db);
    let bak = dir.path().join("bak.db");
    Connection::open(&db)
        .unwrap()
        .execute_batch(&format!("VACUUM INTO '{}'", bak.display()))
        .unwrap();

    // Change the current db after the backup: one more live task.
    {
        let conn = Connection::open(&db).unwrap();
        let pid: i64 = conn
            .query_row("SELECT id FROM projects LIMIT 1", [], |r| r.get(0))
            .unwrap();
        conn.execute(
            "INSERT INTO tasks(project_id, id, id_sort, title, status, created_at, updated_at)
             VALUES(?1, '6', '6', 'added later', 'todo', 't', 't')",
            rusqlite::params![pid],
        )
        .unwrap();
    }
    let before = std::fs::read(&db).unwrap();
    let out = run(&["restore", bak.to_str().unwrap(), "--dry-run"], &db, &[]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("dry-run: would restore"), "{stdout}");
    assert!(
        stdout.contains("backup:  5 task(s): live 2, archived 2, deleted 1 (schema v7)"),
        "{stdout}"
    );
    assert!(
        stdout.contains("current: 6 task(s): live 3, archived 2, deleted 1 (schema v7)"),
        "{stdout}"
    );
    assert_eq!(task_count(&db), 6, "the database must be untouched");
    assert_eq!(
        std::fs::read(&db).unwrap(),
        before,
        "db bytes must be unchanged"
    );
    let leftovers: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|name| name.starts_with("pre-restore-"))
        .collect();
    assert!(leftovers.is_empty(), "no pre-restore file: {leftovers:?}");
}

// A missing backup file is refused (and restore never replaces the db with an
// empty database); a corrupt/newer backup is refused by the dry run too.
#[test]
fn restore_dry_run_validates_the_backup() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    build_versioned(&db, 7, true);

    let missing = dir.path().join("missing.db");
    for args in [
        vec!["restore", missing.to_str().unwrap(), "--dry-run"],
        vec!["restore", missing.to_str().unwrap()],
    ] {
        let out = run(&args, &db, &[]);
        assert!(!out.status.success(), "{args:?} must fail");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("backup not found"),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(task_count(&db), 1, "db must be kept");
        assert!(db.is_file(), "db must still exist");
    }

    let corrupt = dir.path().join("corrupt.db");
    std::fs::write(&corrupt, b"this is not a sqlite database").unwrap();
    let out = run(
        &["restore", corrupt.to_str().unwrap(), "--dry-run"],
        &db,
        &[],
    );
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("integrity check failed"));

    let newer = dir.path().join("newer.db");
    {
        let conn = Connection::open(&newer).unwrap();
        conn.execute_batch("CREATE TABLE t(x)").unwrap();
        conn.pragma_update(None, "user_version", 999i64).unwrap();
    }
    let refused = run(&["restore", newer.to_str().unwrap(), "--dry-run"], &db, &[]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("pass --force"));
    let forced = run(
        &["restore", newer.to_str().unwrap(), "--force", "--dry-run"],
        &db,
        &[],
    );
    assert!(
        forced.status.success(),
        "{}",
        String::from_utf8_lossy(&forced.stderr)
    );
    assert_eq!(task_count(&db), 1, "dry-run still writes nothing");
}
