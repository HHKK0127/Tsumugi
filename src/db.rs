// SPDX-License-Identifier: MIT OR Apache-2.0
//! SQLite connection management.
//!
//! A single database stores every project, separated by `project_id`, so each
//! project gets a logically independent ledger without scattering files. The
//! schema itself lives in [`crate::migrations`].

use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use rusqlite::Connection;

use crate::migrations;

/// Open (creating if needed) the SQLite database, apply pending migrations and
/// configure sensible concurrency defaults.
pub fn connect(path: &Path) -> Result<Connection> {
    let is_memory = path.as_os_str() == ":memory:";
    if !is_memory {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
    }
    let conn = Connection::open(path)?;
    // Wait rather than fail when another connection is mid-write.
    conn.busy_timeout(Duration::from_millis(5_000))?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    if !is_memory {
        // Best-effort: WAL keeps concurrent readers and a single writer happy.
        let _ = conn.pragma_update(None, "journal_mode", "WAL");
    }
    migrations::migrate(&conn)?;
    migrations::backfill_id_sort(&conn)?;
    Ok(conn)
}
