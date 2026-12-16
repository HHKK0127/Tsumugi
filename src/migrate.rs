// SPDX-License-Identifier: MIT OR Apache-2.0
//! Pre-migration snapshots, failure recovery, and manual backup/restore (M1).
//!
//! A migration that fails must leave the database exactly as it was. Before
//! applying anything we take a verified `VACUUM INTO` snapshot; if a version
//! fails, the snapshot is copied back over the database.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Result};
use rusqlite::{Connection, OpenFlags};

use crate::migrations;

/// How many automatic snapshots to keep (`manual-` / `pre-restore-` excluded).
const SNAPSHOT_KEEP: usize = 5;
const LOCK_TIMEOUT_SECS: u64 = 30;

/// Result of [`ensure_current`].
#[derive(Debug)]
pub enum MigrateOutcome {
    UpToDate,
    Migrated,
    Restored {
        from: PathBuf,
        version: u32,
    },
    /// Migration failed and the snapshot could not be restored.
    Failed {
        message: String,
    },
}

// ---------------------------------------------------------------------- //
// lock
// ---------------------------------------------------------------------- //
struct MigrateLock {
    #[allow(dead_code)]
    file: std::fs::File,
}

impl MigrateLock {
    fn acquire(db_path: &Path) -> Result<Self> {
        let path = lock_path(db_path);
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&path)?;

        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            let timeout = std::env::var("TSUMUGI_LOCK_TIMEOUT_SECS")
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or(LOCK_TIMEOUT_SECS);
            let fd = file.as_raw_fd();
            let deadline = std::time::Instant::now() + Duration::from_secs(timeout);
            loop {
                if unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                    return Ok(Self { file });
                }
                if std::time::Instant::now() >= deadline {
                    bail!("another process is migrating (db={})", db_path.display());
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        #[cfg(not(unix))]
        {
            Ok(Self { file })
        }
    }
}

impl Drop for MigrateLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            unsafe {
                libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
            }
        }
    }
}

fn lock_path(db_path: &Path) -> PathBuf {
    let mut name = db_path.as_os_str().to_os_string();
    name.push(".migrate.lock");
    PathBuf::from(name)
}

fn server_lock_path(db_path: &Path) -> PathBuf {
    let mut name = db_path.as_os_str().to_os_string();
    name.push(".server.lock");
    PathBuf::from(name)
}

fn open_lock(path: &Path) -> Result<std::fs::File> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    Ok(std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)?)
}

#[cfg(unix)]
fn try_flock(file: &std::fs::File, exclusive: bool) -> bool {
    use std::os::unix::io::AsRawFd;
    let op = if exclusive {
        libc::LOCK_EX
    } else {
        libc::LOCK_SH
    };
    (unsafe { libc::flock(file.as_raw_fd(), op | libc::LOCK_NB) }) == 0
}

#[cfg(not(unix))]
fn try_flock(_file: &std::fs::File, _exclusive: bool) -> bool {
    true
}

/// A held `flock` on `<db>.server.lock`. When shared, the server is serving;
/// when exclusive, a writer (migrate/restore) owns the database.
pub struct FileLock {
    #[allow(dead_code)]
    file: std::fs::File,
}

impl Drop for FileLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            unsafe {
                libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
            }
        }
    }
}

