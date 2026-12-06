// SPDX-License-Identifier: MIT OR Apache-2.0
//! B1: migration 8 rebuilds `tasks` without losing anything.

use std::path::Path;

use rusqlite::Connection;
use tsumugi::migrations;

/// Split a `CREATE TABLE ... ( ... )` body on top-level commas.
fn body_items(sql: &str) -> Vec<String> {
    let start = sql.find('(').unwrap();
    let end = sql.rfind(')').unwrap();
    let body = &sql[start + 1..end];
    let mut items = Vec::new();
    let mut depth = 0i32;
    let mut current = String::new();
    for ch in body.chars() {
        match ch {
            '(' => {
                depth += 1;
                current.push(ch);
            }
            ')' => {
                depth -= 1;
                current.push(ch);
            }
            ',' if depth == 0 => {
                items.push(current.split_whitespace().collect::<Vec<_>>().join(" "));
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    if !current.trim().is_empty() {
        items.push(current.split_whitespace().collect::<Vec<_>>().join(" "));
    }
    items
}

fn table_sql(conn: &Connection) -> String {
    conn.query_row(
        "SELECT sql FROM sqlite_master WHERE type='table' AND name='tasks'",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

fn index_names(conn: &Connection) -> Vec<String> {
    let mut stmt = conn
        .prepare(
            "SELECT name FROM sqlite_master WHERE type='index' AND tbl_name='tasks'
               AND name NOT LIKE 'sqlite_autoindex%' ORDER BY name",
        )
        .unwrap();
    let rows = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    rows
}

/// Build a v7 database with one project and two tasks.
fn v7(path: &Path) -> Connection {
    let conn = Connection::open(path).unwrap();
    conn.pragma_update(None, "foreign_keys", "ON").unwrap();
    migrations::apply_upto(&conn, 7).unwrap();
    conn.execute(
        "INSERT INTO projects(id, root, name, created_at, updated_at)
         VALUES(1, '/p', NULL, 't', 't')",
        [],
    )
    .unwrap();
    for (id, sort) in [("1", "000001"), ("2", "000002")] {
        conn.execute(
            "INSERT INTO tasks(project_id, id, id_sort, title, status, priority, position,
                               created_at, updated_at, version)
             VALUES(1, ?1, ?2, 't', 'todo', 'medium', 0, 't', 't', 1)",
            rusqlite::params![id, sort],
        )
        .unwrap();
    }
    conn
}

// B1-1 / B1-3 / B1-5: rebuild loses nothing, keeps rows, adds the defer index.
#[test]
fn rebuild_preserves_schema_and_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let conn = v7(&path);
    let before_sql = table_sql(&conn);
    let before_items: std::collections::HashSet<String> =
        body_items(&before_sql).into_iter().collect();
    let before_indexes = index_names(&conn);
    let before_rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM tasks", [], |r| r.get(0))
        .unwrap();
    drop(conn);

    // Migrate 7 -> current (v8 rebuild, then v9); this also takes the M1 snapshot.
    let outcome = tsumugi::migrate::ensure_current(&path, false).unwrap();
    assert!(matches!(
        outcome,
        tsumugi::migrate::MigrateOutcome::Migrated
    ));

    let conn = Connection::open(&path).unwrap();
    assert_eq!(
        migrations::user_version(&conn).unwrap(),
        migrations::SCHEMA_VERSION
    );

    // B1-1: every column/constraint survived; only expected items were added.
    let after_sql = table_sql(&conn);
    let after_items: std::collections::HashSet<String> =
        body_items(&after_sql).into_iter().collect();
    for item in &before_items {
        assert!(after_items.contains(item), "lost schema item: {item}");
    }
    let added: Vec<&String> = after_items.difference(&before_items).collect();
    for item in &added {
        let ok = item.starts_with("superseded_by")
            || item.starts_with("defer_until")
            || item.starts_with("blocked_manual")
            || item.starts_with("forced_at")
            || item.starts_with("forced_reason")
            || item.starts_with("forced_why")
            || item.starts_with("CHECK");
        assert!(ok, "unexpected addition: {item}");
    }
    assert!(
        after_sql.contains("'superseded'"),
        "CHECK must allow superseded"
    );

    // B1-2: all previous indexes survived, plus the new ones.
    let after_indexes = index_names(&conn);
    for name in &before_indexes {
        assert!(after_indexes.contains(name), "lost index: {name}");
    }
    assert!(after_indexes.contains(&"idx_tasks_defer".to_string()));
    assert!(after_indexes.contains(&"idx_tasks_superseded".to_string()));

    // B1-3: row count matches; FK and integrity are clean.
    let after_rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM tasks", [], |r| r.get(0))
        .unwrap();
    assert_eq!(before_rows, after_rows);
    let fk: i64 = conn
        .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(fk, 0);
    let integrity: String = conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(integrity, "ok");

    // B1-5: the defer_until partial index is present and partial.
    let defer_sql: String = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type='index' AND name='idx_tasks_defer'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(defer_sql.contains("defer_until IS NOT NULL"), "{defer_sql}");

    // The relations table exists.
    let relations: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='task_relations'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(relations, 1);
}

// B1-6: the CHECK allows a manual archive reason.
#[test]
fn manual_archived_reason_is_allowed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    drop(v7(&path));
    tsumugi::migrate::ensure_current(&path, false).unwrap();

    let conn = Connection::open(&path).unwrap();
    conn.execute(
        "UPDATE tasks SET archived_reason = 'manual', status = 'archived' WHERE id = '1'",
        [],
    )
    .unwrap();
    let reason: String = conn
        .query_row(
            "SELECT archived_reason FROM tasks WHERE id = '1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(reason, "manual");
}

// B1-4: the pre-migration snapshot is named for the target schema version.
#[test]
fn migration_creates_v8_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    drop(v7(&path));
    tsumugi::migrate::ensure_current(&path, false).unwrap();

    let backup = dir.path().join("backup");
    let prefix = format!("v{}-", migrations::SCHEMA_VERSION);
    let snapshots: Vec<String> = std::fs::read_dir(&backup)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|name| name.starts_with(&prefix) && name.ends_with(".db"))
        .collect();
    assert!(
        !snapshots.is_empty(),
        "expected backup/{prefix}*.db, found {snapshots:?}"
    );
}
