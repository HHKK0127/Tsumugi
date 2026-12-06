// SPDX-License-Identifier: MIT OR Apache-2.0
//! Schema migrations driven by SQLite's `PRAGMA user_version`.
//!
//! Each migration runs in its own `BEGIN IMMEDIATE` transaction. Most are plain
//! SQL, but a migration that needs to add a `CHECK` constraint (which SQLite
//! cannot `ALTER` in) rebuilds the table in Rust via [`Migration::Rebuild`].

use anyhow::{bail, Result};
use rusqlite::{params, Connection};

/// The schema version this build expects after migration.
pub const SCHEMA_VERSION: u32 = 11;

/// v1 — the initial schema. Every statement is `IF NOT EXISTS`, so this is
/// idempotent on databases created before `user_version` was tracked.
const V1: &str = r#"
CREATE TABLE IF NOT EXISTS projects (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    root       TEXT NOT NULL UNIQUE,
    name       TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS tasks (
    project_id   INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    id           TEXT    NOT NULL,
    parent_id    TEXT,
    title        TEXT    NOT NULL,
    description  TEXT,
    status       TEXT    NOT NULL DEFAULT 'todo',
    priority     TEXT    NOT NULL DEFAULT 'medium',
    due          TEXT,
    assignee     TEXT,
    position     INTEGER NOT NULL DEFAULT 0,
    created_at   TEXT    NOT NULL,
    updated_at   TEXT    NOT NULL,
    completed_at TEXT,
    PRIMARY KEY (project_id, id),
    FOREIGN KEY (project_id, parent_id) REFERENCES tasks(project_id, id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_tasks_project_status ON tasks(project_id, status);
CREATE INDEX IF NOT EXISTS idx_tasks_parent ON tasks(project_id, parent_id);

CREATE TABLE IF NOT EXISTS tags (
    project_id INTEGER NOT NULL,
    task_id    TEXT    NOT NULL,
    tag        TEXT    NOT NULL,
    PRIMARY KEY (project_id, task_id, tag),
    FOREIGN KEY (project_id, task_id) REFERENCES tasks(project_id, id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS notes (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id INTEGER NOT NULL,
    task_id    TEXT    NOT NULL,
    body       TEXT    NOT NULL,
    created_at TEXT    NOT NULL,
    FOREIGN KEY (project_id, task_id) REFERENCES tasks(project_id, id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS sources (
    project_id INTEGER NOT NULL,
    task_id    TEXT    NOT NULL,
    path       TEXT    NOT NULL,
    line       INTEGER NOT NULL,
    kind       TEXT    NOT NULL,
    PRIMARY KEY (project_id, task_id),
    FOREIGN KEY (project_id, task_id) REFERENCES tasks(project_id, id) ON DELETE CASCADE
);
"#;

/// v2 — optimistic locking + soft delete.
const V2: &str = r#"
ALTER TABLE tasks ADD COLUMN version INTEGER NOT NULL DEFAULT 1;
ALTER TABLE tasks ADD COLUMN deleted_at TEXT;
CREATE INDEX IF NOT EXISTS idx_tasks_deleted ON tasks(project_id, deleted_at);
"#;

/// v3 — merge/audit foundation.
///
/// NOTE (spec vs. code): tasks use a composite key `(project_id, id)` where `id`
/// is TEXT, so every FK is `(project_id, task_id)`.
const V3: &str = r#"
CREATE TABLE IF NOT EXISTS task_sources (
    id         INTEGER PRIMARY KEY,
    project_id INTEGER NOT NULL,
    task_id    TEXT NOT NULL,
    file       TEXT NOT NULL,
    line       INTEGER,
    kind       TEXT NOT NULL,
    hash       TEXT NOT NULL,
    last_seen  TEXT NOT NULL,
    UNIQUE(project_id, task_id, file, hash),
    FOREIGN KEY (project_id, task_id) REFERENCES tasks(project_id, id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_sources_hash ON task_sources(project_id, hash);
CREATE INDEX IF NOT EXISTS idx_sources_file ON task_sources(project_id, file);

INSERT OR IGNORE INTO task_sources(project_id, task_id, file, line, kind, hash, last_seen)
    SELECT project_id, task_id, path, line, kind, path || ':' || COALESCE(line, 0), ''
      FROM sources;
DROP TABLE IF EXISTS sources;

CREATE TABLE IF NOT EXISTS task_aliases (
    project_id INTEGER NOT NULL,
    alias      TEXT NOT NULL,
    task_id    TEXT NOT NULL,
    PRIMARY KEY (project_id, alias, task_id),
    FOREIGN KEY (project_id, task_id) REFERENCES tasks(project_id, id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_aliases_alias ON task_aliases(project_id, alias);

CREATE TABLE IF NOT EXISTS activity_log (
    id         INTEGER PRIMARY KEY,
    project_id INTEGER NOT NULL,
    task_id    TEXT,
    actor      TEXT NOT NULL,
    action     TEXT NOT NULL,
    field      TEXT,
    old_value  TEXT,
    new_value  TEXT,
    at         TEXT NOT NULL,
    FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_activity_task ON activity_log(project_id, task_id, at DESC);

ALTER TABLE tasks ADD COLUMN merged_into TEXT;
ALTER TABLE tasks ADD COLUMN merged_from_status TEXT;
ALTER TABLE tasks ADD COLUMN archived_reason TEXT;
"#;

/// v4 — task dependencies.
const V4: &str = r#"
CREATE TABLE IF NOT EXISTS task_blockers (
    project_id INTEGER NOT NULL,
    task_id    TEXT NOT NULL,
    blocker_id TEXT NOT NULL,
    PRIMARY KEY (project_id, task_id, blocker_id),
    FOREIGN KEY (project_id, task_id) REFERENCES tasks(project_id, id) ON DELETE CASCADE,
    FOREIGN KEY (project_id, blocker_id) REFERENCES tasks(project_id, id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_blockers_task ON task_blockers(project_id, task_id);
CREATE INDEX IF NOT EXISTS idx_blockers_blocker ON task_blockers(project_id, blocker_id);
"#;

/// v6 — track when a source comment went missing.
///
/// Without `-U0` context lines, untouched comments never update `last_seen`, so
/// "removed" must be tracked explicitly: a `-` line sets `missing_since`, and a
/// reappearing `+` line (or a worktree rescan) clears it.
const V6: &str = r#"
ALTER TABLE task_sources ADD COLUMN missing_since TEXT;
CREATE INDEX IF NOT EXISTS idx_sources_missing ON task_sources(project_id, missing_since);
"#;

/// v7 — saved views (spec 3.6).
const V7: &str = r#"
CREATE TABLE IF NOT EXISTS saved_views (
    id         INTEGER PRIMARY KEY,
    project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    name       TEXT NOT NULL,
    query      TEXT NOT NULL,
    created_at TEXT NOT NULL,
    UNIQUE(project_id, name)
);
"#;

/// v9 — distinguish a manually blocked task from one the blocker recompute
/// put there. Existing `blocked` rows are marked manual so the first recompute
/// does not silently unblock them.
const V9: &str = r#"
ALTER TABLE tasks ADD COLUMN blocked_manual INTEGER NOT NULL DEFAULT 0;
UPDATE tasks SET blocked_manual = 1 WHERE status = 'blocked';
"#;

/// v10 — make `idx_tasks_defer` partial on live rows so `ready`'s
/// `defer_until <= :now` branch can use it (the old predicate only said
/// `defer_until IS NOT NULL`, which the query cannot imply).
const V10: &str = r#"
DROP INDEX IF EXISTS idx_tasks_defer;
CREATE INDEX IF NOT EXISTS idx_tasks_defer ON tasks(project_id, defer_until)
    WHERE defer_until IS NOT NULL AND deleted_at IS NULL;
"#;

/// v11 — record a `force` start: when, why, and the reasons it overrode.
/// `forced_active` is derived, never stored.
const V11: &str = r#"
ALTER TABLE tasks ADD COLUMN forced_at TEXT;
ALTER TABLE tasks ADD COLUMN forced_reason TEXT;
ALTER TABLE tasks ADD COLUMN forced_why TEXT;
"#;

/// A single migration step.
pub enum Migration {
    /// One or more `;`-separated statements, run in a transaction.
    Sql(&'static str),
    /// Rust code for changes SQL can't express (e.g. adding a `CHECK`).
    Rebuild(fn(&Connection) -> Result<()>),
}

/// Ordered list of migrations, applied when `user_version` is smaller.
pub const MIGRATIONS: &[(u32, Migration)] = &[
    (1, Migration::Sql(V1)),
    (2, Migration::Sql(V2)),
    (3, Migration::Sql(V3)),
    (4, Migration::Sql(V4)),
    (5, Migration::Rebuild(migrate_v5)),
    (6, Migration::Sql(V6)),
    (7, Migration::Sql(V7)),
    (8, Migration::Rebuild(migrate_v8)),
    (9, Migration::Sql(V9)),
    (10, Migration::Sql(V10)),
    (11, Migration::Sql(V11)),
];

/// Zero-pad every `.`-separated segment of *id* to six digits.
///
/// `"1"` -> `"000001"`, `"1.12"` -> `"000001.000012"`, so lexical ordering
/// matches numeric ordering across segments.
pub fn id_sort_key(id: &str) -> String {
    id.split('.')
        .map(|segment| format!("{segment:0>6}"))
        .collect::<Vec<_>>()
        .join(".")
}

/// Apply every pending migration, aborting first if `inject` matches a version
/// about to run (used to test failure recovery).
pub fn apply_pending(conn: &Connection, inject: Option<u32>) -> Result<()> {
    let current = user_version(conn)?;
    for (version, migration) in MIGRATIONS {
        if *version > current {
            if inject == Some(*version) {
                bail!("injected migration failure at v{version}");
            }
            match migration {
                Migration::Sql(sql) => apply_sql(conn, sql)?,
                Migration::Rebuild(func) => func(conn)?,
            }
            conn.pragma_update(None, "user_version", *version as i64)?;
        }
    }
    Ok(())
}

/// Apply migrations up to `target` (test helper for building versioned databases).
pub fn apply_upto(conn: &Connection, target: u32) -> Result<()> {
    for (version, migration) in MIGRATIONS {
        if *version <= target {
            match migration {
                Migration::Sql(sql) => apply_sql(conn, sql)?,
                Migration::Rebuild(func) => func(conn)?,
            }
            conn.pragma_update(None, "user_version", *version as i64)?;
        }
    }
    Ok(())
}

/// Apply pending migrations, creating the schema from scratch when needed.
pub fn migrate(conn: &Connection) -> Result<()> {
    let current = user_version(conn)?;
    if current > SCHEMA_VERSION {
        bail!("db is newer than binary (db={current}, bin={SCHEMA_VERSION})");
    }
    apply_pending(conn, None)
}

/// Read the stored schema version (`0` for a brand-new or legacy database).
pub fn user_version(conn: &Connection) -> Result<u32> {
    let raw: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    Ok(raw.max(0) as u32)
}

/// Fill `id_sort` for any rows that predate the column (idempotent safety net).
pub fn backfill_id_sort(conn: &Connection) -> Result<()> {
    let rows: Vec<(i64, String)> = {
        let mut stmt = conn.prepare("SELECT project_id, id FROM tasks WHERE id_sort = ''")?;
        let collected = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        collected
    };
    for (project_id, id) in rows {
        conn.execute(
            "UPDATE tasks SET id_sort = ?1 WHERE project_id = ?2 AND id = ?3",
            params![id_sort_key(&id), project_id, id],
        )?;
    }
    Ok(())
}

fn apply_sql(conn: &Connection, sql: &str) -> Result<()> {
    conn.execute_batch("BEGIN IMMEDIATE")?;
    let result = (|| -> Result<()> {
        for statement in sql.split(';') {
            let statement = statement.trim();
            if statement.is_empty() {
                continue;
            }
            if let Err(err) = conn.execute_batch(statement) {
                // A legacy database may already contain a column a migration is
                // trying to add; that is benign.
                if err.to_string().contains("duplicate column name") {
                    continue;
                }
                return Err(err.into());
            }
        }
        Ok(())
    })();
    finish_tx(conn, result)
}

fn finish_tx(conn: &Connection, result: Result<()>) -> Result<()> {
    match result {
        Ok(()) => {
            conn.execute_batch("COMMIT")?;
            Ok(())
        }
        Err(err) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(err)
        }
    }
}

/// v5 — rebuilt `tasks` with a `CHECK (id_sort <> '')` and merge-restore columns.
///
/// SQLite cannot `ALTER`-add a `CHECK`, so the table is rebuilt. `id_sort` is
/// computed in Rust for existing rows, and two columns let `unmerge` restore a
/// task's original parent and sort key.
fn migrate_v5(conn: &Connection) -> Result<()> {
    // PRAGMA foreign_keys is a no-op inside a transaction; set it first.
    conn.pragma_update(None, "foreign_keys", "OFF")?;
    conn.execute_batch("BEGIN IMMEDIATE")?;

    let result = (|| -> Result<()> {
        conn.execute_batch(
            r#"
            CREATE TABLE tasks_new (
                project_id   INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                id           TEXT    NOT NULL,
                id_sort      TEXT    NOT NULL CHECK (id_sort <> ''),
                parent_id    TEXT,
                title        TEXT    NOT NULL,
                description  TEXT,
                status       TEXT    NOT NULL DEFAULT 'todo',
                priority     TEXT    NOT NULL DEFAULT 'medium',
                due          TEXT,
                assignee     TEXT,
                position     INTEGER NOT NULL DEFAULT 0,
                created_at   TEXT    NOT NULL,
                updated_at   TEXT    NOT NULL,
                completed_at TEXT,
                version      INTEGER NOT NULL DEFAULT 1,
                deleted_at   TEXT,
                merged_into        TEXT,
                merged_from_status TEXT,
                merged_from_parent TEXT,
                merged_from_sort   TEXT,
                archived_reason    TEXT,
                PRIMARY KEY (project_id, id),
                FOREIGN KEY (project_id, parent_id) REFERENCES tasks(project_id, id) ON DELETE CASCADE
            );
            "#,
        )?;

        let rows: Vec<TaskRowV4> = {
            let mut stmt = conn.prepare(
                "SELECT project_id, id, parent_id, title, description, status, priority, due,
                        assignee, position, created_at, updated_at, completed_at, version,
                        deleted_at, merged_into, merged_from_status, archived_reason
                   FROM tasks",
            )?;
            let collected = stmt
                .query_map([], |row| {
                    Ok(TaskRowV4 {
                        project_id: row.get(0)?,
                        id: row.get(1)?,
                        parent_id: row.get(2)?,
                        title: row.get(3)?,
                        description: row.get(4)?,
                        status: row.get(5)?,
                        priority: row.get(6)?,
                        due: row.get(7)?,
                        assignee: row.get(8)?,
                        position: row.get(9)?,
                        created_at: row.get(10)?,
                        updated_at: row.get(11)?,
                        completed_at: row.get(12)?,
                        version: row.get(13)?,
                        deleted_at: row.get(14)?,
                        merged_into: row.get(15)?,
                        merged_from_status: row.get(16)?,
                        archived_reason: row.get(17)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            collected
        };

        for row in rows {
            conn.execute(
                "INSERT INTO tasks_new
                    (project_id, id, id_sort, parent_id, title, description, status, priority, due,
                     assignee, position, created_at, updated_at, completed_at, version, deleted_at,
                     merged_into, merged_from_status, merged_from_parent, merged_from_sort,
                     archived_reason)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                         ?17, ?18, NULL, NULL, ?19)",
                params![
                    row.project_id,
                    row.id,
                    id_sort_key(&row.id),
                    row.parent_id,
                    row.title,
                    row.description,
                    row.status,
                    row.priority,
                    row.due,
                    row.assignee,
                    row.position,
                    row.created_at,
                    row.updated_at,
                    row.completed_at,
                    row.version,
                    row.deleted_at,
                    row.merged_into,
                    row.merged_from_status,
                    row.archived_reason,
                ],
            )?;
        }

        conn.execute_batch(
            r#"
            DROP TABLE tasks;
            ALTER TABLE tasks_new RENAME TO tasks;
            CREATE INDEX IF NOT EXISTS idx_tasks_project_status ON tasks(project_id, status);
            CREATE INDEX IF NOT EXISTS idx_tasks_parent ON tasks(project_id, parent_id);
            CREATE INDEX IF NOT EXISTS idx_tasks_deleted ON tasks(project_id, deleted_at);
            CREATE INDEX IF NOT EXISTS idx_tasks_id_sort ON tasks(project_id, id_sort);
            "#,
        )?;

        let violations: i64 =
            conn.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| {
                r.get(0)
            })?;
        if violations > 0 {
            bail!("foreign key violations after v5 rebuild: {violations}");
        }
        Ok(())
    })();

    let outcome = finish_tx(conn, result);
    conn.pragma_update(None, "foreign_keys", "ON")?;
    outcome
}

/// v8 — relations model: `superseded_by` / `defer_until` columns, a
/// `CHECK` that allows `archived_reason = 'superseded'`, the symmetric
/// `task_relations` table, and a partial index for `ready`'s `defer_until`.
///
/// Like v5 this is a 12-step table rebuild (SQLite cannot `ALTER` a `CHECK`).
/// Every existing column, `NOT NULL`, `DEFAULT`, index and FK is recreated; the
/// only additions are the two columns, the `archived_reason` `CHECK`, and the
/// new indexes/table.
fn migrate_v8(conn: &Connection) -> Result<()> {
    conn.pragma_update(None, "foreign_keys", "OFF")?;
    conn.execute_batch("BEGIN IMMEDIATE")?;

    let result = (|| -> Result<()> {
        conn.execute_batch(
            r#"
            CREATE TABLE tasks_new (
                project_id   INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                id           TEXT    NOT NULL,
                id_sort      TEXT    NOT NULL CHECK (id_sort <> ''),
                parent_id    TEXT,
                title        TEXT    NOT NULL,
                description  TEXT,
                status       TEXT    NOT NULL DEFAULT 'todo',
                priority     TEXT    NOT NULL DEFAULT 'medium',
                due          TEXT,
                assignee     TEXT,
                position     INTEGER NOT NULL DEFAULT 0,
                created_at   TEXT    NOT NULL,
                updated_at   TEXT    NOT NULL,
                completed_at TEXT,
                version      INTEGER NOT NULL DEFAULT 1,
                deleted_at   TEXT,
                merged_into        TEXT,
                merged_from_status TEXT,
                merged_from_parent TEXT,
                merged_from_sort   TEXT,
                archived_reason    TEXT,
                superseded_by      TEXT,
                defer_until        TEXT,
                PRIMARY KEY (project_id, id),
                FOREIGN KEY (project_id, parent_id) REFERENCES tasks(project_id, id) ON DELETE CASCADE,
                CHECK (archived_reason IS NULL OR archived_reason IN ('manual', 'auto', 'source_removed', 'superseded'))
            );
            "#,
        )?;

        conn.execute_batch(
            r#"
            INSERT INTO tasks_new
                (project_id, id, id_sort, parent_id, title, description, status, priority, due,
                 assignee, position, created_at, updated_at, completed_at, version, deleted_at,
                 merged_into, merged_from_status, merged_from_parent, merged_from_sort, archived_reason)
            SELECT project_id, id, id_sort, parent_id, title, description, status, priority, due,
                   assignee, position, created_at, updated_at, completed_at, version, deleted_at,
                   merged_into, merged_from_status, merged_from_parent, merged_from_sort, archived_reason
              FROM tasks;
            "#,
        )?;

        conn.execute_batch(
            r#"
            DROP TABLE tasks;
            ALTER TABLE tasks_new RENAME TO tasks;

            CREATE INDEX IF NOT EXISTS idx_tasks_project_status ON tasks(project_id, status);
            CREATE INDEX IF NOT EXISTS idx_tasks_parent ON tasks(project_id, parent_id);
            CREATE INDEX IF NOT EXISTS idx_tasks_deleted ON tasks(project_id, deleted_at);
            CREATE INDEX IF NOT EXISTS idx_tasks_id_sort ON tasks(project_id, id_sort);
            -- `ready` filters on defer_until every call.
            CREATE INDEX IF NOT EXISTS idx_tasks_defer ON tasks(project_id, defer_until)
                WHERE defer_until IS NOT NULL;
            CREATE INDEX IF NOT EXISTS idx_tasks_superseded ON tasks(project_id, superseded_by);

            DROP TABLE IF EXISTS task_relations;
            CREATE TABLE task_relations (
                project_id         INTEGER NOT NULL,
                task_id            TEXT    NOT NULL,
                related_project_id INTEGER NOT NULL,
                related_id         TEXT    NOT NULL,
                PRIMARY KEY (project_id, task_id, related_project_id, related_id),
                FOREIGN KEY (project_id, task_id)
                    REFERENCES tasks(project_id, id) ON DELETE CASCADE,
                FOREIGN KEY (related_project_id, related_id)
                    REFERENCES tasks(project_id, id) ON DELETE CASCADE
            );
            CREATE INDEX IF NOT EXISTS idx_relations_related
                ON task_relations(related_project_id, related_id);
            "#,
        )?;

        let violations: i64 =
            conn.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| {
                r.get(0)
            })?;
        if violations > 0 {
            bail!("foreign key violations after v8 rebuild: {violations}");
        }
        Ok(())
    })();

    let outcome = finish_tx(conn, result);
    conn.pragma_update(None, "foreign_keys", "ON")?;
    outcome
}

struct TaskRowV4 {
    project_id: i64,
    id: String,
    parent_id: Option<String>,
    title: String,
    description: Option<String>,
    status: String,
    priority: String,
    due: Option<String>,
    assignee: Option<String>,
    position: i64,
    created_at: String,
    updated_at: String,
    completed_at: Option<String>,
    version: i64,
    deleted_at: Option<String>,
    merged_into: Option<String>,
    merged_from_status: Option<String>,
    archived_reason: Option<String>,
}