/// Hold a **shared** server lock for the lifetime of the process.
pub fn hold_server_lock(db_path: &Path) -> Result<FileLock> {
    let file = open_lock(&server_lock_path(db_path))?;
    loop {
        if try_flock(&file, false) {
            return Ok(FileLock { file });
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Take an **exclusive** lock for a writer.
///
/// Returns `Ok(None)` (with a warning) when a server is running and `force` is
/// set; the caller then proceeds unlocked and must remind the user to restart.
pub fn lock_for_write(db_path: &Path, force: bool) -> Result<Option<FileLock>> {
    let file = open_lock(&server_lock_path(db_path))?;
    if try_flock(&file, true) {
        return Ok(Some(FileLock { file }));
    }
    if force {
        eprintln!("warn: server may serve stale data; restart it");
        Ok(None)
    } else {
        bail!("server is running; stop it or use --force")
    }
}

fn backup_dir(db_path: &Path) -> PathBuf {
    db_path.parent().unwrap_or(Path::new(".")).join("backup")
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

// ---------------------------------------------------------------------- //
// disk / snapshot helpers
// ---------------------------------------------------------------------- //
#[allow(clippy::unnecessary_cast)]
fn check_space(db_path: &Path, needed: u64) -> Result<()> {
    // A test hook can force the requirement so the failure path is exercised.
    let needed = std::env::var("TSUMUGI_MIN_FREE_BYTES")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(needed);
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let dir = db_path.parent().unwrap_or(Path::new("."));
        let c = std::ffi::CString::new(dir.as_os_str().as_bytes())?;
        let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(c.as_ptr(), &mut stat) } == 0 {
            let available = stat.f_bavail as u64 * stat.f_frsize as u64;
            if available < needed {
                let mb = needed.div_ceil(1024 * 1024);
                bail!("insufficient disk space; need {mb} MB");
            }
        }
    }
    let _ = needed;
    Ok(())
}

fn vacuum_into(conn: &Connection, dest: &Path) -> Result<()> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let escaped = dest.to_string_lossy().replace('\'', "''");
    conn.execute_batch(&format!("VACUUM INTO '{escaped}'"))?;
    Ok(())
}

fn verify_snapshot(path: &Path, expected_version: u32) -> Result<()> {
    let conn = Connection::open(path)?;
    let integrity: String = conn.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    if integrity != "ok" {
        bail!("snapshot integrity failed; aborting");
    }
    let version = migrations::user_version(&conn)?;
    if version != expected_version {
        bail!("snapshot user_version mismatch ({version} != {expected_version}); aborting");
    }
    Ok(())
}

/// Copy *snapshot* over the database, moving the current file aside first.
///
/// Returns the `pre-restore-*.db` path. The snapshot itself is never removed.
fn restore_from(db_path: &Path, snapshot: &Path) -> Result<PathBuf> {
    for suffix in ["-wal", "-shm"] {
        let mut side = db_path.as_os_str().to_os_string();
        side.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(side));
    }

    let pre = db_path
        .parent()
        .unwrap_or(Path::new("."))
        .join(format!("pre-restore-{}.db", unix_now()));
    if db_path.exists() {
        std::fs::rename(db_path, &pre)
            .or_else(|_| std::fs::copy(db_path, &pre).map(|_| ()))
            .map_err(|e| anyhow!("failed to move current db aside: {e}"))?;
    }

    let inject_fail = std::env::var("TSUMUGI_INJECT_RESTORE_FAILURE")
        .ok()
        .as_deref()
        == Some("1");
    let copy_result: std::io::Result<()> = if inject_fail {
        Err(std::io::Error::other("injected restore failure"))
    } else {
        std::fs::copy(snapshot, db_path).map(|_| ())
    };
    if let Err(err) = copy_result {
        // Put the original back in place (keeping the aside copy as evidence).
        let _ = std::fs::copy(&pre, db_path);
        bail!("restore failed; backup kept at {}: {err}", pre.display());
    }
    if let Ok(file) = std::fs::File::open(db_path) {
        let _ = file.sync_all();
    }

    let conn = Connection::open(db_path)?;
    let integrity: String = conn.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    if integrity != "ok" {
        bail!("restore failed; backup kept at {}", pre.display());
    }
    Ok(pre)
}

fn prune_snapshots(db_path: &Path) -> Result<()> {
    let dir = backup_dir(db_path);
    if !dir.exists() {
        return Ok(());
    }
    let mut snapshots: Vec<PathBuf> = std::fs::read_dir(&dir)?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .map(|name| {
                    let name = name.to_string_lossy();
                    name.starts_with('v') && name.ends_with(".db")
                })
                .unwrap_or(false)
        })
        .collect();
    snapshots.sort();
    while snapshots.len() > SNAPSHOT_KEEP {
        let oldest = snapshots.remove(0);
        let _ = std::fs::remove_file(oldest);
    }
    Ok(())
}

