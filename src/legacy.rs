// SPDX-License-Identifier: MIT OR Apache-2.0
//! One-time migration from a previous `opencode-todo` installation.
//!
//! The database and config paths changed with the rename to `tsumugi`, so the
//! first run copies the old database into the new location (leaving the old one
//! untouched) and fills in any config/state keys the new files are missing.

use std::path::Path;

use anyhow::{bail, Context, Result};
use rusqlite::{Connection, OpenFlags};

/// Migrate using the standard, environment-derived paths.
pub fn migrate_legacy_default(explicit_db: bool) -> Result<Option<String>> {
    migrate_legacy(
        explicit_db,
        &crate::config::db_path(),
        &crate::config::legacy_db_path(),
        &crate::config::config_path(),
        &crate::config::legacy_config_path(),
        &crate::config::state_path(),
        &crate::config::legacy_state_path(),
    )
}

/// Copy the legacy database to *new_db* when it is safe to do so.
///
/// Returns `Some(message)` exactly when a copy happened. The migration is
/// skipped when the database path was set explicitly, when the new database
/// already exists, or when there is no legacy database to migrate.
pub fn migrate_legacy(
    explicit_db: bool,
    new_db: &Path,
    old_db: &Path,
    new_cfg: &Path,
    old_cfg: &Path,
    new_state: &Path,
    old_state: &Path,
) -> Result<Option<String>> {
    if explicit_db || new_db.exists() || !old_db.exists() {
        return Ok(None);
    }

    copy_database(old_db, new_db)?;
    merge_json_file(old_cfg, new_cfg);
    merge_json_file(old_state, new_state);
    Ok(Some(format!("migrated from {}", old_db.display())))
}

/// Copy `old` to `new` with `VACUUM INTO` and verify the result.
///
/// `VACUUM INTO` yields a clean, consistent copy that never includes a `-wal`
/// or `-shm` sidecar. If the copy fails its integrity check we delete the
/// partial file and abort, leaving the original database untouched.
fn copy_database(old: &Path, new: &Path) -> Result<()> {
    if let Some(parent) = new.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }

    let src = Connection::open_with_flags(old, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("opening legacy database {}", old.display()))?;
    let escaped = new.to_string_lossy().replace('\'', "''");
    src.execute_batch(&format!("VACUUM INTO '{escaped}'"))?;
    drop(src);

    let check = Connection::open(new)?;
    let result: String = check.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    if result != "ok" {
        drop(check);
        let _ = std::fs::remove_file(new);
        bail!("integrity check failed on copy; old db untouched");
    }
    Ok(())
}

/// Copy keys present in *old* but missing from *new* (creating *new* if needed).
fn merge_json_file(old: &Path, new: &Path) {
    if !old.exists() {
        return;
    }
    let old_value: Option<serde_json::Value> = std::fs::read_to_string(old)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok());
    let Some(serde_json::Value::Object(old_map)) = old_value else {
        return;
    };

    let mut new_map: serde_json::Map<String, serde_json::Value> = std::fs::read_to_string(new)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();

    let mut changed = !new.exists();
    for (key, value) in old_map {
        if !new_map.contains_key(&key) {
            new_map.insert(key, value);
            changed = true;
        }
    }
    if !changed {
        return;
    }

    if let Some(parent) = new.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(text) = serde_json::to_string_pretty(&serde_json::Value::Object(new_map)) {
        let _ = std::fs::write(new, format!("{text}\n"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    fn write_min_db(path: &Path, title: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let conn = db::connect(path).unwrap();
        let pid = conn
            .query_row(
                "INSERT INTO projects(root, name, created_at, updated_at)
                 VALUES('/x','x','t','t') RETURNING id",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap();
        conn.execute(
            "INSERT INTO tasks(project_id, id, id_sort, title, created_at, updated_at)
             VALUES(?1, '1', '000001', ?2, 't', 't')",
            rusqlite::params![pid, title],
        )
        .unwrap();
    }

    #[test]
    fn copies_legacy_database_and_keeps_original() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("old/todo.db");
        let new = dir.path().join("new/todo.db");
        write_min_db(&old, "hello");

        let msg = migrate_legacy(
            false,
            &new,
            &old,
            &dir.path().join("old/config.json"),
            &dir.path().join("new/config.json"),
            &dir.path().join("old/state.json"),
            &dir.path().join("new/state.json"),
        )
        .unwrap();

        assert!(msg.unwrap().contains("migrated from"));
        assert!(old.exists(), "legacy db must remain");
        let conn = Connection::open(&new).unwrap();
        let title: String = conn
            .query_row("SELECT title FROM tasks WHERE id='1'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(title, "hello");
    }

    #[test]
    fn skips_when_database_is_explicit() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("old/todo.db");
        let new = dir.path().join("new/todo.db");
        write_min_db(&old, "x");

        let msg = migrate_legacy(
            true,
            &new,
            &old,
            &dir.path().join("c1.json"),
            &dir.path().join("c2.json"),
            &dir.path().join("s1.json"),
            &dir.path().join("s2.json"),
        )
        .unwrap();
        assert!(msg.is_none());
        assert!(!new.exists());
    }

    #[test]
    fn skips_when_new_database_already_exists() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("old/todo.db");
        let new = dir.path().join("new/todo.db");
        write_min_db(&old, "x");
        write_min_db(&new, "existing");

        let msg = migrate_legacy(
            false,
            &new,
            &old,
            &dir.path().join("c1.json"),
            &dir.path().join("c2.json"),
            &dir.path().join("s1.json"),
            &dir.path().join("s2.json"),
        )
        .unwrap();
        assert!(msg.is_none());
    }

    #[test]
    fn corrupt_legacy_database_leaves_original_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("old/todo.db");
        let new = dir.path().join("new/todo.db");
        std::fs::create_dir_all(old.parent().unwrap()).unwrap();
        std::fs::write(&old, b"this is not a sqlite database").unwrap();

        let result = migrate_legacy(
            false,
            &new,
            &old,
            &dir.path().join("c1.json"),
            &dir.path().join("c2.json"),
            &dir.path().join("s1.json"),
            &dir.path().join("s2.json"),
        );
        assert!(result.is_err());
        assert!(old.exists(), "legacy db must be intact");
        assert!(!new.exists(), "no partial copy should be left behind");
    }

    #[test]
    fn config_keys_are_merged() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("old/config.json");
        let new = dir.path().join("new/config.json");
        std::fs::create_dir_all(old.parent().unwrap()).unwrap();
        std::fs::create_dir_all(new.parent().unwrap()).unwrap();
        std::fs::write(&old, r#"{"require_reason":true,"stale_days":30}"#).unwrap();
        std::fs::write(&new, r#"{"require_reason":false,"ignore_dirs":["x"]}"#).unwrap();

        merge_json_file(&old, &new);

        let merged: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&new).unwrap()).unwrap();
        // Existing key wins, missing key is filled in.
        assert_eq!(merged["require_reason"], serde_json::json!(false));
        assert_eq!(merged["stale_days"], serde_json::json!(30));
    }
}