// ---------------------------------------------------------------------- //
// public API
// ---------------------------------------------------------------------- //
/// Bring the database up to [`migrations::SCHEMA_VERSION`], backing it up first.
pub fn ensure_current(db_path: &Path, no_backup: bool) -> Result<MigrateOutcome> {
    if db_path.as_os_str() == ":memory:" || !db_path.exists() {
        let conn = Connection::open(db_path)?;
        migrations::migrate(&conn)?;
        return Ok(MigrateOutcome::Migrated);
    }

    let current = {
        let conn = Connection::open(db_path)?;
        migrations::user_version(&conn)?
    };
    if current > migrations::SCHEMA_VERSION {
        bail!(
            "db is newer than binary (db={current}, bin={})",
            migrations::SCHEMA_VERSION
        );
    }
    if current == migrations::SCHEMA_VERSION {
        return Ok(MigrateOutcome::UpToDate);
    }

    let _lock = MigrateLock::acquire(db_path)?;

    let conn = Connection::open(db_path)?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    let current = migrations::user_version(&conn)?;
    if current >= migrations::SCHEMA_VERSION {
        return Ok(MigrateOutcome::UpToDate);
    }

    let inject = std::env::var("TSUMUGI_INJECT_MIGRATION_FAILURE")
        .ok()
        .and_then(|value| value.parse::<u32>().ok());

    let db_size = std::fs::metadata(db_path).map(|m| m.len()).unwrap_or(0);
    check_space(db_path, db_size * 3 + 1024 * 1024)?;

    let snapshot = if no_backup {
        eprintln!("warn: no snapshot");
        None
    } else {
        let snap =
            backup_dir(db_path).join(format!("v{}-{}.db", migrations::SCHEMA_VERSION, unix_now()));
        vacuum_into(&conn, &snap).map_err(|_| anyhow!("snapshot failed; db untouched"))?;
        verify_snapshot(&snap, current)?;
        Some(snap)
    };

    match migrations::apply_pending(&conn, inject) {
        Ok(()) => {
            let _ = conn.pragma_update(None, "wal_checkpoint", "TRUNCATE");
            drop(conn);
            prune_snapshots(db_path)?;
            Ok(MigrateOutcome::Migrated)
        }
        Err(_err) => {
            drop(conn);
            match &snapshot {
                Some(snap) => match restore_from(db_path, snap) {
                    Ok(_) => Ok(MigrateOutcome::Restored {
                        from: snap.clone(),
                        version: current,
                    }),
                    Err(err) => Ok(MigrateOutcome::Failed {
                        message: err.to_string(),
                    }),
                },
                None => Ok(MigrateOutcome::Failed {
                    message: "migration failed and no snapshot was taken".to_string(),
                }),
            }
        }
    }
}

/// Take a manual snapshot (`manual-<unix>.db`) and verify it.
pub fn backup(db_path: &Path) -> Result<PathBuf> {
    let dest = backup_dir(db_path).join(format!("manual-{}.db", unix_now()));
    let conn = Connection::open(db_path)?;
    let version = migrations::user_version(&conn)?;
    vacuum_into(&conn, &dest)?;
    verify_snapshot(&dest, version)?;
    Ok(dest)
}

/// One entry from [`list_backups`].
#[derive(Debug)]
pub struct BackupInfo {
    pub path: PathBuf,
    pub kind: &'static str,
    pub version: u32,
    pub size: u64,
}

pub fn list_backups(db_path: &Path) -> Result<Vec<BackupInfo>> {
    let mut paths: Vec<PathBuf> = Vec::new();
    for dir in [
        backup_dir(db_path),
        db_path.parent().unwrap_or(Path::new(".")).to_path_buf(),
    ] {
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                if name.ends_with(".db")
                    && (name.starts_with('v')
                        || name.starts_with("manual-")
                        || name.starts_with("pre-restore-"))
                {
                    paths.push(path);
                }
            }
        }
    }
    paths.sort();
    paths.dedup();

    let mut out = Vec::new();
    for path in paths {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let kind = if name.starts_with("manual-") {
            "manual"
        } else if name.starts_with("pre-restore-") {
            "pre-restore"
        } else {
            "auto"
        };
        let version = Connection::open(&path)
            .ok()
            .and_then(|conn| migrations::user_version(&conn).ok())
            .unwrap_or(0);
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        out.push(BackupInfo {
            path,
            kind,
            version,
            size,
        });
    }
    Ok(out)
}

/// Open *file* as a backup and run the read-only restore checks (existence,
/// integrity, schema version). Read-only, so it never creates a missing file.
fn check_backup(file: &Path, force: bool) -> Result<Connection> {
    if !file.is_file() {
        bail!("backup not found: {}", file.display());
    }
    let conn = Connection::open_with_flags(
        file,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| anyhow!("cannot open backup: {e}"))?;
    let integrity: String = conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .map_err(|e| anyhow!("backup integrity check failed: {}: {e}", file.display()))?;
    if integrity != "ok" {
        bail!("backup integrity check failed: {}", file.display());
    }
    let version = migrations::user_version(&conn)?;
    if version > migrations::SCHEMA_VERSION && !force {
        bail!(
            "backup is newer (version {version} > {}); pass --force",
            migrations::SCHEMA_VERSION
        );
    }
    Ok(conn)
}

/// Restore the database from *file*.
pub fn restore(db_path: &Path, file: &Path, force: bool) -> Result<PathBuf> {
    let conn = check_backup(file, force)?;
    drop(conn);
    let _lock = MigrateLock::acquire(db_path)?;
    restore_from(db_path, file)
}

/// Task counts in one database file (for the restore preview).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DbSummary {
    pub schema_version: u32,
    pub total: usize,
    /// Not deleted and not archived/merged.
    pub live: usize,
    /// Not deleted, status `archived` or `merged`.
    pub archived: usize,
    /// `deleted_at IS NOT NULL`.
    pub deleted: usize,
}

/// The read-only preview of a restore: counts in the backup and in the database
/// that would be replaced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestorePreview {
    pub backup: DbSummary,
    pub current: Option<DbSummary>,
}

fn summarize_conn(conn: &Connection) -> Result<DbSummary> {
    let schema_version = migrations::user_version(conn)?;
    let has_tasks: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='tasks')",
        [],
        |r| r.get(0),
    )?;
    if !has_tasks {
        return Ok(DbSummary {
            schema_version,
            ..Default::default()
        });
    }
    let mut stmt = conn.prepare("PRAGMA table_info(tasks)")?;
    let columns: HashSet<String> = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<_>>()?;
    let total: i64 = conn.query_row("SELECT COUNT(*) FROM tasks", [], |r| r.get(0))?;
    let deleted: i64 = if columns.contains("deleted_at") {
        conn.query_row(
            "SELECT COUNT(*) FROM tasks WHERE deleted_at IS NOT NULL",
            [],
            |r| r.get(0),
        )?
    } else {
        0
    };
    let archived: i64 = if columns.contains("status") {
        let guard = if columns.contains("deleted_at") {
            "deleted_at IS NULL AND status IN ('archived','merged')"
        } else {
            "status IN ('archived','merged')"
        };
        conn.query_row(
            &format!("SELECT COUNT(*) FROM tasks WHERE {guard}"),
            [],
            |r| r.get(0),
        )?
    } else {
        0
    };
    let live = (total - deleted - archived).max(0);
    Ok(DbSummary {
        schema_version,
        total: total.max(0) as usize,
        live: live as usize,
        archived: archived.max(0) as usize,
        deleted: deleted.max(0) as usize,
    })
}

/// Validate *file* as a restore source and summarize the task counts in it and
/// in the current database, without writing anything.
pub fn restore_preview(db_path: &Path, file: &Path, force: bool) -> Result<RestorePreview> {
    let backup_conn = check_backup(file, force)?;
    let backup = summarize_conn(&backup_conn)?;
    let current = if db_path.is_file() {
        let conn = Connection::open_with_flags(
            db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| anyhow!("cannot open current database: {e}"))?;
        Some(summarize_conn(&conn)?)
    } else {
        None
    };
    Ok(RestorePreview { backup, current })
}
