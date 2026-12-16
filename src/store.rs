// SPDX-License-Identifier: MIT OR Apache-2.0
//! All task read/write operations, backed by a shared SQLite connection.
//!
//! Writes run inside `BEGIN IMMEDIATE` transactions so that read-modify-write
//! sequences are atomic, and every task carries a `version` column for
//! optimistic locking. Deletion is soft (`deleted_at`) so it can be undone.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use anyhow::{anyhow, bail, Result};
use chrono::{Duration, SecondsFormat, Utc};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

use crate::coded::coded;
pub use crate::models::Task;
use crate::models::{now_iso, Note, Priority, Status, OPEN_STATUSES};
use crate::similarity::{SimConfig, SimInput};

/// A full scan rewrites `last_seen` only when it is older than this, to avoid
/// pointless writes on every `sync --full --apply`.
const LAST_SEEN_REFRESH_SECS: i64 = 3_600;

/// Column list shared by every `SELECT` that feeds [`row_to_task`]. Keep the
/// order in sync with that function.
const COLUMNS: &str = "id, title, description, status, priority, due, assignee, parent_id, \
                       position, created_at, updated_at, completed_at, version, deleted_at, \
                       id_sort, merged_into, merged_from_status, merged_from_parent, \
                       merged_from_sort, archived_reason, defer_until";

/// A project row plus its task counts.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ProjectRow {
    pub id: i64,
    pub root: String,
    pub name: String,
    pub created_at: String,
    pub updated_at: String,
    pub open_count: i64,
    pub total_count: i64,
}

/// Fields that may be changed by [`Store::update_task`].
#[derive(Default)]
pub struct TaskUpdate {
    pub title: Option<String>,
    pub description: Option<String>,
    pub status: Option<String>,
    pub priority: Option<String>,
    pub due: Option<String>,
    pub assignee: Option<String>,
    pub add_tags: Vec<String>,
    pub remove_tags: Vec<String>,
    pub set_tags: Option<Vec<String>>,
    pub position: Option<i64>,
    pub blockers_add: Vec<String>,
    pub blockers_remove: Vec<String>,
    /// Symmetric informational links (`relates`).
    pub relates_add: Vec<String>,
    pub relates_remove: Vec<String>,
    /// Archive this target as superseded by the task.
    pub supersedes: Option<String>,
    /// Three-state defer: `None` = leave, `Some(None)` = clear,
    /// `Some(Some(ts))` = set (validated UTC `YYYY-MM-DDTHH:MM:SSZ`).
    pub defer_until: Option<Option<String>>,
    /// Three-state parent: `None` = leave, `Some(None)` = detach,
    /// `Some(Some(id))` = re-parent (same project, no cycle). Re-parenting does
    /// not renumber the id (same as `merge_apply`).
    pub parent_id: Option<Option<String>>,
    /// Append a note in the same transaction as the update.
    pub note: Option<String>,
}

/// Minimal task state for a mutation response.
#[derive(Debug, Clone)]
pub struct TaskState {
    pub id: String,
    pub status: String,
    pub version: i64,
    pub deleted_at: Option<String>,
}

/// Result of an [`Store::update_task`] call.
#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
pub enum UpdateOutcome {
    Updated(Task),
    NotFound,
    /// The caller's `expected_version` did not match; retry after re-reading.
    Conflict {
        current_version: i64,
    },
}

/// Result of an [`Store::start_task`] call.
#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
pub enum StartOutcome {
    Started(Task),
    NotFound,
    /// The task is already in progress.
    AlreadyInProgress,
    /// The task is not ready; `why` lists the reasons (B7-1).
    NotReady {
        why: Vec<WhyReason>,
    },
    /// A force start needs a non-empty reason.
    ForceReasonRequired,
    /// Force was requested on a terminal task (`done` / `archived` / `merged`).
    ForceOnTerminal {
        status: String,
    },
    /// The optimistic lock (`expected_version`) did not match.
    VersionConflict {
        expected: i64,
        actual: i64,
    },
}

/// Read-only verdict for a `start_task` request (the dry-run/plan input).
#[derive(Debug)]
pub enum StartCheck {
    Ready {
        from_status: String,
        /// The reasons the force is overriding (empty when not forced).
        why: Vec<WhyReason>,
    },
    NotFound,
    AlreadyInProgress,
    NotReady {
        why: Vec<WhyReason>,
    },
    ForceReasonRequired,
    ForceOnTerminal {
        status: String,
    },
    VersionConflict {
        expected: i64,
        actual: i64,
    },
}

/// Result of an [`Store::complete_task_versioned`] call.
#[derive(Debug)]
pub enum CompleteOutcome {
    Completed {
        affected: usize,
    },
    VersionConflict {
        task_id: String,
        expected: i64,
        actual: i64,
    },
    NotFound {
        task_id: String,
    },
}

/// Aggregated counts returned by [`Store::stats`].
#[derive(Debug, Clone, serde::Serialize)]
pub struct Stats {
    pub total: i64,
    pub open: i64,
    pub done: i64,
    pub archived: i64,
    pub deleted: i64,
    pub by_status: std::collections::BTreeMap<String, i64>,
    pub open_by_priority: std::collections::BTreeMap<String, i64>,
    pub tags: Vec<(String, i64)>,
}

/// High-level task store. Cheaply cloneable; the connection is shared.
#[derive(Clone)]
pub struct Store {
    conn: Arc<Mutex<Connection>>,
    /// When false, per-operation activity logging is suppressed (used by
    /// `sync`/`import`, which emit a single summary row instead).
    logging: Arc<std::sync::atomic::AtomicBool>,
    /// Warnings raised by mutations since the last drain (e.g. a truncated
    /// recompute). The CLI/MCP layers append them to the user-visible result.
    warnings: Arc<Mutex<Vec<String>>>,
}

impl Store {
    pub fn new(conn: Connection) -> Self {
        let store = Self {
            conn: Arc::new(Mutex::new(conn)),
            logging: Arc::new(std::sync::atomic::AtomicBool::new(true)),
            warnings: Arc::new(Mutex::new(Vec::new())),
        };
        // Thin the activity log once at startup, if it has grown large.
        if let Ok(conn) = store.conn.lock() {
            let _ = maybe_thin_activity(&conn);
        }
        store
    }

    /// Warnings raised since the last drain (the CLI/MCP layer appends them to
    /// the user-visible result). Draining clears the buffer.
    pub fn take_warnings(&self) -> Vec<String> {
        match self.warnings.lock() {
            Ok(mut warnings) => std::mem::take(&mut *warnings),
            Err(_) => Vec::new(),
        }
    }

    fn warn(&self, message: String) {
        if let Ok(mut warnings) = self.warnings.lock() {
            if !warnings.iter().any(|w| w == &message) {
                warnings.push(message);
            }
        }
    }

    fn note_recompute(&self, outcome: &Recompute) {
        if outcome.truncated {
            self.warn(crate::closure::truncated_warning(outcome.evaluated));
        }
    }

    /// The database's `PRAGMA user_version` (the schema version on disk).
    pub fn schema_version(&self) -> u32 {
        let conn = self.lock();
        crate::migrations::user_version(&conn).unwrap_or(0)
    }

    /// Enable or disable per-operation activity logging.
    pub fn set_logging(&self, on: bool) {
        self.logging.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    fn logging_on(&self) -> bool {
        self.logging.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        // Recover from a poisoned lock: a panic while holding it must not
        // take the server down permanently.
        self.conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Log one activity row (no-op when logging is suppressed).
    #[allow(clippy::too_many_arguments)]
    fn log(
        &self,
        conn: &Connection,
        project_id: i64,
        task_id: Option<&str>,
        action: &str,
        field: Option<&str>,
        old_value: Option<&str>,
        new_value: Option<&str>,
    ) -> Result<()> {
        if !self.logging_on() {
            return Ok(());
        }
        log_activity(
            conn,
            project_id,
            task_id,
            action,
            field,
            old_value,
            new_value,
            &now_iso(),
        )?;
        maybe_thin_activity(conn)?;
        Ok(())
    }

    /// Log a summary row unconditionally (used by `sync`/`import`).
    pub fn log_event(
        &self,
        project_id: i64,
        task_id: Option<&str>,
        action: &str,
        new_value: Option<&str>,
    ) -> Result<()> {
        let conn = self.lock();
        log_activity(
            &conn,
            project_id,
            task_id,
            action,
            None,
            None,
            new_value,
            &now_iso(),
        )?;
        maybe_thin_activity(&conn)?;
        Ok(())
    }

    // ---------------------------------------------------------------- //
    // projects
    // ---------------------------------------------------------------- //
    /// Return the project id for *root*, creating the row on first use.
    pub fn ensure_project(&self, root: &str, name: Option<&str>) -> Result<i64> {
        let conn = self.lock();
        let ts = now_iso();
        let name = name
            .map(|s| s.to_string())
            .unwrap_or_else(|| default_project_name(root));
        // `INSERT OR IGNORE` + `SELECT` is race-safe: two processes inserting
        // the same root cannot both succeed, and the loser reads the winner's
        // row instead of failing with `UNIQUE constraint failed: projects.root`.
        conn.execute(
            "INSERT OR IGNORE INTO projects(root, name, created_at, updated_at) VALUES(?1, ?2, ?3, ?4)",
            params![root, name, ts, ts],
        )?;
        let id = conn.query_row("SELECT id FROM projects WHERE root = ?1", [root], |r| {
            r.get::<_, i64>(0)
        })?;
        Ok(id)
    }

    /// Look up an already-registered project id without creating a row (for
    /// read-only previews).
    pub fn find_project_id(&self, root: &str) -> Result<Option<i64>> {
        let conn = self.lock();
        Ok(conn
            .query_row("SELECT id FROM projects WHERE root = ?1", [root], |r| {
                r.get(0)
            })
            .optional()?)
    }

    pub fn list_projects(&self) -> Result<Vec<ProjectRow>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT p.id, p.root, p.name, p.created_at, p.updated_at,
                    (SELECT COUNT(*) FROM tasks t
                      WHERE t.project_id = p.id AND t.deleted_at IS NULL
                        AND t.status NOT IN ('done','archived')) AS open_count,
                    (SELECT COUNT(*) FROM tasks t
                      WHERE t.project_id = p.id AND t.deleted_at IS NULL) AS total_count
               FROM projects p
              ORDER BY p.updated_at DESC",
        )?;
        let rows = stmt
            .query_map([], |row| {
                Ok(ProjectRow {
                    id: row.get(0)?,
                    root: row.get(1)?,
                    name: row.get(2)?,
                    created_at: row.get(3)?,
                    updated_at: row.get(4)?,
                    open_count: row.get(5)?,
                    total_count: row.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    // ---------------------------------------------------------------- //
    // creation
    // ---------------------------------------------------------------- //
    #[allow(clippy::too_many_arguments)]
    pub fn add_task(
        &self,
        project_id: i64,
        title: &str,
        description: Option<&str>,
        status: Option<&str>,
        priority: Option<&str>,
        due: Option<&str>,
        assignee: Option<&str>,
        tags: &[String],
        parent_id: Option<&str>,
        note: Option<&str>,
        source: Option<(&str, i64, &str, &str)>,
    ) -> Result<Task> {
        self.add_task_with_blockers(
            project_id,
            title,
            description,
            status,
            priority,
            due,
            assignee,
            tags,
            parent_id,
            note,
            source,
            &[],
        )
    }

    /// Read-only validation of the inputs shared by `add_task` / `add_subtask`:
    /// the parent (if any) must exist in this project and be live, and every
    /// blocker must exist in this project and be live. The write path repeats
    /// the checks inside its transaction; the dry run calls this so the
    /// preview cannot succeed where the write would fail.
    pub fn validate_add_inputs(
        &self,
        project_id: i64,
        parent_id: Option<&str>,
        blocks: &[String],
    ) -> Result<()> {
        let conn = self.lock();
        if let Some(parent) = parent_id {
            ensure_parent_for_new(&conn, project_id, parent)?;
        }
        let predicted = match parent_id {
            Some(parent) => next_child_id(&conn, project_id, parent)?,
            None => next_top_id(&conn, project_id)?,
        };
        for blocker in blocks {
            let blocker = clean_ref(blocker);
            if blocker == predicted {
                return Err(coded("VALIDATION", "cannot block the task being created"));
            }
            ensure_blocker_live(&conn, project_id, &blocker)?;
        }
        Ok(())
    }

    /// Like `add_task`, but declares initial `blocks` in the same transaction.
    ///
    /// The new task's id is only known after the insert, so a `blocks` entry
    /// that names the task being created is rejected (`cannot block the task
    /// being created`) rather than silently self-blocking.
    #[allow(clippy::too_many_arguments)]
    pub fn add_task_with_blockers(
        &self,
        project_id: i64,
        title: &str,
        description: Option<&str>,
        status: Option<&str>,
        priority: Option<&str>,
        due: Option<&str>,
        assignee: Option<&str>,
        tags: &[String],
        parent_id: Option<&str>,
        note: Option<&str>,
        source: Option<(&str, i64, &str, &str)>,
        blocks: &[String],
    ) -> Result<Task> {
        let title = title.trim();
        if title.is_empty() {
            return Err(anyhow!("title must not be empty"));
        }
        let parsed_status = match status {
            Some(value) => Status::parse(value).map_err(|e| anyhow!(e))?,
            None => Status::Todo,
        };
        let parsed_priority = match priority {
            Some(value) => Priority::parse(value).map_err(|e| anyhow!(e))?,
            None => Priority::Medium,
        };

        let mut guard = self.lock();
        let tx = guard.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(parent) = parent_id {
            ensure_parent_for_new(&tx, project_id, parent)?;
        }

        let task_id = match parent_id {
            Some(parent) => next_child_id(&tx, project_id, parent)?,
            None => next_top_id(&tx, project_id)?,
        };
        let ts = now_iso();
        let position = next_position(&tx, project_id, parent_id)?;
        let completed_at = parsed_status.is_done().then(|| ts.clone());

        tx.execute(
            "INSERT INTO tasks(project_id, id, id_sort, parent_id, title, description, status, priority,
                               due, assignee, position, created_at, updated_at, completed_at,
                               blocked_manual)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            params![
                project_id,
                task_id,
                crate::migrations::id_sort_key(&task_id),
                parent_id,
                title,
                description,
                parsed_status.as_str(),
                parsed_priority.as_str(),
                due,
                assignee,
                position,
                ts,
                ts,
                completed_at,
                i64::from(parsed_status == Status::Blocked),
            ],
        )?;
        write_tags(&tx, project_id, &task_id, tags)?;
        insert_alias(&tx, project_id, &task_id, title)?;
        if let Some(body) = note {
            tx.execute(
                "INSERT INTO notes(project_id, task_id, body, created_at) VALUES(?1, ?2, ?3, ?4)",
                params![project_id, task_id, body, ts],
            )?;
        }
        if let Some((path, line, kind, raw_text)) = source {
            let hash = comment_hash(path, raw_text);
            tx.execute(
                "INSERT OR IGNORE INTO task_sources
                     (project_id, task_id, file, line, kind, hash, last_seen)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![project_id, task_id, path, line, kind, hash, ts],
            )?;
        }
        for blocker in blocks {
            let blocker = clean_ref(blocker);
            if blocker == task_id {
                return Err(coded("VALIDATION", "cannot block the task being created"));
            }
            add_blocker(&tx, project_id, &task_id, &blocker)?;
            log_relation(&tx, project_id, &task_id, "blockers_add", &blocker)?;
        }
        // A new task may already be blocked by a blocker or by an ancestor's
        // manual block; evaluate it once (it has no descendants yet).
        let outcome = recompute_seeds(
            &tx,
            project_id,
            std::slice::from_ref(&task_id),
            self.logging_on(),
            &ts,
        )?;
        self.note_recompute(&outcome);
        self.log(
            &tx,
            project_id,
            Some(&task_id),
            "add",
            None,
            None,
            Some(title),
        )?;
        touch_project(&tx, project_id, &ts)?;
        tx.commit()?;
        drop(guard);

        self.get_task(project_id, &task_id)?
            .ok_or_else(|| anyhow!("task vanished after insert"))
    }

    // ---------------------------------------------------------------- //
    // reads
    // ---------------------------------------------------------------- //
    pub fn get_task(&self, project_id: i64, task_id: &str) -> Result<Option<Task>> {
        let conn = self.lock();
        let base = conn
            .query_row(
                &format!("SELECT {COLUMNS} FROM tasks WHERE project_id = ?1 AND id = ?2"),
                params![project_id, task_id],
                row_to_task,
            )
            .optional()?;
        match base {
            Some(mut task) => {
                task.tags = fetch_tags(&conn, project_id, &task.id)?;
                task.notes = fetch_notes(&conn, project_id, &task.id)?;
                Ok(Some(task))
            }
            None => Ok(None),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn list_tasks(
        &self,
        project_id: i64,
        statuses: Option<&[String]>,
        tag: Option<&str>,
        include_done: bool,
        parent_id: Option<&str>,
        include_deleted: bool,
    ) -> Result<Vec<Task>> {
        let effective = normalise_statuses(statuses, include_done);
        let conn = self.lock();

        let mut sql = format!("SELECT {COLUMNS} FROM tasks WHERE project_id = ?1");
        let mut args: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(project_id)];
        if !include_deleted {
            sql.push_str(" AND deleted_at IS NULL");
        }
        if let Some(statuses) = &effective {
            let placeholders = (0..statuses.len())
                .map(|i| format!("?{}", i + 2))
                .collect::<Vec<_>>()
                .join(",");
            sql.push_str(&format!(" AND status IN ({placeholders})"));
            for status in statuses {
                args.push(Box::new(status.clone()));
            }
        }
        if let Some(tag) = tag {
            sql.push_str(&format!(
                " AND id IN (SELECT task_id FROM tags WHERE project_id = ?1 AND tag = ?{})",
                args.len() + 1
            ));
            args.push(Box::new(tag.to_string()));
        }
        sql.push_str(" ORDER BY position, id_sort");

        let mut stmt = conn.prepare(&sql)?;
        let param_refs: Vec<&dyn rusqlite::ToSql> = args.iter().map(|b| b.as_ref()).collect();
        let mut tasks = stmt
            .query_map(param_refs.as_slice(), row_to_task)?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        for task in tasks.iter_mut() {
            task.tags = fetch_tags(&conn, project_id, &task.id)?;
            task.notes = fetch_notes(&conn, project_id, &task.id)?;
        }

        Ok(build_tree(tasks, parent_id))
    }

    /// Count every row in `tasks` for the project, including subtasks,
    /// soft-deleted rows and merged rows. This is exactly the set that
    /// `apply_import(replace = true)` deletes.
    pub fn task_row_count(&self, project_id: i64) -> Result<usize> {
        let conn = self.lock();
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM tasks WHERE project_id = ?1",
            [project_id],
            |r| r.get(0),
        )?;
        Ok(count.max(0) as usize)
    }

    pub fn get_active_tasks(&self, project_id: i64) -> Result<Vec<Task>> {
        let open: Vec<String> = OPEN_STATUSES.iter().map(|s| s.to_string()).collect();
        let tree = self.list_tasks(project_id, Some(&open), None, false, None, false)?;
        let mut flat = flatten(tree);
        flat.sort_by(|a, b| {
            let pa = Priority::parse(&a.priority).map(|p| p.rank()).unwrap_or(9);
            let pb = Priority::parse(&b.priority).map(|p| p.rank()).unwrap_or(9);
            pa.cmp(&pb)
                .then_with(|| {
                    a.due
                        .clone()
                        .unwrap_or_else(|| "9999".into())
                        .cmp(&b.due.clone().unwrap_or_else(|| "9999".into()))
                })
                .then_with(|| a.id_sort.cmp(&b.id_sort))
        });
        Ok(flat)
    }

    // ---------------------------------------------------------------- //
    // mutations
    // ---------------------------------------------------------------- //
    /// Apply *update* to a task.
    ///
    /// When `expected_version` is `Some`, the write only succeeds if the task's
    /// current version matches; otherwise [`UpdateOutcome::Conflict`] is
    /// returned so the caller can re-read and retry.
    pub fn update_task(
        &self,
        project_id: i64,
        task_id: &str,
        update: TaskUpdate,
        expected_version: Option<i64>,
    ) -> Result<UpdateOutcome> {
        self.update_task_inner(project_id, task_id, update, expected_version, None)
    }

    /// Plan-driven update: apply the closure resolved at plan time.
    pub(crate) fn update_task_with_closure(
        &self,
        project_id: i64,
        task_id: &str,
        update: TaskUpdate,
        expected_version: Option<i64>,
        closure: &crate::closure::Closure,
    ) -> Result<UpdateOutcome> {
        self.update_task_inner(project_id, task_id, update, expected_version, Some(closure))
    }

    fn update_task_inner(
        &self,
        project_id: i64,
        task_id: &str,
        update: TaskUpdate,
        expected_version: Option<i64>,
        closure: Option<&crate::closure::Closure>,
    ) -> Result<UpdateOutcome> {
        let mut guard = self.lock();
        let tx = guard.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let current_version: Option<i64> = tx
            .query_row(
                "SELECT version FROM tasks WHERE project_id = ?1 AND id = ?2",
                params![project_id, task_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(current_version) = current_version else {
            return Ok(UpdateOutcome::NotFound);
        };
        if let Some(expected) = expected_version {
            if expected != current_version {
                return Ok(UpdateOutcome::Conflict { current_version });
            }
        }

        let ts = now_iso();
        let mut sets: Vec<String> = vec!["updated_at = ?1".into(), "version = version + 1".into()];
        let mut args: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(ts.clone())];

        if let Some(title) = &update.title {
            let title = title.trim();
            if title.is_empty() {
                return Err(anyhow!("title must not be empty"));
            }
            sets.push(format!("title = ?{}", args.len() + 1));
            args.push(Box::new(title.to_string()));
        }
        if let Some(description) = &update.description {
            sets.push(format!("description = ?{}", args.len() + 1));
            args.push(Box::new(opt_text(description)));
        }
        if let Some(priority) = &update.priority {
            let parsed = Priority::parse(priority).map_err(|e| anyhow!(e))?;
            sets.push(format!("priority = ?{}", args.len() + 1));
            args.push(Box::new(parsed.as_str().to_string()));
        }
        if let Some(due) = &update.due {
            sets.push(format!("due = ?{}", args.len() + 1));
            args.push(Box::new(opt_text(due)));
        }
        if let Some(assignee) = &update.assignee {
            sets.push(format!("assignee = ?{}", args.len() + 1));
            args.push(Box::new(opt_text(assignee)));
        }
        if let Some(position) = update.position {
            sets.push(format!("position = ?{}", args.len() + 1));
            args.push(Box::new(position));
        }
        if let Some(defer) = &update.defer_until {
            match defer {
                Some(value) => {
                    let value = crate::models::parse_defer_until(value)
                        .map_err(|e| coded("INVALID_TIMESTAMP", e))?;
                    sets.push(format!("defer_until = ?{}", args.len() + 1));
                    args.push(Box::new(value));
                }
                None => sets.push("defer_until = NULL".into()),
            }
        }
        if let Some(parent) = &update.parent_id {
            match parent {
                Some(value) => {
                    let value = clean_ref(value);
                    ensure_parentable(&tx, project_id, task_id, &value)?;
                    sets.push(format!("parent_id = ?{}", args.len() + 1));
                    args.push(Box::new(value));
                }
                None => sets.push("parent_id = NULL".into()),
            }
        }
        if let Some(status) = &update.status {
            let parsed = Status::parse(status).map_err(|e| anyhow!(e))?;
            sets.push(format!("status = ?{}", args.len() + 1));
            args.push(Box::new(parsed.as_str().to_string()));
            // Record the transition so `show` can report `in_progress_since`.
            self.log(
                &tx,
                project_id,
                Some(task_id),
                "status",
                None,
                None,
                Some(parsed.as_str()),
            )?;
            match parsed {
                Status::Blocked => sets.push("blocked_manual = 1".into()),
                Status::Todo => sets.push("blocked_manual = 0".into()),
                _ => {}
            }
            if parsed.is_done() {
                sets.push(format!(
                    "completed_at = COALESCE(completed_at, ?{})",
                    args.len() + 1
                ));
                args.push(Box::new(ts.clone()));
            } else {
                sets.push("completed_at = NULL".into());
            }
        }

        let set_clause = sets.join(", ");
        let project_idx = args.len() + 1;
        let id_idx = args.len() + 2;
        let version_idx = args.len() + 3;
        args.push(Box::new(project_id));
        args.push(Box::new(task_id.to_string()));
        args.push(Box::new(current_version));
        let param_refs: Vec<&dyn rusqlite::ToSql> = args.iter().map(|b| b.as_ref()).collect();
        tx.execute(
            &format!(
                "UPDATE tasks SET {set_clause} \
                  WHERE project_id = ?{project_idx} AND id = ?{id_idx} AND version = ?{version_idx}"
            ),
            param_refs.as_slice(),
        )?;

        if let Some(set_tags) = &update.set_tags {
            tx.execute(
                "DELETE FROM tags WHERE project_id = ?1 AND task_id = ?2",
                params![project_id, task_id],
            )?;
            write_tags(&tx, project_id, task_id, set_tags)?;
        }
        write_tags(&tx, project_id, task_id, &update.add_tags)?;
        for tag in &update.remove_tags {
            tx.execute(
                "DELETE FROM tags WHERE project_id = ?1 AND task_id = ?2 AND tag = ?3",
                params![project_id, task_id, normalise_tag(tag)],
            )?;
        }
        for blocker in &update.blockers_add {
            let blocker = clean_ref(blocker);
            add_blocker(&tx, project_id, task_id, &blocker)?;
            log_relation(&tx, project_id, task_id, "blockers_add", &blocker)?;
        }
        for blocker in &update.blockers_remove {
            let blocker = clean_ref(blocker);
            tx.execute(
                "DELETE FROM task_blockers
                  WHERE project_id = ?1 AND task_id = ?2 AND blocker_id = ?3",
                params![project_id, task_id, blocker],
            )?;
            log_relation(&tx, project_id, task_id, "blockers_remove", &blocker)?;
        }
        for related in &update.relates_add {
            let related = clean_ref(related);
            add_relation(&tx, project_id, task_id, &related)?;
            log_relation(&tx, project_id, task_id, "relates_add", &related)?;
        }
        for related in &update.relates_remove {
            let related = clean_ref(related);
            remove_relation(&tx, project_id, task_id, &related)?;
            log_relation(&tx, project_id, task_id, "relates_remove", &related)?;
        }
        if let Some(target) = &update.supersedes {
            let target = clean_ref(target);
            let (_warned, inherited) = supersede_task(&tx, project_id, task_id, &target)?;
            log_relation(
                &tx,
                project_id,
                task_id,
                "supersedes",
                &format!("#{target} inherited={inherited}"),
            )?;
        }
        // The note is written in this same transaction: a failure here rolls
        // back the UPDATE too, so "version bumped, note missing" cannot happen.
        if let Some(body) = &update.note {
            let body = body.trim();
            if body.is_empty() {
                return Err(anyhow!("note body must not be empty"));
            }
            tx.execute(
                "INSERT INTO notes(project_id, task_id, body, created_at) VALUES(?1, ?2, ?3, ?4)",
                params![project_id, task_id, body, ts],
            )?;
            self.log(
                &tx,
                project_id,
                Some(task_id),
                "note",
                None,
                None,
                Some(&format!("len={}", body.chars().count())),
            )?;
        }
        // Recompute blocked/todo for the closure of everything this update
        // could affect: the task itself (status or blocker edges) and, when
        // superseding, the archived target (whose dependents the closure finds
        // by walking blocker edges in reverse).
        let mut seeds: Vec<String> = Vec::new();
        if update.status.is_some()
            || !update.blockers_add.is_empty()
            || !update.blockers_remove.is_empty()
            || update.supersedes.is_some()
        {
            seeds.push(task_id.to_string());
        }
        if let Some(target) = &update.supersedes {
            seeds.push(clean_ref(target));
        }
        if !seeds.is_empty() {
            let closure = match closure {
                Some(closure) => closure.clone(),
                None => crate::closure::reverse_closure(&tx, project_id, &seeds)?,
            };
            let outcome =
                recompute_blocked_states(&tx, project_id, &closure, self.logging_on(), &ts)?;
            self.note_recompute(&outcome);
        }
        let mut changed: Vec<&str> = Vec::new();
        if update.title.is_some() {
            changed.push("title");
        }
        if update.description.is_some() {
            changed.push("description");
        }
        if update.priority.is_some() {
            changed.push("priority");
        }
        if update.due.is_some() {
            changed.push("due");
        }
        if update.assignee.is_some() {
            changed.push("assignee");
        }
        if !update.add_tags.is_empty()
            || !update.remove_tags.is_empty()
            || update.set_tags.is_some()
        {
            changed.push("tags");
        }
        if !update.blockers_add.is_empty() || !update.blockers_remove.is_empty() {
            changed.push("blockers");
        }
        if !update.relates_add.is_empty() || !update.relates_remove.is_empty() {
            changed.push("relates");
        }
        if update.supersedes.is_some() {
            changed.push("supersedes");
        }
        // The status change has its own `status` row (logged where the status
        // is applied), so it is not repeated here; skip an empty update row.
        if !changed.is_empty() {
            self.log(
                &tx,
                project_id,
                Some(task_id),
                "update",
                None,
                None,
                Some(&changed.join(",")),
            )?;
        }
        touch_project(&tx, project_id, &ts)?;
        tx.commit()?;
        drop(guard);

        Ok(UpdateOutcome::Updated(
            self.get_task(project_id, task_id)?
                .ok_or_else(|| anyhow!("task vanished after update"))?,
        ))
    }

    /// Mark a task in progress, refusing when it has open blockers (spec 3.5).
    ///
    /// The blocker check and the status update run in the same `IMMEDIATE`
    /// transaction so a concurrent completion cannot slip between them.
    pub fn start_task(
        &self,
        project_id: i64,
        task_id: &str,
        force: bool,
        reason: Option<&str>,
    ) -> Result<StartOutcome> {
        self.start_task_versioned(project_id, task_id, force, reason, None)
    }

    /// [`Store::start_task`] with an optional optimistic lock.
    ///
    /// When `expected_version` is set and the stored `version` differs, nothing
    /// is written and [`StartOutcome::VersionConflict`] is returned. The read
    /// and the write share one `IMMEDIATE` transaction, so the check cannot be
    /// raced by another writer.
    pub fn start_task_versioned(
        &self,
        project_id: i64,
        task_id: &str,
        force: bool,
        reason: Option<&str>,
        expected_version: Option<i64>,
    ) -> Result<StartOutcome> {
        let mut guard = self.lock();
        let tx = guard.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ts = now_iso();
        match start_verdict(
            &tx,
            project_id,
            task_id,
            force,
            reason,
            expected_version,
            &ts,
        )? {
            StartCheck::Ready { why, .. } => {
                if force {
                    let reason = reason
                        .map(str::trim)
                        .filter(|r| !r.is_empty())
                        .ok_or_else(|| anyhow!("force reason vanished after check"))?;
                    // Snapshot the reasons being overridden, then force. A
                    // second force is allowed: it overwrites the reason and
                    // re-snapshots.
                    let why_json = serde_json::to_string(&why)?;
                    tx.execute(
                        "UPDATE tasks SET status = ?1, completed_at = NULL, updated_at = ?2,
                            version = version + 1, forced_at = ?2, forced_reason = ?3, forced_why = ?4
                          WHERE project_id = ?5 AND id = ?6",
                        params![
                            Status::InProgress.as_str(),
                            ts,
                            reason,
                            why_json,
                            project_id,
                            task_id
                        ],
                    )?;
                } else {
                    tx.execute(
                        "UPDATE tasks SET status = ?1, completed_at = NULL, updated_at = ?2,
                            version = version + 1
                          WHERE project_id = ?3 AND id = ?4",
                        params![Status::InProgress.as_str(), ts, project_id, task_id],
                    )?;
                }
            }
            StartCheck::NotFound => return Ok(StartOutcome::NotFound),
            StartCheck::AlreadyInProgress => return Ok(StartOutcome::AlreadyInProgress),
            StartCheck::NotReady { why } => return Ok(StartOutcome::NotReady { why }),
            StartCheck::ForceReasonRequired => return Ok(StartOutcome::ForceReasonRequired),
            StartCheck::ForceOnTerminal { status } => {
                return Ok(StartOutcome::ForceOnTerminal { status })
            }
            StartCheck::VersionConflict { expected, actual } => {
                return Ok(StartOutcome::VersionConflict { expected, actual })
            }
        }
        // Record the transition so `show` can report `in_progress_since`
        // (otherwise a started task leaves no trace of when it started).
        self.log(
            &tx,
            project_id,
            Some(task_id),
            "status",
            None,
            None,
            Some(Status::InProgress.as_str()),
        )?;
        touch_project(&tx, project_id, &ts)?;
        tx.commit()?;
        drop(guard);
        Ok(StartOutcome::Started(
            self.get_task(project_id, task_id)?
                .ok_or_else(|| anyhow!("task vanished after start"))?,
        ))
    }

    /// Read-only verdict for a `start_task` request.
    ///
    /// This is the dry-run path: it never writes, and it is the same check the
    /// write path performs, so the two cannot disagree.
    pub fn check_start(
        &self,
        project_id: i64,
        task_id: &str,
        force: bool,
        reason: Option<&str>,
        expected_version: Option<i64>,
    ) -> Result<StartCheck> {
        let conn = self.lock();
        let ts = now_iso();
        start_verdict(
            &conn,
            project_id,
            task_id,
            force,
            reason,
            expected_version,
            &ts,
        )
    }

    /// The recorded force info of a task, if it was ever force-started.
    pub fn forced_info(&self, project_id: i64, task_id: &str) -> Result<Option<ForcedInfo>> {
        let conn = self.lock();
        forced_info_conn(&conn, project_id, task_id)
    }

    /// Whether a task's force is still active (derived, B7-2-4).
    pub fn forced_active(&self, project_id: i64, task_id: &str, now: &str) -> Result<bool> {
        let conn = self.lock();
        forced_active_conn(&conn, project_id, task_id, now)
    }

    /// In-progress tasks whose force is still active, ordered by the ready
    /// sort key. Used by `ready --include-forced` (B7-3-3).
    pub fn forced_in_progress(&self, project_id: i64, now: &str) -> Result<Vec<Task>> {
        let conn = self.lock();
        let ids: Vec<String> = {
            let mut stmt = conn.prepare(
                "SELECT id FROM tasks
                  WHERE project_id = ?1 AND status = 'in_progress' AND forced_at IS NOT NULL
                  ORDER BY id_sort",
            )?;
            let rows = stmt
                .query_map(params![project_id], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        let mut out: Vec<(TierKey, Task)> = Vec::new();
        for id in ids {
            if forced_active_conn(&conn, project_id, &id, now)? {
                if let Some(task) = task_opt(&conn, project_id, &id)? {
                    out.push((tier_key(&conn, project_id, &id, now)?, task));
                }
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(out.into_iter().map(|(_, t)| t).collect())
    }

    /// Complete *task_id*; return the number of tasks affected.
    ///
    /// `reason` is recorded in the activity log when supplied (see spec 3.9).
    pub fn complete_task(
        &self,
        project_id: i64,
        task_id: &str,
        with_subtasks: bool,
        reason: Option<&str>,
    ) -> Result<usize> {
        self.complete_tasks(project_id, &[task_id.to_string()], with_subtasks, reason)
    }

    /// [`Store::complete_task`] with an optional optimistic lock.
    ///
    /// The existence check, the version check, and the write share one
    /// `IMMEDIATE` transaction. `expected_version = None` still requires the
    /// task to exist (so the CLI can report `NOT_FOUND` instead of "0 tasks").
    pub fn complete_task_versioned(
        &self,
        project_id: i64,
        task_id: &str,
        with_subtasks: bool,
        reason: Option<&str>,
        expected_version: Option<i64>,
    ) -> Result<CompleteOutcome> {
        self.complete_tasks_inner(
            project_id,
            &[task_id.to_string()],
            with_subtasks,
            reason,
            Some((task_id, expected_version)),
        )
    }

    /// Read-only verdict for [`Store::complete_task_versioned`] (the dry run).
    ///
    /// `Completed { affected: 0 }` means "the request would succeed"; the
    /// caller reads the current version separately when it needs to show it.
    pub fn check_complete(
        &self,
        project_id: i64,
        task_id: &str,
        expected_version: Option<i64>,
    ) -> Result<CompleteOutcome> {
        let conn = self.lock();
        let actual: Option<i64> = conn
            .query_row(
                "SELECT version FROM tasks WHERE project_id = ?1 AND id = ?2",
                params![project_id, task_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(actual) = actual else {
            return Ok(CompleteOutcome::NotFound {
                task_id: task_id.to_string(),
            });
        };
        if let Some(expected) = expected_version {
            if expected != actual {
                return Ok(CompleteOutcome::VersionConflict {
                    task_id: task_id.to_string(),
                    expected,
                    actual,
                });
            }
        }
        Ok(CompleteOutcome::Completed { affected: 0 })
    }

    /// Complete every id in a single transaction (all-or-nothing).
    ///
    /// The MCP `complete_task` tool passes all requested ids here, so a failure
    /// partway leaves the database and the activity log untouched. `reason` is
    /// recorded once per top-level id (see spec 3.9).
    pub fn complete_tasks(
        &self,
        project_id: i64,
        task_ids: &[String],
        with_subtasks: bool,
        reason: Option<&str>,
    ) -> Result<usize> {
        match self.complete_tasks_inner(project_id, task_ids, with_subtasks, reason, None)? {
            CompleteOutcome::Completed { affected } => Ok(affected),
            // `checked = None` never produces these variants.
            CompleteOutcome::NotFound { task_id } => {
                bail!("task {task_id:?} not found")
            }
            CompleteOutcome::VersionConflict { task_id, .. } => {
                bail!("task {task_id:?} changed concurrently")
            }
        }
    }

    /// Shared body of [`Store::complete_tasks`] and
    /// [`Store::complete_task_versioned`].
    ///
    /// `checked = Some((id, expected_version))` adds an existence/version gate
    /// on *id* inside the transaction; `None` keeps the legacy behaviour.
    fn complete_tasks_inner(
        &self,
        project_id: i64,
        task_ids: &[String],
        with_subtasks: bool,
        reason: Option<&str>,
        checked: Option<(&str, Option<i64>)>,
    ) -> Result<CompleteOutcome> {
        let mut guard = self.lock();
        let tx = guard.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ts = now_iso();
        if let Some((task_id, expected_version)) = checked {
            let actual: Option<i64> = tx
                .query_row(
                    "SELECT version FROM tasks WHERE project_id = ?1 AND id = ?2",
                    params![project_id, task_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(actual) = actual else {
                return Ok(CompleteOutcome::NotFound {
                    task_id: task_id.to_string(),
                });
            };
            if let Some(expected) = expected_version {
                if expected != actual {
                    return Ok(CompleteOutcome::VersionConflict {
                        task_id: task_id.to_string(),
                        expected,
                        actual,
                    });
                }
            }
        }
        let mut affected = 0usize;
        let mut seeds: Vec<String> = Vec::new();
        for task_id in task_ids {
            let mut ids = vec![task_id.clone()];
            if with_subtasks {
                ids.extend(descendant_ids(&tx, project_id, task_id)?);
            }
            for id in &ids {
                affected += tx.execute(
                    "UPDATE tasks SET status = ?1, completed_at = ?2, updated_at = ?2,
                                      version = version + 1,
                                      forced_why = NULL
                      WHERE project_id = ?3 AND id = ?4 AND status NOT IN ('done','archived')",
                    params![Status::Done.as_str(), ts, project_id, id],
                )?;
            }
            let reason = reason.filter(|value| !value.trim().is_empty());
            self.log(
                &tx,
                project_id,
                Some(task_id),
                "complete",
                None,
                None,
                reason,
            )?;
            seeds.extend(ids);
        }
        // The closure walks blocker edges in reverse, so every task that was
        // (transitively) blocked by the completed ones is re-evaluated.
        let outcome = recompute_seeds(&tx, project_id, &seeds, self.logging_on(), &ts)?;
        self.note_recompute(&outcome);
        touch_project(&tx, project_id, &ts)?;
        tx.commit()?;
        Ok(CompleteOutcome::Completed { affected })
    }

    /// Move *task_id* (and optionally its descendants) to an arbitrary status.
    ///
    /// `completed_at` is stamped for `done`/`archived` and cleared otherwise,
    /// which is what makes archive/unarchive round-trip cleanly.
    pub fn set_status(
        &self,
        project_id: i64,
        task_id: &str,
        status: Status,
        with_subtasks: bool,
    ) -> Result<usize> {
        self.set_status_many(project_id, &[task_id.to_string()], status, with_subtasks)
    }

    /// Move every id (and optionally its descendants) to `status` in a single
    /// transaction (all-or-nothing), for the multi-id MCP tools.
    pub fn set_status_many(
        &self,
        project_id: i64,
        task_ids: &[String],
        status: Status,
        with_subtasks: bool,
    ) -> Result<usize> {
        match self.set_status_inner(project_id, task_ids, status, with_subtasks, None, None)? {
            CompleteOutcome::Completed { affected } => Ok(affected),
            // `checked = None` never produces the other variants.
            CompleteOutcome::NotFound { task_id } => bail!("task {task_id:?} not found"),
            CompleteOutcome::VersionConflict { task_id, .. } => {
                bail!("task {task_id:?} changed concurrently")
            }
        }
    }

    /// [`Store::set_status`] with an optimistic lock and an activity `reason`
    /// (the CLI `archive_task` / `unarchive_task`).
    ///
    /// The existence check, the version check, and the write share one
    /// `IMMEDIATE` transaction, so a concurrent write cannot slip between them.
    pub fn set_status_versioned(
        &self,
        project_id: i64,
        task_id: &str,
        status: Status,
        with_subtasks: bool,
        reason: Option<&str>,
        expected_version: Option<i64>,
    ) -> Result<CompleteOutcome> {
        self.set_status_inner(
            project_id,
            &[task_id.to_string()],
            status,
            with_subtasks,
            Some((task_id, expected_version)),
            reason,
        )
    }

    /// Shared body of [`Store::set_status_many`] and
    /// [`Store::set_status_versioned`].
    ///
    /// `checked = Some((id, expected_version))` adds an existence/version gate
    /// on *id* inside the transaction; `None` keeps the legacy behaviour.
    fn set_status_inner(
        &self,
        project_id: i64,
        task_ids: &[String],
        status: Status,
        with_subtasks: bool,
        checked: Option<(&str, Option<i64>)>,
        reason: Option<&str>,
    ) -> Result<CompleteOutcome> {
        let mut guard = self.lock();
        let tx = guard.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ts = now_iso();
        if let Some((task_id, expected_version)) = checked {
            let actual: Option<i64> = tx
                .query_row(
                    "SELECT version FROM tasks WHERE project_id = ?1 AND id = ?2",
                    params![project_id, task_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(actual) = actual else {
                return Ok(CompleteOutcome::NotFound {
                    task_id: task_id.to_string(),
                });
            };
            if let Some(expected) = expected_version {
                if expected != actual {
                    return Ok(CompleteOutcome::VersionConflict {
                        task_id: task_id.to_string(),
                        expected,
                        actual,
                    });
                }
            }
        }
        let mut affected = 0usize;
        let mut seeds: Vec<String> = Vec::new();
        for task_id in task_ids {
            let mut ids = vec![task_id.clone()];
            if with_subtasks {
                ids.extend(descendant_ids(&tx, project_id, task_id)?);
            }
            for id in &ids {
                affected += tx.execute(
                    "UPDATE tasks
                        SET status = ?1,
                            updated_at = ?2,
                            version = version + 1,
                            blocked_manual = CASE
                                WHEN ?1 = 'blocked' THEN 1
                                WHEN ?1 = 'todo' THEN 0
                                ELSE blocked_manual
                            END,
                            archived_reason = CASE
                                WHEN ?1 = 'archived' THEN COALESCE(archived_reason, 'manual')
                                ELSE NULL
                            END,
                            superseded_by = CASE
                                WHEN ?1 = 'archived' THEN superseded_by
                                ELSE NULL
                            END,
                            completed_at = CASE
                                WHEN ?1 IN ('done','archived') THEN COALESCE(completed_at, ?2)
                                ELSE NULL
                            END,
                            forced_why = CASE WHEN ?1 IN ('done','archived') THEN NULL ELSE forced_why END
                      WHERE project_id = ?3 AND id = ?4",
                    params![status.as_str(), ts, project_id, id],
                )?;
            }
            self.log(
                &tx,
                project_id,
                Some(task_id),
                "status",
                None,
                None,
                reason
                    .filter(|value| !value.trim().is_empty())
                    .or(Some(status.as_str())),
            )?;
            seeds.extend(ids);
        }
        let outcome = recompute_seeds(&tx, project_id, &seeds, self.logging_on(), &ts)?;
        self.note_recompute(&outcome);
        touch_project(&tx, project_id, &ts)?;
        tx.commit()?;
        Ok(CompleteOutcome::Completed { affected })
    }

    /// Soft-delete *task_id* (and optionally its descendants). Returns the
    /// number of tasks marked deleted.
    pub fn soft_delete_task(
        &self,
        project_id: i64,
        task_id: &str,
        with_subtasks: bool,
    ) -> Result<usize> {
        self.soft_delete_task_inner(project_id, task_id, with_subtasks, None)
    }

    /// Plan-driven soft delete: apply the closure resolved at plan time.
    pub(crate) fn soft_delete_task_with_closure(
        &self,
        project_id: i64,
        task_id: &str,
        with_subtasks: bool,
        closure: &crate::closure::Closure,
    ) -> Result<usize> {
        self.soft_delete_task_inner(project_id, task_id, with_subtasks, Some(closure))
    }

    fn soft_delete_task_inner(
        &self,
        project_id: i64,
        task_id: &str,
        with_subtasks: bool,
        closure: Option<&crate::closure::Closure>,
    ) -> Result<usize> {
        let mut guard = self.lock();
        let tx = guard.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut ids = vec![task_id.to_string()];
        if with_subtasks {
            ids.extend(descendant_ids(&tx, project_id, task_id)?);
        }
        let ts = now_iso();
        let affected = set_deleted_at(&tx, project_id, &ids, Some(&ts))?;
        // Deleting a blocker resolves it for its dependents (reverse closure).
        let closure = match closure {
            Some(closure) => closure.clone(),
            None => crate::closure::reverse_closure(&tx, project_id, &ids)?,
        };
        let outcome = recompute_blocked_states(&tx, project_id, &closure, self.logging_on(), &ts)?;
        self.note_recompute(&outcome);
        self.log(&tx, project_id, Some(task_id), "delete", None, None, None)?;
        touch_project(&tx, project_id, &ts)?;
        tx.commit()?;
        Ok(affected)
    }

    /// Undo a soft delete and/or archive on *task_id* (and optionally its
    /// descendants). Restored tasks become `todo` with no `archived_reason`.
    pub fn restore_task(
        &self,
        project_id: i64,
        task_id: &str,
        with_subtasks: bool,
    ) -> Result<usize> {
        self.restore_task_inner(project_id, task_id, with_subtasks, None)
    }

    /// Plan-driven restore: apply the closure resolved at plan time.
    pub(crate) fn restore_task_with_closure(
        &self,
        project_id: i64,
        task_id: &str,
        with_subtasks: bool,
        closure: &crate::closure::Closure,
    ) -> Result<usize> {
        self.restore_task_inner(project_id, task_id, with_subtasks, Some(closure))
    }

    fn restore_task_inner(
        &self,
        project_id: i64,
        task_id: &str,
        with_subtasks: bool,
        closure: Option<&crate::closure::Closure>,
    ) -> Result<usize> {
        let mut guard = self.lock();
        let tx = guard.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut ids = vec![task_id.to_string()];
        if with_subtasks {
            ids.extend(descendant_ids(&tx, project_id, task_id)?);
        }
        let ts = now_iso();
        // Resolve before the update: a deleted seed is still included.
        let closure = match closure {
            Some(closure) => closure.clone(),
            None => crate::closure::reverse_closure(&tx, project_id, &ids)?,
        };
        let mut affected = 0usize;
        for id in &ids {
            affected += tx.execute(
                "UPDATE tasks
                    SET deleted_at = NULL,
                        archived_reason = NULL,
                        blocked_manual = 0,
                        status = CASE WHEN status = 'archived' THEN 'todo' ELSE status END,
                        updated_at = ?1,
                        version = version + 1
                  WHERE project_id = ?2 AND id = ?3
                    AND (deleted_at IS NOT NULL OR status = 'archived')",
                params![ts, project_id, id],
            )?;
        }
        // Restored tasks can be blockers again; the reverse closure covers
        // everything that was waiting on them.
        let outcome = recompute_blocked_states(&tx, project_id, &closure, self.logging_on(), &ts)?;
        self.note_recompute(&outcome);
        self.log(&tx, project_id, Some(task_id), "restore", None, None, None)?;
        touch_project(&tx, project_id, &ts)?;
        tx.commit()?;
        Ok(affected)
    }

    /// Permanently remove *task_id* (and optionally its descendants).
    pub fn purge_task(&self, project_id: i64, task_id: &str, with_subtasks: bool) -> Result<usize> {
        self.purge_task_inner(project_id, task_id, with_subtasks, None)
    }

    /// Plan-driven purge: apply the closure resolved at plan time.
    pub(crate) fn purge_task_with_closure(
        &self,
        project_id: i64,
        task_id: &str,
        with_subtasks: bool,
        closure: &crate::closure::Closure,
    ) -> Result<usize> {
        self.purge_task_inner(project_id, task_id, with_subtasks, Some(closure))
    }

    fn purge_task_inner(
        &self,
        project_id: i64,
        task_id: &str,
        with_subtasks: bool,
        closure: Option<&crate::closure::Closure>,
    ) -> Result<usize> {
        let mut guard = self.lock();
        let tx = guard.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut ids = vec![task_id.to_string()];
        if with_subtasks {
            ids.extend(descendant_ids(&tx, project_id, task_id)?);
        }
        let ts = now_iso();
        // Purging removes blocker rows via CASCADE, so resolve the closure while
        // the edges still exist (plan time when driven by a plan).
        let closure = match closure {
            Some(closure) => closure.clone(),
            None => crate::closure::reverse_closure(&tx, project_id, &ids)?,
        };
        let deleted = if with_subtasks {
            let mut deleted = 0usize;
            // Delete descendants before ancestors so ON DELETE CASCADE does not
            // remove a row just before we try to count it.
            for id in ids.iter().rev() {
                deleted += tx.execute(
                    "DELETE FROM tasks WHERE project_id = ?1 AND id = ?2",
                    params![project_id, id],
                )?;
            }
            deleted
        } else {
            // Children survive (re-parented), so their ancestor chain changes.
            tx.execute(
                "UPDATE tasks SET parent_id = NULL WHERE project_id = ?1 AND parent_id = ?2",
                params![project_id, task_id],
            )?;
            tx.execute(
                "DELETE FROM tasks WHERE project_id = ?1 AND id = ?2",
                params![project_id, task_id],
            )?
        };
        let outcome = recompute_blocked_states(&tx, project_id, &closure, self.logging_on(), &ts)?;
        self.note_recompute(&outcome);
        self.log(&tx, project_id, Some(task_id), "purge", None, None, None)?;
        touch_project(&tx, project_id, &ts)?;
        tx.commit()?;
        Ok(deleted)
    }

    pub fn add_note(
        &self,
        project_id: i64,
        task_id: &str,
        body: &str,
    ) -> Result<Option<(i64, Note)>> {
        let mut guard = self.lock();
        let tx = guard.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let exists: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM tasks WHERE project_id = ?1 AND id = ?2",
                params![project_id, task_id],
                |r| r.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Ok(None);
        }
        let ts = now_iso();
        tx.execute(
            "INSERT INTO notes(project_id, task_id, body, created_at) VALUES(?1, ?2, ?3, ?4)",
            params![project_id, task_id, body, ts],
        )?;
        let note_id = tx.last_insert_rowid();
        tx.execute(
            "UPDATE tasks SET updated_at = ?1, version = version + 1
              WHERE project_id = ?2 AND id = ?3",
            params![ts, project_id, task_id],
        )?;
        self.log(
            &tx,
            project_id,
            Some(task_id),
            "note",
            None,
            None,
            Some(&format!("len={}", body.chars().count())),
        )?;
        touch_project(&tx, project_id, &ts)?;
        tx.commit()?;
        Ok(Some((
            note_id,
            Note {
                body: body.to_string(),
                created_at: ts,
            },
        )))
    }

    pub fn has_source(&self, project_id: i64, path: &str, line: i64) -> Result<bool> {
        let conn = self.lock();
        let found: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM task_sources
                  WHERE project_id = ?1 AND file = ?2 AND line = ?3 LIMIT 1",
                params![project_id, path, line],
                |r| r.get(0),
            )
            .optional()?;
        Ok(found.is_some())
    }

    /// True when a source with this file + hash is already tracked.
    pub fn source_exists(&self, project_id: i64, file: &str, hash: &str) -> Result<bool> {
        let conn = self.lock();
        let found: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM task_sources
                  WHERE project_id = ?1 AND file = ?2 AND hash = ?3 LIMIT 1",
                params![project_id, file, hash],
                |r| r.get(0),
            )
            .optional()?;
        Ok(found.is_some())
    }

    // ---------------------------------------------------------------- //
    // duplicate detection & merging
    // ---------------------------------------------------------------- //
    /// Return the task id registered for a normalised title, if any.
    pub fn lookup_alias(&self, project_id: i64, title: &str) -> Result<Option<String>> {
        let alias = crate::similarity::normalize(title);
        let conn = self.lock();
        Ok(conn
            .query_row(
                "SELECT task_id FROM task_aliases WHERE project_id = ?1 AND alias = ?2 LIMIT 1",
                params![project_id, alias],
                |r| r.get::<_, String>(0),
            )
            .optional()?)
    }

    // ---------------------------------------------------------------- //
    // comment ingestion (shared by import_comments and sync_comments)
    // ---------------------------------------------------------------- //
    /// Classify a source comment: already tracked / duplicate title / new.
    ///
    /// Shared by `import_comments` and `sync_comments` so the same comment can
    /// never be recorded through two different code paths.
    pub fn plan_comment(&self, project_id: i64, file: &str, text: &str) -> Result<CommentPlan> {
        let hash = comment_hash(file, text);
        let conn = self.lock();
        let tracked: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM task_sources
                  WHERE project_id = ?1 AND file = ?2 AND hash = ?3 LIMIT 1",
                params![project_id, file, hash],
                |r| r.get(0),
            )
            .optional()?;
        if tracked.is_some() {
            return Ok(CommentPlan::AlreadyTracked);
        }
        let alias = crate::similarity::normalize(text);
        if !alias.is_empty() {
            if let Some(id) = conn
                .query_row(
                    "SELECT task_id FROM task_aliases WHERE project_id = ?1 AND alias = ?2 LIMIT 1",
                    params![project_id, alias],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
            {
                return Ok(CommentPlan::Duplicate(id));
            }
        }
        Ok(CommentPlan::New)
    }

    /// Create a task for a source comment (shared entry point).
    pub fn add_comment_task(
        &self,
        project_id: i64,
        file: &str,
        line: i64,
        kind: &str,
        text: &str,
    ) -> Result<String> {
        let title = if text.trim().is_empty() {
            format!("{kind} in {file}:{line}")
        } else {
            text.to_string()
        };
        let tags = vec!["imported".to_string(), kind.to_lowercase()];
        let task = self.add_task(
            project_id,
            &title,
            None,
            None,
            None,
            None,
            None,
            &tags,
            None,
            None,
            Some((file, line, kind, text)),
        )?;
        Ok(task.id)
    }

    /// Refresh `last_seen` (and line) for an existing source, clearing the
    /// `missing_since` marker because the comment is present again.
    pub fn refresh_source(
        &self,
        project_id: i64,
        file: &str,
        hash: &str,
        line: i64,
    ) -> Result<usize> {
        let conn = self.lock();
        let n = conn.execute(
            "UPDATE task_sources SET last_seen = ?1, line = ?2, missing_since = NULL
              WHERE project_id = ?3 AND file = ?4 AND hash = ?5",
            params![now_iso(), line, project_id, file, hash],
        )?;
        Ok(n)
    }

    /// Mark a source as missing (`missing_since = now` if not already set).
    pub fn mark_source_missing(&self, project_id: i64, file: &str, hash: &str) -> Result<usize> {
        let conn = self.lock();
        let n = conn.execute(
            "UPDATE task_sources SET missing_since = COALESCE(missing_since, ?1)
              WHERE project_id = ?2 AND file = ?3 AND hash = ?4",
            params![now_iso(), project_id, file, hash],
        )?;
        Ok(n)
    }

    /// Read-only: which tasks are ready to archive, and which missing sources
    /// have reappeared on disk (so `missing_since` can be cleared).
    pub fn stale_plan(
        &self,
        project_id: i64,
        root: &Path,
        kinds: &[String],
        stale_days: u32,
    ) -> Result<StalePlan> {
        let cutoff = (Utc::now() - Duration::days(stale_days as i64))
            .to_rfc3339_opts(SecondsFormat::Secs, true);
        let conn = self.lock();

        let sources: Vec<SourceRow> = {
            let mut stmt = conn.prepare(
                "SELECT task_id, file, hash, missing_since FROM task_sources WHERE project_id = ?1",
            )?;
            let rows = stmt
                .query_map(params![project_id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        let tasks: Vec<(String, String)> = {
            let mut stmt = conn.prepare(
                "SELECT id, title FROM tasks
                  WHERE project_id = ?1 AND deleted_at IS NULL AND status != 'archived'",
            )?;
            let rows = stmt
                .query_map(params![project_id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };

        use std::collections::HashMap;
        let mut by_task: HashMap<&str, Vec<&SourceRow>> = HashMap::new();
        for row in &sources {
            by_task.entry(row.0.as_str()).or_default().push(row);
        }

        let mut rescan_cache: HashMap<(String, String), bool> = HashMap::new();
        let mut stale: Vec<(String, String)> = Vec::new();
        let mut cleared: Vec<(String, String)> = Vec::new();
        for (task_id, title) in &tasks {
            let Some(rows) = by_task.get(task_id.as_str()) else {
                continue;
            };
            if rows.is_empty() {
                continue;
            }
            let mut all_missing_stale = true;
            for (_tid, file, hash, missing_since) in rows.iter() {
                match missing_since {
                    None => {
                        all_missing_stale = false;
                        break;
                    }
                    Some(m) if m.as_str() >= cutoff.as_str() => {
                        all_missing_stale = false;
                        break;
                    }
                    Some(_) => {
                        let key = (file.clone(), hash.clone());
                        let present = *rescan_cache
                            .entry(key)
                            .or_insert_with(|| file_contains_hash(root, file, hash, kinds));
                        if present {
                            cleared.push((file.clone(), hash.clone()));
                            all_missing_stale = false;
                            break;
                        }
                    }
                }
            }
            if all_missing_stale {
                stale.push((task_id.clone(), title.clone()));
            }
        }
        Ok(StalePlan { stale, cleared })
    }

    /// Apply a stale plan: clear revived sources, then archive the given tasks.
    pub fn apply_stale(
        &self,
        project_id: i64,
        stale_ids: &[String],
        cleared: &[(String, String)],
    ) -> Result<usize> {
        let mut guard = self.lock();
        let tx = guard.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ts = now_iso();
        for (file, hash) in cleared {
            tx.execute(
                "UPDATE task_sources SET missing_since = NULL
                  WHERE project_id = ?1 AND file = ?2 AND hash = ?3",
                params![project_id, file, hash],
            )?;
        }
        let mut affected = 0usize;
        for id in stale_ids {
            affected += tx.execute(
                "UPDATE tasks SET status = 'archived', archived_reason = 'source_removed',
                    updated_at = ?1, version = version + 1
                  WHERE project_id = ?2 AND id = ?3",
                params![ts, project_id, id],
            )?;
        }
        tx.commit()?;
        Ok(affected)
    }

    /// Clear `missing_since` for one source (a comment that is present again).
    pub fn clear_missing_source(&self, project_id: i64, file: &str, hash: &str) -> Result<usize> {
        let conn = self.lock();
        Ok(conn.execute(
            "UPDATE task_sources SET missing_since = NULL
              WHERE project_id = ?1 AND file = ?2 AND hash = ?3",
            params![project_id, file, hash],
        )?)
    }

    /// `(id, status, version)` for the given ids that still exist (read-only).
    /// One prepared statement, no per-id `get_task` (which loads children).
    pub fn task_states(&self, project_id: i64, ids: &[String]) -> Result<Vec<TaskState>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, status, version, deleted_at FROM tasks
              WHERE project_id = ?1 AND id = ?2",
        )?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(row) = stmt
                .query_row(params![project_id, id], |r| {
                    Ok(TaskState {
                        id: r.get(0)?,
                        status: r.get(1)?,
                        version: r.get(2)?,
                        deleted_at: r.get(3)?,
                    })
                })
                .optional()?
            {
                out.push(row);
            }
        }
        Ok(out)
    }

    /// Title and `deleted_at` for one task (read-only).
    pub fn task_brief(
        &self,
        project_id: i64,
        id: &str,
    ) -> Result<Option<(String, Option<String>)>> {
        let conn = self.lock();
        Ok(conn
            .query_row(
                "SELECT title, deleted_at FROM tasks WHERE project_id = ?1 AND id = ?2",
                params![project_id, id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// Title, status, `deleted_at` and `archived_reason` for one task (read-only).
    #[allow(clippy::type_complexity)]
    pub fn task_state(
        &self,
        project_id: i64,
        id: &str,
    ) -> Result<Option<(String, String, Option<String>, Option<String>)>> {
        let conn = self.lock();
        Ok(conn
            .query_row(
                "SELECT title, status, deleted_at, archived_reason
                   FROM tasks WHERE project_id = ?1 AND id = ?2",
                params![project_id, id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?)
    }

    /// Project id of the first task with this id in any project. Used to tell
    /// "not found in this project" from "it is in another project".
    pub fn task_owner(&self, id: &str) -> Result<Option<i64>> {
        let conn = self.lock();
        Ok(conn
            .query_row(
                "SELECT project_id FROM tasks WHERE id = ?1 LIMIT 1",
                params![id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Descendant ids of a task (read-only).
    pub fn descendant_ids_of(&self, project_id: i64, id: &str) -> Result<Vec<String>> {
        let conn = self.lock();
        descendant_ids(&conn, project_id, id)
    }

    /// Descendants of a task as `(id, title)` (read-only).
    /// Descendants of *id* (id, title, deleted_at, status) so callers can tell
    /// which ones an operation will actually touch.
    pub fn descendants_of(&self, project_id: i64, id: &str) -> Result<Vec<Descendant>> {
        let conn = self.lock();
        let ids = descendant_ids(&conn, project_id, id)?;
        let mut out = Vec::with_capacity(ids.len());
        for did in ids {
            let row: (String, Option<String>, String) = conn.query_row(
                "SELECT title, deleted_at, status FROM tasks WHERE project_id = ?1 AND id = ?2",
                params![project_id, did],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            out.push(Descendant {
                id: did,
                title: row.0,
                deleted_at: row.1,
                status: row.2,
            });
        }
        Ok(out)
    }

    /// Count what a hard purge would CASCADE-delete for `ids` (and descendants).
    pub fn purge_counts(&self, project_id: i64, ids: &[String]) -> Result<PurgeCounts> {
        let mut all: Vec<String> = ids.to_vec();
        for id in ids {
            all.extend(self.descendant_ids_of(project_id, id)?);
        }
        all.sort();
        all.dedup();
        let subtasks = all.len().saturating_sub(ids.len());
        if all.is_empty() {
            return Ok(PurgeCounts::default());
        }
        let placeholders = (0..all.len())
            .map(|i| format!("?{}", i + 2))
            .collect::<Vec<_>>()
            .join(",");
        let conn = self.lock();
        let count = |sql: &str| -> Result<usize> {
            let mut args: Vec<&dyn rusqlite::ToSql> = vec![&project_id];
            for id in &all {
                args.push(id);
            }
            let n: i64 = conn.query_row(sql, args.as_slice(), |r| r.get(0))?;
            Ok(n as usize)
        };
        let sources = count(&format!(
            "SELECT COUNT(*) FROM task_sources WHERE project_id = ?1 AND task_id IN ({placeholders})"
        ))?;
        let aliases = count(&format!(
            "SELECT COUNT(*) FROM task_aliases WHERE project_id = ?1 AND task_id IN ({placeholders})"
        ))?;
        let blockers = count(&format!(
            "SELECT COUNT(*) FROM task_blockers
              WHERE project_id = ?1 AND (task_id IN ({placeholders}) OR blocker_id IN ({placeholders}))"
        ))?;
        let notes = count(&format!(
            "SELECT COUNT(*) FROM notes WHERE project_id = ?1 AND task_id IN ({placeholders})"
        ))?;
        Ok(PurgeCounts {
            sources,
            aliases,
            blockers,
            notes,
            subtasks,
        })
    }

    /// Rows among `ids` that are currently live (not soft-deleted). Used to
    /// predict exactly how many rows a `delete` will affect.
    pub fn count_live(&self, project_id: i64, ids: &[String]) -> Result<usize> {
        self.count_matching(project_id, ids, "deleted_at IS NULL")
    }

    /// Rows among `ids` that can be restored (soft-deleted or archived). Used
    /// to predict exactly how many rows a `restore` will affect.
    pub fn count_restorable(&self, project_id: i64, ids: &[String]) -> Result<usize> {
        self.count_matching(
            project_id,
            ids,
            "(deleted_at IS NOT NULL OR status = 'archived')",
        )
    }

    fn count_matching(&self, project_id: i64, ids: &[String], guard: &str) -> Result<usize> {
        if ids.is_empty() {
            return Ok(0);
        }
        let placeholders = (0..ids.len())
            .map(|i| format!("?{}", i + 2))
            .collect::<Vec<_>>()
            .join(",");
        let conn = self.lock();
        let mut args: Vec<&dyn rusqlite::ToSql> = vec![&project_id];
        for id in ids {
            args.push(id);
        }
        let n: i64 = conn.query_row(
            &format!(
                "SELECT COUNT(*) FROM tasks WHERE project_id = ?1 AND {guard} AND id IN ({placeholders})"
            ),
            args.as_slice(),
            |r| r.get(0),
        )?;
        Ok(n as usize)
    }

    /// Other live tasks that list one of `ids` as a blocker (would be unblocked).
    pub fn task_unblocks(&self, project_id: i64, ids: &[String]) -> Result<Vec<(String, String)>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let placeholders = (0..ids.len())
            .map(|i| format!("?{}", i + 2))
            .collect::<Vec<_>>()
            .join(",");
        let conn = self.lock();
        let mut stmt = conn.prepare(&format!(
            "SELECT DISTINCT t.id, t.title FROM task_blockers b
               JOIN tasks t ON t.project_id = b.project_id AND t.id = b.task_id
              WHERE b.project_id = ?1 AND b.blocker_id IN ({placeholders})
                AND t.deleted_at IS NULL
              ORDER BY t.id_sort"
        ))?;
        let mut args: Vec<&dyn rusqlite::ToSql> = vec![&project_id];
        for id in ids {
            args.push(id);
        }
        let rows = stmt
            .query_map(args.as_slice(), |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Archive tasks whose every source is missing and has been for `stale_days`.
    pub fn archive_stale(
        &self,
        project_id: i64,
        root: &Path,
        kinds: &[String],
        stale_days: u32,
        apply: bool,
    ) -> Result<ArchiveOutcome> {
        let plan = self.stale_plan(project_id, root, kinds, stale_days)?;
        if !apply {
            return Ok(ArchiveOutcome {
                archived: plan.stale.len(),
                cleared: plan.cleared.len(),
            });
        }
        let ids: Vec<String> = plan.stale.iter().map(|(id, _)| id.clone()).collect();
        let archived = self.apply_stale(project_id, &ids, &plan.cleared)?;
        Ok(ArchiveOutcome {
            archived,
            cleared: plan.cleared.len(),
        })
    }

    /// Move all sources of a renamed file.
    pub fn rename_source_file(&self, project_id: i64, old: &str, new: &str) -> Result<usize> {
        let mut guard = self.lock();
        let tx = guard.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT OR IGNORE INTO task_sources
                 (project_id, task_id, file, line, kind, hash, last_seen)
             SELECT project_id, task_id, ?1, line, kind, hash, last_seen
               FROM task_sources WHERE project_id = ?2 AND file = ?3",
            params![new, project_id, old],
        )?;
        let moved = tx.execute(
            "DELETE FROM task_sources WHERE project_id = ?1 AND file = ?2",
            params![project_id, old],
        )?;
        tx.commit()?;
        Ok(moved)
    }

    /// Ids+titles+completion of `done` tasks completed before *cutoff* (read-only).
    pub fn auto_archive_ids(
        &self,
        project_id: i64,
        cutoff: &str,
    ) -> Result<Vec<(String, String, Option<String>)>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, title, completed_at FROM tasks
              WHERE project_id = ?1 AND status = 'done' AND deleted_at IS NULL
                AND completed_at IS NOT NULL AND completed_at < ?2
              ORDER BY id_sort",
        )?;
        let rows = stmt
            .query_map(params![project_id, cutoff], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Archive the given tasks (`archived_reason='auto'`) in one transaction.
    ///
    /// Returns the number actually updated; logs only when it is non-zero.
    pub fn archive_tasks(&self, project_id: i64, ids: &[String]) -> Result<usize> {
        let mut guard = self.lock();
        let tx = guard.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ts = now_iso();
        let mut affected = 0usize;
        for id in ids {
            affected += tx.execute(
                "UPDATE tasks SET status = 'archived', archived_reason = 'auto',
                    updated_at = ?1, version = version + 1
                  WHERE project_id = ?2 AND id = ?3 AND status = 'done'",
                params![ts, project_id, id],
            )?;
        }
        if affected > 0 {
            self.log(
                &tx,
                project_id,
                None,
                "auto_archive",
                None,
                None,
                Some(&format!("n={affected}")),
            )?;
        }
        tx.commit()?;
        Ok(affected)
    }

    /// Thin wrapper over the `auto_archive` plan (single query path; no drift).
    pub fn auto_archive_done(&self, project_id: i64, days: u32, apply: bool) -> Result<usize> {
        let plan = crate::plan::auto_archive(self, project_id, days, !apply)?;
        if !apply {
            return Ok(crate::plan::target_count(&plan));
        }
        match crate::plan::commit(self, &plan)? {
            crate::plan::CommitOutcome::AutoArchive { archived } => Ok(archived),
            _ => Ok(0),
        }
    }

    /// Reconcile sources against a full scan of the worktree.
    ///
    /// Present sources are refreshed (and their `missing_since` cleared); absent
    /// ones are marked missing. Returns the number of rows visited.
    pub fn reconcile_sources(
        &self,
        project_id: i64,
        seen: &HashSet<(String, String)>,
        apply: bool,
        paths: Option<&[String]>,
    ) -> Result<usize> {
        let in_scope = |file: &str| in_scope(file, paths);
        let rows: Vec<(String, String, Option<String>)> = {
            let conn = self.lock();
            let mut stmt = conn.prepare(
                "SELECT file, hash, missing_since FROM task_sources WHERE project_id = ?1",
            )?;
            let rows = stmt
                .query_map(params![project_id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        // Sources that were missing but are present again (in scope only).
        let cleared = rows
            .iter()
            .filter(|(file, hash, missing)| {
                in_scope(file) && missing.is_some() && seen.contains(&(file.clone(), hash.clone()))
            })
            .count();
        if !apply {
            return Ok(cleared);
        }
        let mut guard = self.lock();
        let tx = guard.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ts = now_iso();
        for (file, hash, _missing) in &rows {
            // Leave out-of-scope sources untouched so a scoped sync never
            // marks unrelated files stale.
            if !in_scope(file) {
                continue;
            }
            if seen.contains(&(file.clone(), hash.clone())) {
                tx.execute(
                    "UPDATE task_sources SET missing_since = NULL, last_seen = ?1
                      WHERE project_id = ?2 AND file = ?3 AND hash = ?4",
                    params![ts, project_id, file, hash],
                )?;
            } else {
                tx.execute(
                    "UPDATE task_sources SET missing_since = COALESCE(missing_since, ?1)
                      WHERE project_id = ?2 AND file = ?3 AND hash = ?4",
                    params![ts, project_id, file, hash],
                )?;
            }
        }
        tx.commit()?;
        Ok(cleared)
    }

    /// Read-only: what a full sync would change for sources in scope.
    ///
    /// Returns `(missing, cleared)`: `missing` are in-scope sources not present
    /// in the scan's `seen` set; `cleared` are seen sources that were flagged
    /// missing. Commit applies these with `mark_source_missing` /
    /// `refresh_seen_sources`, so the plan holds the decision.
    pub fn sync_states(
        &self,
        project_id: i64,
        seen: &HashSet<(String, String)>,
        paths: Option<&[String]>,
    ) -> Result<SyncStates> {
        let rows: Vec<(String, String, Option<String>)> = {
            let conn = self.lock();
            let mut stmt = conn.prepare(
                "SELECT file, hash, missing_since FROM task_sources WHERE project_id = ?1",
            )?;
            let rows = stmt
                .query_map(params![project_id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        let mut missing = Vec::new();
        let mut cleared = Vec::new();
        for (file, hash, missing_since) in rows {
            if !in_scope(&file, paths) {
                continue;
            }
            if seen.contains(&(file.clone(), hash.clone())) {
                if missing_since.is_some() {
                    cleared.push((file, hash));
                }
            } else {
                missing.push((file, hash));
            }
        }
        Ok((missing, cleared))
    }

    /// Commit: refresh `last_seen` and clear `missing_since` for every seen
    /// source in scope. This is the bulk counterpart of `refresh_source`, used
    /// by a full scan (which updates every source it saw, capped or not).
    ///
    /// `last_seen` is only rewritten when it is stale (older than
    /// `LAST_SEEN_REFRESH_SECS`) or the source was missing; writing the same
    /// value every run is pointless. `missing_since` is always cleared.
    pub fn refresh_seen_sources(
        &self,
        project_id: i64,
        seen: &HashSet<(String, String)>,
        paths: Option<&[String]>,
    ) -> Result<usize> {
        let mut guard = self.lock();
        let tx = guard.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = Utc::now();
        let ts = now.to_rfc3339_opts(SecondsFormat::Secs, true);
        let cutoff = (now - Duration::seconds(LAST_SEEN_REFRESH_SECS))
            .to_rfc3339_opts(SecondsFormat::Secs, true);
        let mut n = 0usize;
        for (file, hash) in seen {
            if !in_scope(file, paths) {
                continue;
            }
            n += tx.execute(
                "UPDATE task_sources SET missing_since = NULL, last_seen = ?1
                  WHERE project_id = ?2 AND file = ?3 AND hash = ?4
                    AND (missing_since IS NOT NULL OR last_seen IS NULL OR last_seen < ?5)",
                params![ts, project_id, file, hash, cutoff],
            )?;
        }
        tx.commit()?;
        Ok(n)
    }

    /// Read the activity log, newest first, scoped to a project.
    /// The `at` of the most recent transition into `in_progress`, if any. Used
    /// by `show` to report `in_progress_since` / `elapsed_seconds`.
    pub fn in_progress_since(&self, project_id: i64, id: &str) -> Result<Option<String>> {
        let conn = self.lock();
        Ok(conn
            .query_row(
                "SELECT at FROM activity_log
                  WHERE project_id = ?1 AND task_id = ?2 AND action = 'status'
                    AND new_value = 'in_progress'
                  ORDER BY id DESC LIMIT 1",
                params![project_id, id],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn activity(
        &self,
        project_id: i64,
        task_id: Option<&str>,
        since: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ActivityRow>> {
        let conn = self.lock();
        let mut sql = String::from(
            "SELECT at, actor, action, field, old_value, new_value, task_id
               FROM activity_log WHERE project_id = ?1",
        );
        let mut args: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(project_id)];
        if let Some(tid) = task_id {
            // Include only the newest project-level `replace` marker as the
            // boundary: older rows with the same task id belong to a different
            // task (ids are reused). Project-wide queries keep every marker.
            sql.push_str(&format!(
                " AND (task_id = ?{} OR (task_id IS NULL AND action = 'replace' AND id = (
                     SELECT MAX(a2.id) FROM activity_log a2
                      WHERE a2.project_id = ?1 AND a2.task_id IS NULL AND a2.action = 'replace'
                 )))",
                args.len() + 1
            ));
            args.push(Box::new(tid.to_string()));
        }
        if let Some(since) = since {
            sql.push_str(&format!(" AND at >= ?{}", args.len() + 1));
            args.push(Box::new(since.to_string()));
        }
        sql.push_str(&format!(" ORDER BY id DESC LIMIT ?{}", args.len() + 1));
        args.push(Box::new(limit as i64));

        let mut stmt = conn.prepare(&sql)?;
        let refs: Vec<&dyn rusqlite::ToSql> = args.iter().map(|b| b.as_ref()).collect();
        let rows = stmt
            .query_map(refs.as_slice(), |r| {
                Ok(ActivityRow {
                    at: r.get(0)?,
                    actor: r.get(1)?,
                    action: r.get(2)?,
                    field: r.get(3)?,
                    old_value: r.get(4)?,
                    new_value: r.get(5)?,
                    task_id: r.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    // ---------------------------------------------------------------- //
    // saved views (spec 3.6)
    // ---------------------------------------------------------------- //
    pub fn view_save(&self, project_id: i64, name: &str, query: &str) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO saved_views(project_id, name, query, created_at) VALUES(?1, ?2, ?3, ?4)
             ON CONFLICT(project_id, name) DO UPDATE SET query = excluded.query",
            params![project_id, name, query, now_iso()],
        )?;
        Ok(())
    }

    pub fn view_list(&self, project_id: i64) -> Result<Vec<(String, String)>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare("SELECT name, query FROM saved_views WHERE project_id = ?1 ORDER BY name")?;
        let rows = stmt
            .query_map([project_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn view_delete(&self, project_id: i64, name: &str) -> Result<usize> {
        let conn = self.lock();
        Ok(conn.execute(
            "DELETE FROM saved_views WHERE project_id = ?1 AND name = ?2",
            params![project_id, name],
        )?)
    }

    pub fn view_get(&self, project_id: i64, name: &str) -> Result<Option<String>> {
        let conn = self.lock();
        Ok(conn
            .query_row(
                "SELECT query FROM saved_views WHERE project_id = ?1 AND name = ?2",
                params![project_id, name],
                |r| r.get::<_, String>(0),
            )
            .optional()?)
    }

    /// Source files attached to a task.
    pub fn task_source_files(&self, project_id: i64, task_id: &str) -> Result<Vec<String>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT file FROM task_sources WHERE project_id = ?1 AND task_id = ?2 ORDER BY file",
        )?;
        let rows = stmt
            .query_map(params![project_id, task_id], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// True when any source of a task is currently marked missing.
    pub fn task_has_missing_source(&self, project_id: i64, task_id: &str) -> Result<bool> {
        let conn = self.lock();
        let found: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM task_sources
                  WHERE project_id = ?1 AND task_id = ?2 AND missing_since IS NOT NULL LIMIT 1",
                params![project_id, task_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(found.is_some())
    }

    /// Source `(file, line)` locations attached to a task.
    pub fn task_source_locations(
        &self,
        project_id: i64,
        task_id: &str,
    ) -> Result<Vec<(String, Option<i64>)>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT file, line FROM task_sources
              WHERE project_id = ?1 AND task_id = ?2 ORDER BY file, line",
        )?;
        let rows = stmt
            .query_map(params![project_id, task_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Remove every task in a project (used before a `replace` import).
    pub fn clear_project(&self, project_id: i64) -> Result<()> {
        let conn = self.lock();
        conn.execute("DELETE FROM tasks WHERE project_id = ?1", [project_id])?;
        Ok(())
    }

    /// Insert a task with an explicit id (used by `import_markdown`).
    #[allow(clippy::too_many_arguments)]
    pub fn import_task(
        &self,
        project_id: i64,
        id: &str,
        title: &str,
        status: &str,
        parent_id: Option<&str>,
        due: Option<&str>,
        assignee: Option<&str>,
        priority: &str,
    ) -> Result<()> {
        let parsed_status = Status::parse(status).map_err(|e| anyhow!(e))?;
        let parsed_priority = Priority::parse(priority).map_err(|e| anyhow!(e))?;
        let ts = now_iso();
        let completed_at = parsed_status.is_done().then(|| ts.clone());
        let conn = self.lock();
        conn.execute(
            "INSERT OR REPLACE INTO tasks
                (project_id, id, id_sort, parent_id, title, status, priority, due, assignee,
                 position, created_at, updated_at, completed_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0, ?10, ?10, ?11)",
            params![
                project_id,
                id,
                crate::migrations::id_sort_key(id),
                parent_id,
                title,
                parsed_status.as_str(),
                parsed_priority.as_str(),
                due,
                assignee,
                ts,
                completed_at,
            ],
        )?;
        Ok(())
    }

    /// Apply a parsed Markdown import in a single transaction.
    ///
    /// `replace` clears the project's tasks first (cascading to
    /// `task_sources`/`task_aliases`/`task_blockers`); `saved_views` and —
    /// critically — `activity_log` are preserved. A `replace` row records the
    /// deleted/imported counts as the boundary after which old task-id history
    /// belongs to a different task, and one `import` row is recorded so the
    /// replacement can be traced.
    pub fn apply_import(
        &self,
        project_id: i64,
        replace: bool,
        tasks: &[ImportedTask],
    ) -> Result<()> {
        let mut guard = self.lock();
        let tx = guard.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ts = now_iso();
        if replace {
            let deleted: i64 = tx.query_row(
                "SELECT COUNT(*) FROM tasks WHERE project_id = ?1",
                params![project_id],
                |r| r.get(0),
            )?;
            tx.execute(
                "DELETE FROM tasks WHERE project_id = ?1",
                params![project_id],
            )?;
            log_activity(
                &tx,
                project_id,
                None,
                "replace",
                None,
                None,
                Some(&format!("deleted={deleted} imported={}", tasks.len())),
                &ts,
            )?;
        }
        for task in tasks {
            let parsed = Status::parse(&task.status).map_err(|e| anyhow!(e))?;
            let completed_at = parsed.is_done().then(|| ts.clone());
            tx.execute(
                "INSERT OR REPLACE INTO tasks
                    (project_id, id, id_sort, parent_id, title, status, priority, position,
                     created_at, updated_at, completed_at)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, 'medium', 0, ?7, ?7, ?8)",
                params![
                    project_id,
                    task.id,
                    crate::migrations::id_sort_key(&task.id),
                    task.parent_id,
                    task.title,
                    parsed.as_str(),
                    ts,
                    completed_at,
                ],
            )?;
            for (file, line) in &task.sources {
                let hash = crate::hash::sha1_hex(format!("import:{file}:{line:?}").as_bytes());
                tx.execute(
                    "INSERT OR IGNORE INTO task_sources
                         (project_id, task_id, file, line, kind, hash, last_seen)
                     VALUES(?1, ?2, ?3, ?4, 'TODO', ?5, ?6)",
                    params![project_id, task.id, file, line, hash, ts],
                )?;
            }
        }
        log_activity(
            &tx,
            project_id,
            None,
            "import",
            None,
            None,
            Some(&format!("imported={}", tasks.len())),
            &ts,
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn add_tag(&self, project_id: i64, task_id: &str, tag: &str) -> Result<()> {
        write_tags(&self.lock(), project_id, task_id, &[tag.to_string()])
    }

    pub fn attach_source_raw(
        &self,
        project_id: i64,
        task_id: &str,
        file: &str,
        line: Option<i64>,
        kind: &str,
        hash: &str,
    ) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT OR IGNORE INTO task_sources
                 (project_id, task_id, file, line, kind, hash, last_seen)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![project_id, task_id, file, line, kind, hash, now_iso()],
        )?;
        Ok(())
    }

    fn load_sim_inputs(
        &self,
        project_id: i64,
        include_archived: bool,
    ) -> Result<Vec<(String, SimInput)>> {
        let conn = self.lock();
        // Archived tasks are compared by default (completed work is often
        // repeated); `include_archived = false` restores the live-only
        // behaviour. Merged and soft-deleted tasks are never candidates.
        let sql = if include_archived {
            "SELECT id, title, description FROM tasks
              WHERE project_id = ?1 AND deleted_at IS NULL AND status NOT IN ('merged')"
        } else {
            "SELECT id, title, description FROM tasks
              WHERE project_id = ?1 AND deleted_at IS NULL AND status NOT IN ('merged','archived')"
        };
        let rows: Vec<(String, String, Option<String>)> = {
            let mut stmt = conn.prepare(sql)?;
            let collected = stmt
                .query_map([project_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            collected
        };
        let mut out = Vec::with_capacity(rows.len());
        for (id, title, description) in rows {
            let body = {
                let mut stmt = conn.prepare(
                    "SELECT body FROM notes WHERE project_id = ?1 AND task_id = ?2 ORDER BY id",
                )?;
                let notes = stmt
                    .query_map(params![project_id, id], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let mut body = description.unwrap_or_default();
                for note in notes {
                    if !body.is_empty() {
                        body.push('\n');
                    }
                    body.push_str(&note);
                }
                body
            };
            let tags: HashSet<String> = {
                let mut stmt =
                    conn.prepare("SELECT tag FROM tags WHERE project_id = ?1 AND task_id = ?2")?;
                let rows = stmt
                    .query_map(params![project_id, id], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<HashSet<_>>>()?;
                rows
            };
            let files: HashSet<String> = {
                let mut stmt = conn.prepare(
                    "SELECT file FROM task_sources WHERE project_id = ?1 AND task_id = ?2",
                )?;
                let rows = stmt
                    .query_map(params![project_id, id], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<HashSet<_>>>()?;
                rows
            };
            out.push((
                id,
                SimInput {
                    title,
                    body,
                    files,
                    tags,
                },
            ));
        }
        Ok(out)
    }

    /// Score every task pair and return those at or above *threshold*,
    /// highest score first, capped at *limit*.
    ///
    /// `include_archived = false` restricts the comparison to live tasks.
    pub fn find_duplicates(
        &self,
        project_id: i64,
        cfg: &SimConfig,
        threshold: f64,
        limit: usize,
        include_archived: bool,
    ) -> Result<Vec<DuplicatePair>> {
        let inputs = self.load_sim_inputs(project_id, include_archived)?;
        let mut pairs = Vec::new();
        for i in 0..inputs.len() {
            for j in (i + 1)..inputs.len() {
                let (id_a, a) = &inputs[i];
                let (id_b, b) = &inputs[j];
                if !crate::similarity::is_candidate(a, b) {
                    continue;
                }
                let breakdown = crate::similarity::similarity_breakdown(a, b, cfg);
                if breakdown.score >= threshold {
                    pairs.push(DuplicatePair {
                        score: breakdown.score,
                        title_sim: breakdown.title_sim,
                        body_sim: breakdown.body_sim,
                        bonus: breakdown.bonus,
                        a: id_a.clone(),
                        b: id_b.clone(),
                        same_file: !a.files.is_disjoint(&b.files),
                    });
                }
            }
        }
        pairs.sort_by(|x, y| {
            y.score
                .partial_cmp(&x.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| x.a.cmp(&y.a))
                .then_with(|| x.b.cmp(&y.b))
        });
        pairs.truncate(limit);
        Ok(pairs)
    }

    /// Open tasks (or the given statuses) with the `ready` four-tier order and
    /// the effective `blocked` flag (own + ancestor-inherited blockers/manual).
    pub fn list_rows(
        &self,
        project_id: i64,
        statuses: &[String],
        now: &str,
        ready: bool,
        tags: &[String],
    ) -> Result<Vec<ListRow>> {
        let conn = self.lock();
        let sql = list_sql(statuses.len(), ready, tags.len());
        let mut bound: Vec<Box<dyn rusqlite::ToSql>> =
            vec![Box::new(project_id), Box::new(now.to_string())];
        for status in statuses {
            bound.push(Box::new(status.clone()));
        }
        for tag in tags {
            bound.push(Box::new(tag.clone()));
        }
        let refs: Vec<&dyn rusqlite::ToSql> = bound.iter().map(|b| b.as_ref()).collect();
        let mut out = {
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(refs.as_slice(), |r| {
                Ok(ListRow {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    status: r.get(2)?,
                    priority: r.get(3)?,
                    version: r.get(4)?,
                    blocked: r.get::<_, i64>(5)? != 0,
                    deferred: r.get::<_, i64>(6)? != 0,
                    tags: Vec::new(),
                })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        for row in out.iter_mut() {
            row.tags = fetch_tags(&conn, project_id, &row.id)?;
        }
        Ok(out)
    }

    /// The `ai-todo:#<id>` marker in a task's first note, if any (for
    /// `list --with-source-ref`).
    pub fn source_ref(&self, project_id: i64, task_id: &str) -> Result<Option<String>> {
        let conn = self.lock();
        let body: Option<String> = conn
            .query_row(
                "SELECT body FROM notes WHERE project_id = ?1 AND task_id = ?2 ORDER BY id LIMIT 1",
                params![project_id, task_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(body.as_deref().and_then(extract_source_ref))
    }

    /// The tsumugi task whose first note carries `ai-todo:#<id>`, if any
    /// (the inverse of [`source_ref`](Self::source_ref)).
    pub fn resolve_ai_todo(&self, project_id: i64, ai_todo_id: &str) -> Result<Option<String>> {
        let want = format!("ai-todo:#{ai_todo_id}");
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT task_id, body FROM notes
              WHERE project_id = ?1 AND body LIKE '%ai-todo:#%'
              ORDER BY id",
        )?;
        let rows = stmt.query_map(params![project_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (task_id, body) = row?;
            if extract_source_ref(&body).as_deref() == Some(want.as_str()) {
                return Ok(Some(task_id));
            }
        }
        Ok(None)
    }

    /// `EXPLAIN QUERY PLAN` for the `list` query (proves index use).
    pub fn list_query_plan(
        &self,
        project_id: i64,
        statuses: &[String],
        now: &str,
        ready: bool,
        tags: &[String],
    ) -> Result<Vec<String>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(&format!(
            "EXPLAIN QUERY PLAN {}",
            list_sql(statuses.len(), ready, tags.len())
        ))?;
        let mut bound: Vec<Box<dyn rusqlite::ToSql>> =
            vec![Box::new(project_id), Box::new(now.to_string())];
        for status in statuses {
            bound.push(Box::new(status.clone()));
        }
        for tag in tags {
            bound.push(Box::new(tag.clone()));
        }
        let refs: Vec<&dyn rusqlite::ToSql> = bound.iter().map(|b| b.as_ref()).collect();
        let rows = stmt
            .query_map(refs.as_slice(), |r| r.get::<_, String>(3))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// The task's source references (`file`, optional `line`).
    pub fn task_sources(
        &self,
        project_id: i64,
        task_id: &str,
    ) -> Result<Vec<(String, Option<i64>)>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT file, line FROM task_sources
              WHERE project_id = ?1 AND task_id = ?2 ORDER BY file, line",
        )?;
        let rows = stmt
            .query_map(params![project_id, task_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Whether the task is effectively blocked (own + ancestor-inherited).
    pub fn is_blocked(&self, project_id: i64, task_id: &str, now: &str) -> Result<bool> {
        let conn = self.lock();
        let sql = format!(
            "{cte}
             SELECT (EXISTS (SELECT 1 FROM open_blocker ob WHERE ob.tid = ?3)
                      OR EXISTS (SELECT 1 FROM manual_block mb WHERE mb.tid = ?3))",
            cte = ready_cte()
        );
        let blocked: i64 = conn.query_row(&sql, params![project_id, now, task_id], |r| r.get(0))?;
        Ok(blocked != 0)
    }

    /// Read-only: validate a merge and capture everything `commit` will need.
    ///
    /// Capturing `merged_from_*` here (not at commit) prevents saving `'merged'`
    /// as the previous status.
    pub fn merge_materials(
        &self,
        project_id: i64,
        keep_id: &str,
        merge_ids: &[String],
        due_policy: DuePolicy,
        priority_policy: PriorityPolicy,
    ) -> Result<MergeMaterials> {
        if merge_ids.is_empty() {
            bail!("merge_ids must not be empty");
        }
        if merge_ids.iter().any(|id| id == keep_id) {
            bail!("keep_id {keep_id} must not appear in merge_ids");
        }
        let conn = self.lock();
        let keep = self
            .fetch_row(&conn, project_id, keep_id)?
            .ok_or_else(|| anyhow!("keep task #{keep_id} not found"))?;
        if keep.status == "merged" || keep.deleted_at.is_some() {
            bail!("keep task #{keep_id} is merged or deleted");
        }
        for id in merge_ids {
            if is_descendant(&conn, project_id, keep_id, id)? {
                bail!("#{keep_id} is a descendant of #{id}; merge #{id} into #{keep_id} instead");
            }
        }

        // Capture the versions now; `merge_apply` re-checks them in its
        // transaction (the plan is advisory, the commit is authoritative).
        let mut versions: Vec<(String, i64)> = Vec::with_capacity(merge_ids.len() + 1);
        for id in std::iter::once(keep_id).chain(merge_ids.iter().map(String::as_str)) {
            let version: i64 = conn.query_row(
                "SELECT version FROM tasks WHERE project_id = ?1 AND id = ?2",
                params![project_id, id],
                |r| r.get(0),
            )?;
            versions.push((id.to_string(), version));
        }

        let keep_title = row_title(&conn, project_id, keep_id)?;
        let keep_tags: HashSet<String> = fetch_tags(&conn, project_id, keep_id)?
            .into_iter()
            .collect();

        let mut sources = Vec::new();
        let mut notes_count = 0usize;
        let mut children = Vec::new();
        let mut tags_add: Vec<String> = Vec::new();
        let mut aliases = Vec::new();
        let mut from_status = Vec::new();
        let mut from_parent = Vec::new();
        let mut from_sort = Vec::new();
        let mut merged_due: Vec<(String, String)> = Vec::new();
        let mut merged_priority: Vec<String> = Vec::new();

        for id in merge_ids {
            let row = self
                .fetch_row(&conn, project_id, id)?
                .ok_or_else(|| anyhow!("merge task #{id} not found"))?;
            if row.status == "merged" || row.deleted_at.is_some() {
                bail!("merge task #{id} is already merged or deleted");
            }
            let title = row_title(&conn, project_id, id)?;
            from_status.push((id.clone(), row.status.clone()));
            from_parent.push((id.clone(), row.parent_id.clone()));
            from_sort.push((id.clone(), row.id_sort.clone()));
            aliases.push(crate::similarity::normalize(&title));

            let mut stmt = conn.prepare(
                "SELECT file, line, kind, hash FROM task_sources
                  WHERE project_id = ?1 AND task_id = ?2",
            )?;
            sources.extend(
                stmt.query_map(params![project_id, id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })?
                .collect::<rusqlite::Result<Vec<(String, Option<i64>, String, String)>>>()?,
            );

            notes_count += conn.query_row(
                "SELECT COUNT(*) FROM notes WHERE project_id = ?1 AND task_id = ?2",
                params![project_id, id],
                |r| r.get::<_, i64>(0),
            )? as usize;

            let mut stmt = conn.prepare(
                "SELECT id, title FROM tasks WHERE project_id = ?1 AND parent_id = ?2 ORDER BY id_sort",
            )?;
            let kids = stmt
                .query_map(params![project_id, id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<(String, String)>>>()?;
            for (child, child_title) in kids {
                let new_sort = format!(
                    "{}.{}",
                    keep.id_sort,
                    crate::migrations::id_sort_key(last_segment(&child))
                );
                children.push((child, child_title, new_sort));
            }

            for tag in fetch_tags(&conn, project_id, id)? {
                if !keep_tags.contains(&tag) && !tags_add.contains(&tag) {
                    tags_add.push(tag);
                }
            }

            if let Some(due) = &row.due {
                merged_due.push((due.clone(), id.clone()));
            }
            merged_priority.push(row.priority.clone());
        }

        // due result + provenance
        let (due_result, due_from) = match due_policy {
            DuePolicy::Keep => (keep.due.clone(), None),
            DuePolicy::Earliest | DuePolicy::Latest => {
                let earliest = matches!(due_policy, DuePolicy::Earliest);
                let mut best: Option<(String, String)> = None;
                for (due, id) in &merged_due {
                    best = match best {
                        None => Some((due.clone(), id.clone())),
                        Some((cur, cur_id)) => {
                            if if earliest { due < &cur } else { due > &cur } {
                                Some((due.clone(), id.clone()))
                            } else {
                                Some((cur, cur_id))
                            }
                        }
                    };
                }
                let mut result = keep.due.clone();
                let mut from = None;
                if let Some((due, id)) = best {
                    let take = match &result {
                        None => true,
                        Some(cur) => {
                            if earliest {
                                &due < cur
                            } else {
                                &due > cur
                            }
                        }
                    };
                    if take {
                        result = Some(due);
                        from = Some(id);
                    }
                }
                (result, from)
            }
        };

        let priority_result = match priority_policy {
            PriorityPolicy::Keep => keep.priority.clone(),
            PriorityPolicy::Max => {
                let mut best = keep.priority.clone();
                for priority in &merged_priority {
                    if priority_rank(priority) < priority_rank(&best) {
                        best = priority.clone();
                    }
                }
                best
            }
        };

        Ok(MergeMaterials {
            project_id,
            keep_id: keep_id.to_string(),
            keep_title,
            keep_sort: keep.id_sort.clone(),
            keep_due: keep.due.clone(),
            keep_priority: keep.priority.clone(),
            merge_ids: merge_ids.to_vec(),
            due_policy,
            priority_policy,
            sources,
            notes_count,
            children,
            tags_add,
            due_result,
            due_from,
            priority_result,
            aliases,
            from_status,
            from_parent,
            from_sort,
            versions,
            now: now_iso(),
        })
    }

    /// Apply captured merge materials (single transaction; re-validates).
    pub fn merge_apply(&self, materials: &MergeMaterials) -> Result<usize> {
        let project_id = materials.project_id;
        let mut guard = self.lock();
        let tx = guard.transaction_with_behavior(TransactionBehavior::Immediate)?;

        // Re-validate inside the transaction (plan-to-commit drift).
        match self.fetch_row(&tx, project_id, &materials.keep_id)? {
            Some(row) if row.status != "merged" && row.deleted_at.is_none() => {}
            _ => bail!(
                "keep task #{} is merged, deleted, or missing",
                materials.keep_id
            ),
        }
        for id in &materials.merge_ids {
            match self.fetch_row(&tx, project_id, id)? {
                Some(row) if row.status != "merged" && row.deleted_at.is_none() => {}
                _ => bail!("merge task #{id} is already merged, deleted, or missing"),
            }
        }
        // Version re-check: a plan-to-commit drift is a VERSION_CONFLICT, not a
        // silent merge onto a newer row.
        for (id, expected) in &materials.versions {
            let actual: Option<i64> = tx
                .query_row(
                    "SELECT version FROM tasks WHERE project_id = ?1 AND id = ?2",
                    params![project_id, id],
                    |r| r.get(0),
                )
                .optional()?;
            match actual {
                Some(actual) if actual == *expected => {}
                Some(actual) => {
                    return Err(coded(
                        "VERSION_CONFLICT",
                        format!("#{id} changed: expected version {expected}, found {actual}"),
                    ))
                }
                None => return Err(coded("VERSION_CONFLICT", format!("#{id} disappeared"))),
            }
        }

        // 1. reparent children (using captured sort keys).
        for (child, _title, new_sort) in &materials.children {
            tx.execute(
                "UPDATE tasks SET parent_id = ?1, id_sort = ?2, version = version + 1
                  WHERE project_id = ?3 AND id = ?4",
                params![materials.keep_id, new_sort, project_id, child],
            )?;
            recompute_subtree(&tx, project_id, child)?;
        }

        // 2. move sources (from the captured rows).
        let mut moved = 0usize;
        for (file, line, kind, hash) in &materials.sources {
            moved += tx.execute(
                "INSERT OR IGNORE INTO task_sources
                     (project_id, task_id, file, line, kind, hash, last_seen)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    project_id,
                    materials.keep_id,
                    file,
                    line,
                    kind,
                    hash,
                    materials.now
                ],
            )?;
        }
        for id in &materials.merge_ids {
            tx.execute(
                "DELETE FROM task_sources WHERE project_id = ?1 AND task_id = ?2",
                params![project_id, id],
            )?;
            // 3. notes, prefixed with the source task.
            tx.execute(
                "INSERT INTO notes(project_id, task_id, body, created_at)
                 SELECT project_id, ?1, '[from #' || task_id || '] ' || body, created_at
                   FROM notes WHERE project_id = ?2 AND task_id = ?3",
                params![materials.keep_id, project_id, id],
            )?;
            tx.execute(
                "DELETE FROM notes WHERE project_id = ?1 AND task_id = ?2",
                params![project_id, id],
            )?;
            // 4. tags (union).
            tx.execute(
                "INSERT OR IGNORE INTO tags(project_id, task_id, tag)
                 SELECT project_id, ?1, tag FROM tags WHERE project_id = ?2 AND task_id = ?3",
                params![materials.keep_id, project_id, id],
            )?;
            tx.execute(
                "DELETE FROM tags WHERE project_id = ?1 AND task_id = ?2",
                params![project_id, id],
            )?;
        }

        // 5. mark merged with the captured previous state.
        for id in &materials.merge_ids {
            let old_status = materials
                .from_status
                .iter()
                .find(|(mid, _)| mid == id)
                .map(|(_, status)| status.clone())
                .unwrap_or_else(|| "todo".to_string());
            let old_parent = materials
                .from_parent
                .iter()
                .find(|(mid, _)| mid == id)
                .and_then(|(_, parent)| parent.clone());
            let old_sort = materials
                .from_sort
                .iter()
                .find(|(mid, _)| mid == id)
                .map(|(_, sort)| sort.clone())
                .unwrap_or_else(|| crate::migrations::id_sort_key(id));
            tx.execute(
                "UPDATE tasks SET status = 'merged', merged_into = ?1,
                    merged_from_status = ?2, merged_from_parent = ?3, merged_from_sort = ?4,
                    archived_reason = COALESCE(archived_reason, 'superseded'),
                    forced_why = NULL,
                    updated_at = ?5, version = version + 1
                  WHERE project_id = ?6 AND id = ?7",
                params![
                    materials.keep_id,
                    old_status,
                    old_parent,
                    old_sort,
                    materials.now,
                    project_id,
                    id
                ],
            )?;
        }

        // 6. aliases.
        for alias in &materials.aliases {
            if !alias.is_empty() {
                tx.execute(
                    "INSERT OR IGNORE INTO task_aliases(project_id, alias, task_id) VALUES(?1, ?2, ?3)",
                    params![project_id, alias, materials.keep_id],
                )?;
            }
        }

        // 7. reconcile keep's priority / due.
        if materials.priority_policy == PriorityPolicy::Max {
            tx.execute(
                "UPDATE tasks SET priority = ?1, version = version + 1, updated_at = ?2
                  WHERE project_id = ?3 AND id = ?4",
                params![
                    materials.priority_result,
                    materials.now,
                    project_id,
                    materials.keep_id
                ],
            )?;
        }
        if materials.due_result != materials.keep_due {
            tx.execute(
                "UPDATE tasks SET due = ?1, version = version + 1, updated_at = ?2
                  WHERE project_id = ?3 AND id = ?4",
                params![
                    materials.due_result,
                    materials.now,
                    project_id,
                    materials.keep_id
                ],
            )?;
        }

        // 8. recompute blocked state for the merged tasks (their dependents are
        // found by the reverse closure), the re-parented children (their
        // ancestor chain changed), and the keep task.
        let mut seeds: Vec<String> = materials.merge_ids.clone();
        seeds.extend(materials.children.iter().map(|(child, _, _)| child.clone()));
        seeds.push(materials.keep_id.clone());
        let outcome = recompute_seeds(&tx, project_id, &seeds, self.logging_on(), &materials.now)?;
        self.note_recompute(&outcome);

        // 9. activity.
        self.log(
            &tx,
            project_id,
            Some(&materials.keep_id),
            "merge",
            None,
            None,
            Some(&materials.merge_ids.join(",")),
        )?;
        touch_project(&tx, project_id, &materials.now)?;
        tx.commit()?;
        Ok(moved)
    }

    /// Merge *merge_ids* into *keep_id* (spec 3.1). `dry_run` computes the
    /// report without committing.
    pub fn merge_tasks(
        &self,
        project_id: i64,
        keep_id: &str,
        merge_ids: &[String],
        due_policy: DuePolicy,
        priority_policy: PriorityPolicy,
        dry_run: bool,
    ) -> Result<MergeReport> {
        let materials =
            self.merge_materials(project_id, keep_id, merge_ids, due_policy, priority_policy)?;
        let moved_sources = if dry_run {
            materials.sources.len()
        } else {
            self.merge_apply(&materials)?
        };
        Ok(MergeReport {
            keep: keep_id.to_string(),
            merged: merge_ids.to_vec(),
            moved_sources,
            dry_run,
        })
    }

    /// Undo a merge (spec 3.1).
    pub fn unmerge(&self, project_id: i64, task_id: &str) -> Result<bool> {
        let mut guard = self.lock();
        let tx = guard.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(row) = self.fetch_row(&tx, project_id, task_id)? else {
            return Ok(false);
        };
        if row.merged_into.is_none() {
            return Ok(false);
        }

        // Restore status: fall back to 'todo' if the stored status is itself
        // 'merged' (a double merge).
        let status = match row.merged_from_status.as_deref() {
            Some(value) if value != "merged" => value.to_string(),
            _ => "todo".to_string(),
        };
        // Restore to the old parent only if it still exists and is live;
        // otherwise fall back to the root.
        let mut parent = row.merged_from_parent.clone();
        if let Some(p) = &parent {
            let live = matches!(
                self.fetch_row(&tx, project_id, p)?,
                Some(r) if r.status != "merged" && r.deleted_at.is_none()
            );
            if !live {
                parent = None;
            }
        }
        let sort = if parent.is_none() {
            crate::migrations::id_sort_key(task_id)
        } else {
            row.merged_from_sort
                .clone()
                .unwrap_or_else(|| crate::migrations::id_sort_key(task_id))
        };

        tx.execute(
            "UPDATE tasks SET status = ?1, parent_id = ?2, id_sort = ?3,
                merged_into = NULL, merged_from_status = NULL,
                merged_from_parent = NULL, merged_from_sort = NULL,
                archived_reason = NULL, superseded_by = NULL,
                updated_at = ?4, version = version + 1
              WHERE project_id = ?5 AND id = ?6",
            params![status, parent, sort, now_iso(), project_id, task_id],
        )?;
        recompute_subtree(&tx, project_id, task_id)?;
        self.log(&tx, project_id, Some(task_id), "unmerge", None, None, None)?;
        touch_project(&tx, project_id, &now_iso())?;
        tx.commit()?;
        Ok(true)
    }

    fn fetch_row(
        &self,
        conn: &Connection,
        project_id: i64,
        task_id: &str,
    ) -> Result<Option<RowLite>> {
        Ok(conn
            .query_row(
                "SELECT status, priority, due, parent_id, id_sort, deleted_at, merged_into,
                        merged_from_status, merged_from_parent, merged_from_sort
                   FROM tasks WHERE project_id = ?1 AND id = ?2",
                params![project_id, task_id],
                |r| {
                    Ok(RowLite {
                        status: r.get(0)?,
                        priority: r.get(1)?,
                        due: r.get(2)?,
                        parent_id: r.get(3)?,
                        id_sort: r.get(4)?,
                        deleted_at: r.get(5)?,
                        merged_into: r.get(6)?,
                        merged_from_status: r.get(7)?,
                        merged_from_parent: r.get(8)?,
                        merged_from_sort: r.get(9)?,
                    })
                },
            )
            .optional()?)
    }

    // ---------------------------------------------------------------- //
    // dependencies (blockers) & ready
    // ---------------------------------------------------------------- //
    /// Blockers of *task_id* whose own status is still open (ids only).
    pub fn unresolved_blockers(&self, project_id: i64, task_id: &str) -> Result<Vec<String>> {
        Ok(self
            .unresolved_blockers_detailed(project_id, task_id)?
            .into_iter()
            .map(|(id, _)| id)
            .collect())
    }

    /// Effective unresolved blockers of *task_id* as `(id, inherited)`.
    pub fn unresolved_blockers_detailed(
        &self,
        project_id: i64,
        task_id: &str,
    ) -> Result<Vec<(String, bool)>> {
        let conn = self.lock();
        unresolved_blockers_conn(&conn, project_id, task_id)
    }

    /// Predict the `blocked`/`todo` transitions for *seeds* and their
    /// descendants without writing (used by dry-run output). Returns
    /// `(task_id, old_status, new_status)`.
    /// Simulate the blocked/todo recompute without writing. Returns
    /// `(task_id, old_status, new_status)` for every task whose state would
    /// change, including descendants. Used by dry-run output so it matches the
    /// rows `apply` will actually change.
    /// Resolve the reverse dependency closure for *seeds* (see
    /// [`crate::closure::reverse_closure`]).
    pub fn resolve_closure(
        &self,
        project_id: i64,
        seeds: &[String],
    ) -> Result<crate::closure::Closure> {
        let conn = self.lock();
        crate::closure::reverse_closure(&conn, project_id, seeds)
    }

    /// Recompute every live task's blocked/todo state (recovery path for a
    /// truncated closure). Returns `(evaluated, changed, truncated)`.
    pub fn recompute_all(&self, project_id: i64) -> Result<(usize, usize, bool)> {
        let mut guard = self.lock();
        let tx = guard.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ids = {
            let mut stmt = tx.prepare(
                "SELECT id FROM tasks WHERE project_id = ?1 AND deleted_at IS NULL
                  ORDER BY id_sort, id",
            )?;
            let rows = stmt
                .query_map(params![project_id], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        let closure = crate::closure::reverse_closure(&tx, project_id, &ids)?;
        let ts = now_iso();
        let outcome = recompute_blocked_states(&tx, project_id, &closure, true, &ts)?;
        tx.commit()?;
        drop(guard);
        self.note_recompute(&outcome);
        Ok((outcome.evaluated, outcome.changed, outcome.truncated))
    }

    /// Simulate the blocked/todo recompute without writing. Returns
    /// `(task_id, old_status, new_status)` for every task whose state would
    /// change. The candidate set is exactly *closure* (resolved at plan time),
    /// so a dry run and the commit see the same rows.
    pub fn simulate_blocked_changes(
        &self,
        project_id: i64,
        closure: &crate::closure::Closure,
        overlay: &BlockedOverlay,
    ) -> Result<Vec<(String, String, String)>> {
        let conn = self.lock();
        simulate_blocked_changes_conn(&conn, project_id, closure, overlay)
    }

    /// True when *task_id* or any ancestor is manually blocked.
    pub fn effective_manual_block(&self, project_id: i64, task_id: &str) -> Result<bool> {
        let conn = self.lock();
        effective_manual_block(&conn, project_id, task_id)
    }

    /// The manual-block flag for *task_id* (`None` when the task is missing).
    pub fn blocked_manual(&self, project_id: i64, task_id: &str) -> Result<Option<bool>> {
        let conn = self.lock();
        Ok(conn
            .query_row(
                "SELECT blocked_manual FROM tasks WHERE project_id = ?1 AND id = ?2",
                params![project_id, task_id],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
            .map(|v| v != 0))
    }

    /// Live tasks that name *blocker_id* as a blocker (read-only).
    pub fn direct_dependents(&self, project_id: i64, blocker_id: &str) -> Result<Vec<String>> {
        let conn = self.lock();
        direct_dependents(&conn, project_id, blocker_id)
    }

    /// All direct blockers of a task (raw edges, not only unresolved ones).
    pub fn blockers_of(&self, project_id: i64, task_id: &str) -> Result<Vec<String>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT blocker_id FROM task_blockers
              WHERE project_id = ?1 AND task_id = ?2 ORDER BY blocker_id",
        )?;
        let rows = stmt
            .query_map(params![project_id, task_id], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// The status of a task, or `None` if it does not exist.
    pub fn task_status(&self, project_id: i64, id: &str) -> Result<Option<String>> {
        let conn = self.lock();
        Ok(conn
            .query_row(
                "SELECT status FROM tasks WHERE project_id = ?1 AND id = ?2",
                params![project_id, id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Informational `relates` links of a task as `(related_project_id, related_id)`.
    pub fn relations(&self, project_id: i64, task_id: &str) -> Result<Vec<(i64, String)>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT related_project_id, related_id FROM task_relations
              WHERE project_id = ?1 AND task_id = ?2
              ORDER BY related_project_id, related_id",
        )?;
        let rows = stmt
            .query_map(params![project_id, task_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Add dependency edges, rejecting self-references, cycles, cross-project
    /// blockers, and merged/deleted endpoints. One activity row per edge.
    pub fn add_blockers(&self, project_id: i64, task_id: &str, blockers: &[String]) -> Result<()> {
        let mut guard = self.lock();
        let tx = guard.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for blocker in blockers {
            let blocker = clean_ref(blocker);
            add_blocker(&tx, project_id, task_id, &blocker)?;
            log_relation(&tx, project_id, task_id, "blockers_add", &blocker)?;
        }
        if !blockers.is_empty() {
            let ts = now_iso();
            let seed = task_id.to_string();
            let outcome = recompute_seeds(
                &tx,
                project_id,
                std::slice::from_ref(&seed),
                self.logging_on(),
                &ts,
            )?;
            self.note_recompute(&outcome);
        }
        tx.commit()?;
        Ok(())
    }

    /// Remove dependency edges. One activity row per edge.
    pub fn remove_blockers(
        &self,
        project_id: i64,
        task_id: &str,
        blockers: &[String],
    ) -> Result<()> {
        let mut guard = self.lock();
        let tx = guard.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for blocker in blockers {
            let blocker = clean_ref(blocker);
            tx.execute(
                "DELETE FROM task_blockers
                  WHERE project_id = ?1 AND task_id = ?2 AND blocker_id = ?3",
                params![project_id, task_id, blocker],
            )?;
            log_relation(&tx, project_id, task_id, "blockers_remove", &blocker)?;
        }
        if !blockers.is_empty() {
            let ts = now_iso();
            let seed = task_id.to_string();
            let outcome = recompute_seeds(
                &tx,
                project_id,
                std::slice::from_ref(&seed),
                self.logging_on(),
                &ts,
            )?;
            self.note_recompute(&outcome);
        }
        tx.commit()?;
        Ok(())
    }

    /// Tasks that are `todo`, live, and have no unresolved *effective* blocker
    /// (direct or inherited from an ancestor) and are not deferred. The
    /// recursive CTE is expanded once for the whole project and reused via
    /// `open_blocker`/`manual_block`, so there is no per-row correlated
    /// subquery. `defer_until` is **not** inherited from a parent.
    pub fn ready_tasks(&self, project_id: i64, limit: usize) -> Result<Vec<Task>> {
        Ok(self
            .ready_rows(project_id, limit, false)?
            .into_iter()
            .map(|row| row.task)
            .collect())
    }

    /// Like [`Store::ready_tasks`], but each row carries whether it is
    /// deferred, and `include_deferred` decides whether deferred tasks are
    /// returned at all.
    pub fn ready_rows(
        &self,
        project_id: i64,
        limit: usize,
        include_deferred: bool,
    ) -> Result<Vec<ReadyRow>> {
        self.ready_rows_at(
            project_id,
            limit,
            include_deferred,
            false,
            &crate::models::now_iso(),
        )
    }

    /// Like [`Store::ready_rows`], but with an explicit `now` and `sort_by_id`
    /// so callers (and tests) control the defer boundary and the order. The
    /// query layer never reads the clock.
    pub fn ready_rows_at(
        &self,
        project_id: i64,
        limit: usize,
        include_deferred: bool,
        sort_by_id: bool,
        now: &str,
    ) -> Result<Vec<ReadyRow>> {
        let conn = self.lock();
        let sql = ready_sql(include_deferred, sort_by_id);
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt
            .query_map(params![project_id, now, limit as i64], row_to_ready)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for row in rows.iter_mut() {
            row.task.tags = fetch_tags(&conn, project_id, &row.task.id)?;
            row.task.notes = fetch_notes(&conn, project_id, &row.task.id)?;
        }
        Ok(rows)
    }

    /// `EXPLAIN QUERY PLAN` for the ready query (used to prove there is no
    /// per-row correlated subquery and that the defer index is used).
    pub fn ready_query_plan(&self, project_id: i64) -> Result<Vec<String>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {}", ready_sql(false, false)))?;
        let rows = stmt
            .query_map(params![project_id, "9999", 50i64], |r| {
                r.get::<_, String>(3)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// The ancestor chain of *task_id* (nearest first, excluding itself),
    /// depth-limited like the closure. Used to build `ready --include-parents`
    /// context rows.
    pub fn ancestor_ids(&self, project_id: i64, task_id: &str) -> Result<Vec<String>> {
        let conn = self.lock();
        ancestor_ids_conn(&conn, project_id, task_id)
    }

    /// The four-tier sort key of a task (B6-1):
    /// `(rank, defer_is_null, effective_defer, priority_rank, id_sort)`.
    pub fn tier_key(&self, project_id: i64, id: &str, now: &str) -> Result<TierKey> {
        let conn = self.lock();
        tier_key(&conn, project_id, id, now)
    }

    /// The reasons a task is not ready, ordered by the B6-1 sort key of the
    /// referenced task (upstream first). Empty means the task is ready.
    pub fn why_for(&self, project_id: i64, task_id: &str, now: &str) -> Result<Vec<WhyReason>> {
        let conn = self.lock();
        why_for(&conn, project_id, task_id, now)
    }

    /// Tasks that would become ready if *task_id* were completed.
    pub fn unblocks(&self, project_id: i64, task_id: &str, now: &str) -> Result<(Vec<Task>, bool)> {
        let conn = self.lock();
        unblocks(&conn, project_id, task_id, now)
    }

    /// The effective defer of a task: the MAX of its own and its ancestors'
    /// `defer_until` (B6-3). Derived, never written back.
    pub fn effective_defer(&self, project_id: i64, task_id: &str) -> Result<Option<String>> {
        let conn = self.lock();
        effective_defer(&conn, project_id, task_id)
    }

    /// The longest dependency chain of remaining work (B8).
    pub fn critical_path(&self, project_id: i64) -> Result<CriticalPath> {
        let conn = self.lock();
        critical_path(&conn, project_id)
    }

    /// The longest dependency chain across every project (B9-2). Ties are
    /// broken by the lexicographically smallest id_sort sequence.
    pub fn critical_path_all(&self) -> Result<CriticalPath> {
        let conn = self.lock();
        let projects: Vec<i64> = {
            let mut stmt = conn.prepare("SELECT id FROM projects ORDER BY id")?;
            let rows = stmt
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        let mut best: Option<CriticalPath> = None;
        let mut truncated = false;
        for pid in projects {
            let cp = critical_path(&conn, pid)?;
            truncated |= cp.truncated;
            let replace = match &best {
                None => true,
                Some(current) => better_path(&cp, current, &conn, pid, current.project_id)?,
            };
            if replace {
                best = Some(cp);
            }
        }
        match best {
            Some(mut cp) => {
                cp.truncated |= truncated;
                Ok(cp)
            }
            None => Ok(CriticalPath {
                project_id: 0,
                path: Vec::new(),
                length: 0,
                truncated: false,
                reason: Some("EMPTY"),
            }),
        }
    }

    /// Graph data for one project (B9-1).
    pub fn graph(
        &self,
        project_id: i64,
        depth: u8,
        max_nodes: usize,
        include_terminal: bool,
    ) -> Result<(crate::graph::GraphProject, bool)> {
        let conn = self.lock();
        graph_project(&conn, project_id, depth, max_nodes, include_terminal)
    }

    /// Graph data for every project (B9-1 `--all-projects`).
    pub fn graph_all(
        &self,
        depth: u8,
        max_nodes: usize,
        include_terminal: bool,
    ) -> Result<(Vec<crate::graph::GraphProject>, bool)> {
        let conn = self.lock();
        let projects: Vec<i64> = {
            let mut stmt = conn.prepare("SELECT id FROM projects ORDER BY id")?;
            let rows = stmt
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        let mut out = Vec::new();
        let mut truncated = false;
        for pid in projects {
            let (project, cut) = graph_project(&conn, pid, depth, max_nodes, include_terminal)?;
            truncated |= cut;
            if !project.nodes.is_empty() {
                out.push(project);
            }
        }
        Ok((out, truncated))
    }

    /// Every effective blocker edge: `(task_id, blocker_id, inherited)` where
    /// `inherited` is true when the blocker comes from an ancestor.
    pub fn effective_blockers(&self, project_id: i64) -> Result<Vec<(String, String, bool)>> {
        let conn = self.lock();
        let sql = format!(
            "{}
             SELECT task_id, blocker_id, MIN(inherited)
               FROM effective GROUP BY task_id, blocker_id",
            effective_cte(crate::closure::RECOMPUTE_MAX_DEPTH)
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt
            .query_map(params![project_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)? != 0,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    // ---------------------------------------------------------------- //
    // statistics
    // ---------------------------------------------------------------- //
    pub fn stats(&self, project_id: i64) -> Result<Stats> {
        let conn = self.lock();
        let by_status = collect_counts(
            &conn,
            "SELECT status, COUNT(*) FROM tasks
              WHERE project_id = ?1 AND deleted_at IS NULL GROUP BY status",
            project_id,
        )?;
        let open_by_priority = collect_counts(
            &conn,
            "SELECT priority, COUNT(*) FROM tasks
              WHERE project_id = ?1 AND deleted_at IS NULL
                AND status NOT IN ('done','archived') GROUP BY priority",
            project_id,
        )?;
        let mut tags = Vec::new();
        {
            let mut stmt = conn.prepare(
                "SELECT tag, COUNT(*) AS n FROM tags
                  WHERE project_id = ?1
                    AND task_id IN (SELECT id FROM tasks WHERE project_id = ?1 AND deleted_at IS NULL)
                  GROUP BY tag ORDER BY n DESC, tag",
            )?;
            let rows = stmt.query_map([project_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })?;
            for row in rows {
                let (tag, count) = row?;
                tags.push((tag, count));
            }
        }
        let deleted: i64 = conn.query_row(
            "SELECT COUNT(*) FROM tasks WHERE project_id = ?1 AND deleted_at IS NOT NULL",
            [project_id],
            |r| r.get(0),
        )?;

        let total: i64 = by_status.values().sum();
        let open = OPEN_STATUSES
            .iter()
            .map(|s| by_status.get(*s).copied().unwrap_or(0))
            .sum();
        Ok(Stats {
            total,
            open,
            done: by_status.get("done").copied().unwrap_or(0),
            archived: by_status.get("archived").copied().unwrap_or(0),
            deleted,
            by_status,
            open_by_priority,
            tags,
        })
    }
}

// ---------------------------------------------------------------------- //
// helpers
// ---------------------------------------------------------------------- //
fn row_to_task(row: &rusqlite::Row<'_>) -> rusqlite::Result<Task> {
    task_from_row(row)
}

/// A `ready` row: the task plus whether it is currently deferred.
pub struct ReadyRow {
    pub task: Task,
    pub deferred: bool,
}

/// One reason a task is not ready (`ready --why`, `get_task.why`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct WhyReason {
    pub code: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// Set only for `FORCED`: the reason the start was forced.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl WhyReason {
    fn new(code: &'static str, task_id: Option<String>) -> Self {
        Self {
            code,
            task_id,
            reason: None,
        }
    }
}

/// The B6-1 four-tier ordering key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TierKey {
    pub rank: i64,
    pub defer_is_null: bool,
    pub defer: String,
    pub priority: i64,
    pub id_sort: String,
}

impl Ord for TierKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.rank
            .cmp(&other.rank)
            .then(self.defer_is_null.cmp(&other.defer_is_null))
            .then(self.defer.cmp(&other.defer))
            .then(self.priority.cmp(&other.priority))
            .then(self.id_sort.cmp(&other.id_sort))
    }
}

impl PartialOrd for TierKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// Numeric priority rank (matches the ready ORDER BY).
fn tier_priority_rank(priority: &str) -> i64 {
    match priority {
        "urgent" => 0,
        "high" => 1,
        "medium" => 2,
        "low" => 3,
        _ => 9,
    }
}

/// True when a `defer_until` value is strictly in the future of `now`.
fn is_future(defer: Option<&str>, now: &str) -> bool {
    defer.map(|d| d > now).unwrap_or(false)
}

fn row_to_ready(row: &rusqlite::Row<'_>) -> rusqlite::Result<ReadyRow> {
    Ok(ReadyRow {
        task: task_from_row(row)?,
        deferred: row.get::<_, i64>(21)? != 0,
    })
}

fn task_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Task> {
    Ok(Task {
        id: row.get(0)?,
        title: row.get(1)?,
        description: row.get(2)?,
        status: row.get(3)?,
        priority: row.get(4)?,
        due: row.get(5)?,
        assignee: row.get(6)?,
        parent_id: row.get(7)?,
        position: row.get(8)?,
        created_at: row.get(9)?,
        updated_at: row.get(10)?,
        completed_at: row.get(11)?,
        version: row.get(12)?,
        deleted_at: row.get(13)?,
        id_sort: row.get(14)?,
        merged_into: row.get(15)?,
        merged_from_status: row.get(16)?,
        merged_from_parent: row.get(17)?,
        merged_from_sort: row.get(18)?,
        archived_reason: row.get(19)?,
        defer_until: row.get(20)?,
        tags: Vec::new(),
        notes: Vec::new(),
        children: Vec::new(),
    })
}

fn collect_counts(
    conn: &Connection,
    sql: &str,
    project_id: i64,
) -> Result<std::collections::BTreeMap<String, i64>> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map([project_id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
    })?;
    let mut out = std::collections::BTreeMap::new();
    for row in rows {
        let (key, count) = row?;
        out.insert(key, count);
    }
    Ok(out)
}

/// The `list` query (the `ready` four-tier order over a status filter, with
/// the effective `blocked` flag).
fn list_sql(status_count: usize, ready: bool, tag_count: usize) -> String {
    let placeholders = (0..status_count)
        .map(|i| format!("?{}", i + 3))
        .collect::<Vec<_>>()
        .join(", ");
    // `--ready` intersects with the ready set; the guards are shared with
    // `ready_sql`, so the conditions are not transcribed.
    let ready_filter = if ready {
        format!(
            "\n            AND {}\n            AND {}",
            ready_guards("t"),
            ready_defer_guard("t")
        )
    } else {
        String::new()
    };
    // `--tag` filters with one EXISTS per tag (multiple tags AND together).
    let mut tag_filter = String::new();
    for i in 0..tag_count {
        let placeholder = 3 + status_count + i;
        tag_filter.push_str(&format!(
            "\n            AND EXISTS (SELECT 1 FROM tags tg{i}
                    WHERE tg{i}.project_id = t.project_id AND tg{i}.task_id = t.id
                      AND tg{i}.tag = ?{placeholder})"
        ));
    }
    format!(
        "{cte}
         SELECT t.id, t.title, t.status, t.priority, t.version,
                (EXISTS (SELECT 1 FROM open_blocker ob WHERE ob.tid = t.id)
                 OR EXISTS (SELECT 1 FROM manual_block mb WHERE mb.tid = t.id)) AS blocked,
                (e.eff_defer IS NOT NULL) AS deferred
           FROM tasks t
           LEFT JOIN dep_rank r ON r.task_id = t.id
           LEFT JOIN eff e ON e.task_id = t.id
          WHERE t.project_id = ?1 AND t.deleted_at IS NULL
            AND t.status IN ({placeholders}){ready_filter}{tag_filter}
          ORDER BY COALESCE(r.depth, -1),
                   (e.eff_defer IS NULL),
                   e.eff_defer,
                   CASE t.priority WHEN 'urgent' THEN 0 WHEN 'high' THEN 1
                                   WHEN 'medium' THEN 2 WHEN 'low' THEN 3 ELSE 9 END,
                   t.id_sort",
        cte = ready_cte()
    )
}

/// One row of the `list` output.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ListRow {
    pub id: String,
    pub title: String,
    pub status: String,
    pub priority: String,
    pub tags: Vec<String>,
    pub blocked: bool,
    pub deferred: bool,
    pub version: i64,
}

/// Pull `ai-todo:#<id>` from the head of a note body.
fn extract_source_ref(body: &str) -> Option<String> {
    let rest = body.trim_start().strip_prefix("ai-todo:#")?;
    let id: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    if id.is_empty() {
        None
    } else {
        Some(format!("ai-todo:#{id}"))
    }
}

fn fetch_tags(conn: &Connection, project_id: i64, task_id: &str) -> Result<Vec<String>> {
    let mut stmt =
        conn.prepare("SELECT tag FROM tags WHERE project_id = ?1 AND task_id = ?2 ORDER BY tag")?;
    let rows = stmt
        .query_map(params![project_id, task_id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn fetch_notes(conn: &Connection, project_id: i64, task_id: &str) -> Result<Vec<Note>> {
    let mut stmt = conn.prepare(
        "SELECT body, created_at FROM notes WHERE project_id = ?1 AND task_id = ?2 ORDER BY id",
    )?;
    let rows = stmt.query_map(params![project_id, task_id], |r| {
        Ok(Note {
            body: r.get(0)?,
            created_at: r.get(1)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn write_tags(conn: &Connection, project_id: i64, task_id: &str, tags: &[String]) -> Result<()> {
    for tag in tags {
        let normalised = normalise_tag(tag);
        if normalised.is_empty() {
            continue;
        }
        conn.execute(
            "INSERT OR IGNORE INTO tags(project_id, task_id, tag) VALUES(?1, ?2, ?3)",
            params![project_id, task_id, normalised],
        )?;
    }
    Ok(())
}

/// Normalise a tag the way it is stored: trimmed, no leading `#`, lowercase.
///
/// Shared by the writers and `list --tag`, so a filter matches stored tags.
pub fn normalise_tag(tag: &str) -> String {
    tag.trim().trim_start_matches('#').to_lowercase()
}

fn opt_text(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn next_top_id(conn: &Connection, project_id: i64) -> Result<String> {
    // Include soft-deleted rows so ids are never reused.
    let mut stmt =
        conn.prepare("SELECT id FROM tasks WHERE project_id = ?1 AND parent_id IS NULL")?;
    let ids = stmt
        .query_map([project_id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let max = ids
        .iter()
        .filter_map(|id| id.parse::<i64>().ok())
        .max()
        .unwrap_or(0);
    Ok((max + 1).to_string())
}

fn next_child_id(conn: &Connection, project_id: i64, parent_id: &str) -> Result<String> {
    let mut stmt = conn.prepare("SELECT id FROM tasks WHERE project_id = ?1 AND parent_id = ?2")?;
    let existing = stmt
        .query_map(params![project_id, parent_id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<std::collections::HashSet<_>>>()?;
    let mut index = existing.len() + 1;
    loop {
        let candidate = format!("{parent_id}.{index}");
        if !existing.contains(&candidate) {
            return Ok(candidate);
        }
        index += 1;
    }
}

fn next_position(conn: &Connection, project_id: i64, parent_id: Option<&str>) -> Result<i64> {
    let max: Option<i64> = if parent_id.is_none() {
        conn.query_row(
            "SELECT MAX(position) FROM tasks WHERE project_id = ?1 AND parent_id IS NULL",
            [project_id],
            |r| r.get(0),
        )?
    } else {
        conn.query_row(
            "SELECT MAX(position) FROM tasks WHERE project_id = ?1 AND parent_id = ?2",
            params![project_id, parent_id],
            |r| r.get(0),
        )?
    };
    Ok(max.unwrap_or(-1) + 1)
}

/// Whether `file` is inside one of `paths` (everything when `paths` is `None`).
fn in_scope(file: &str, paths: Option<&[String]>) -> bool {
    paths
        .map(|prefixes| {
            prefixes
                .iter()
                .any(|p| file.starts_with(p.trim_end_matches('/')))
        })
        .unwrap_or(true)
}

fn descendant_ids(conn: &Connection, project_id: i64, task_id: &str) -> Result<Vec<String>> {
    let mut all = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    seen.insert(task_id.to_string());
    let mut frontier = vec![task_id.to_string()];
    while !frontier.is_empty() {
        let placeholders = (1..=frontier.len())
            .map(|i| format!("?{}", i + 1))
            .collect::<Vec<_>>()
            .join(",");
        let sql =
            format!("SELECT id FROM tasks WHERE project_id = ?1 AND parent_id IN ({placeholders})");
        let mut stmt = conn.prepare(&sql)?;
        let mut args: Vec<&dyn rusqlite::ToSql> = vec![&project_id];
        for id in &frontier {
            args.push(id);
        }
        let next: Vec<String> = stmt
            .query_map(args.as_slice(), |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            // A corrupted parent cycle must not make this walk forever.
            .filter(|id| seen.insert(id.clone()))
            .collect();
        all.extend(next.clone());
        frontier = next;
    }
    Ok(all)
}

/// Live tasks that name *blocker_id* as a blocker (they may become unblocked).
fn direct_dependents(conn: &Connection, project_id: i64, blocker_id: &str) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT task_id FROM task_blockers WHERE project_id = ?1 AND blocker_id = ?2
          ORDER BY task_id",
    )?;
    let rows = stmt
        .query_map(params![project_id, blocker_id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Outcome of a blocked/todo recompute.
pub(crate) struct Recompute {
    pub changed: usize,
    pub truncated: bool,
    pub evaluated: usize,
}

/// Predict the `blocked`/`todo` transitions for an already-resolved id set
/// without writing anything.
///
/// Rules (spec B4):
/// - an open effective blocker, or an effective manual block (own or inherited
///   from an ancestor), turns `todo` into `blocked`;
/// - a `blocked` task with neither returns to `todo`;
/// - the `blocked_manual` column is never cleared here (only an explicit
///   `status='todo'` clears it), and descendants derive the ancestor's flag
///   without storing it;
/// - `in_progress`, `done`, `archived`, `merged` and deleted tasks are left
///   alone.
pub(crate) fn blocked_status_plan(
    conn: &Connection,
    project_id: i64,
    ids: &[String],
) -> Result<Vec<(String, String, String)>> {
    let mut out = Vec::new();
    for id in ids {
        let row: Option<(String, Option<String>)> = conn
            .query_row(
                "SELECT status, deleted_at FROM tasks WHERE project_id = ?1 AND id = ?2",
                params![project_id, id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((status, deleted)) = row else {
            continue;
        };
        if deleted.is_some() {
            continue;
        }
        let has_open = !unresolved_blockers_conn(conn, project_id, id)?.is_empty();
        let manual = effective_manual_block(conn, project_id, id)?;
        let next = match status.as_str() {
            "todo" if has_open || manual => "blocked",
            "blocked" if !has_open && !manual => "todo",
            _ => continue,
        };
        out.push((id.clone(), status, next.to_string()));
    }
    Ok(out)
}

/// Resolve the closure for *seeds* and apply it (convenience for callers that
/// are not driven by a plan).
pub(crate) fn recompute_seeds(
    conn: &Connection,
    project_id: i64,
    seeds: &[String],
    log: bool,
    at: &str,
) -> Result<Recompute> {
    let closure = crate::closure::reverse_closure(conn, project_id, seeds)?;
    recompute_blocked_states(conn, project_id, &closure, log, at)
}

/// Apply [`blocked_status_plan`] to a resolved [`crate::closure::Closure`].
/// The closure is material supplied by the caller (a plan or
/// [`recompute_seeds`]); this function never re-derives it.
///
/// One `recompute` activity row summarises the batch (`batch_id`,
/// `changed=N truncated=BOOL`); no per-task rows are written.
pub(crate) fn recompute_blocked_states(
    conn: &Connection,
    project_id: i64,
    closure: &crate::closure::Closure,
    log: bool,
    at: &str,
) -> Result<Recompute> {
    let plan = blocked_status_plan(conn, project_id, &closure.ids)?;
    let mut changed = 0usize;
    for (id, old, new) in plan {
        let n = conn.execute(
            "UPDATE tasks SET status = ?1, completed_at = NULL, updated_at = ?2,
                              version = version + 1
              WHERE project_id = ?3 AND id = ?4 AND status = ?5",
            params![new, at, project_id, id, old],
        )?;
        if n == 0 {
            continue;
        }
        changed += 1;
    }
    if log && changed > 0 {
        let batch_id = crate::ulid::new_ulid();
        log_activity(
            conn,
            project_id,
            None,
            "recompute",
            Some(&batch_id),
            None,
            Some(&format!(
                "changed={changed} truncated={}",
                closure.truncated
            )),
            at,
        )?;
    }
    Ok(Recompute {
        changed,
        truncated: closure.truncated,
        evaluated: closure.ids.len(),
    })
}

/// Read-only overlay for [`Store::simulate_blocked_changes`].
#[derive(Debug, Default, Clone)]
pub struct BlockedOverlay {
    /// Status changes applied before the simulation (`id -> new status`).
    pub status: Vec<(String, String)>,
    /// `blocked_manual` overrides (`id -> flag`).
    pub manual: Vec<(String, bool)>,
    /// The task whose own blocker edges are being changed.
    pub edge_owner: Option<String>,
    pub add: Vec<String>,
    pub remove: Vec<String>,
}

/// One task's simulated state.
struct SimRow {
    status: String,
    manual: bool,
    parent: Option<String>,
    deleted: bool,
}

fn load_sim_rows(conn: &Connection, project_id: i64) -> Result<HashMap<String, SimRow>> {
    let mut stmt = conn.prepare(
        "SELECT id, status, blocked_manual, parent_id, deleted_at
           FROM tasks WHERE project_id = ?1",
    )?;
    let rows = stmt
        .query_map(params![project_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                SimRow {
                    status: r.get(1)?,
                    manual: r.get::<_, i64>(2)? != 0,
                    parent: r.get(3)?,
                    deleted: r.get::<_, Option<String>>(4)?.is_some(),
                },
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows.into_iter().collect())
}

fn load_blocker_edges(
    conn: &Connection,
    project_id: i64,
) -> Result<HashMap<String, HashSet<String>>> {
    let mut stmt =
        conn.prepare("SELECT task_id, blocker_id FROM task_blockers WHERE project_id = ?1")?;
    let mut edges: HashMap<String, HashSet<String>> = HashMap::new();
    let mut rows = stmt.query(params![project_id])?;
    while let Some(row) = rows.next()? {
        edges
            .entry(row.get::<_, String>(0)?)
            .or_default()
            .insert(row.get::<_, String>(1)?);
    }
    Ok(edges)
}

/// Parent chain of *id* (nearest first), cycle- and depth-guarded.
fn sim_ancestors(id: &str, rows: &HashMap<String, SimRow>) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    seen.insert(id.to_string());
    let mut current = rows.get(id).and_then(|r| r.parent.clone());
    while let Some(parent) = current {
        if out.len() >= 16 || !seen.insert(parent.clone()) {
            break;
        }
        out.push(parent.clone());
        current = rows.get(&parent).and_then(|r| r.parent.clone());
    }
    out
}

/// The structural effective-blocker set for *id*: transitive blockers of the
/// task itself plus the direct blockers of each ancestor (mirrors the CTE).
fn sim_structural_blockers(
    id: &str,
    rows: &HashMap<String, SimRow>,
    edges: &HashMap<String, HashSet<String>>,
) -> HashSet<String> {
    let mut out = HashSet::new();
    let mut seen = HashSet::new();
    let mut frontier: Vec<String> = edges
        .get(id)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .collect();
    let mut depth = 0usize;
    while !frontier.is_empty() && depth <= 16 {
        let mut next = Vec::new();
        for blocker in frontier {
            if !seen.insert(blocker.clone()) {
                continue;
            }
            out.insert(blocker.clone());
            if let Some(more) = edges.get(&blocker) {
                next.extend(more.iter().cloned());
            }
        }
        frontier = next;
        depth += 1;
    }
    for ancestor in sim_ancestors(id, rows) {
        if let Some(more) = edges.get(&ancestor) {
            out.extend(more.iter().cloned());
        }
    }
    out
}

fn sim_blocker_open(
    id: &str,
    state: &HashMap<String, String>,
    rows: &HashMap<String, SimRow>,
) -> bool {
    let Some(row) = rows.get(id) else {
        return false;
    };
    if row.deleted {
        return false;
    }
    let status = state.get(id).unwrap_or(&row.status);
    !matches!(status.as_str(), "done" | "archived" | "merged")
}

fn simulate_blocked_changes_conn(
    conn: &Connection,
    project_id: i64,
    closure: &crate::closure::Closure,
    overlay: &BlockedOverlay,
) -> Result<Vec<(String, String, String)>> {
    let rows = load_sim_rows(conn, project_id)?;
    let mut edges = load_blocker_edges(conn, project_id)?;
    if let Some(owner) = &overlay.edge_owner {
        let set = edges.entry(owner.clone()).or_default();
        for remove in &overlay.remove {
            set.remove(&clean_ref(remove));
        }
        for add in &overlay.add {
            set.insert(clean_ref(add));
        }
    }

    let manual_override: HashMap<&str, bool> = overlay
        .manual
        .iter()
        .map(|(id, manual)| (id.as_str(), *manual))
        .collect();
    let manual_of = |id: &str| -> bool {
        manual_override
            .get(id)
            .copied()
            .unwrap_or_else(|| rows.get(id).map(|r| r.manual).unwrap_or(false))
    };

    // Membership is the plan-resolved closure: the same set `commit` applies.
    let candidates = closure.ids.clone();
    let mut state: HashMap<String, String> = candidates
        .iter()
        .filter_map(|id| rows.get(id).map(|r| (id.clone(), r.status.clone())))
        .collect();
    for (id, status) in &overlay.status {
        if state.contains_key(id) {
            state.insert(id.clone(), status.clone());
        }
    }

    let mut effective: HashMap<String, HashSet<String>> = HashMap::new();
    for id in &candidates {
        effective.insert(id.clone(), sim_structural_blockers(id, &rows, &edges));
    }

    // Parents before children; a state flip only changes `todo`<->`blocked`, so
    // the loop converges quickly, but bound it for safety.
    let mut order = candidates.clone();
    order.sort_by_key(|id| sim_ancestors(id, &rows).len());
    for _ in 0..crate::closure::RECOMPUTE_MAX_DEPTH {
        let mut changed = false;
        for id in &order {
            let Some(current) = state.get(id).cloned() else {
                continue;
            };
            let has_open = effective
                .get(id)
                .map(|blockers| blockers.iter().any(|b| sim_blocker_open(b, &state, &rows)))
                .unwrap_or(false);
            let manual = manual_of(id)
                || sim_ancestors(id, &rows)
                    .iter()
                    .any(|ancestor| manual_of(ancestor));
            let next = match current.as_str() {
                "todo" if has_open || manual => "blocked",
                "blocked" if !has_open && !manual => "todo",
                _ => continue,
            };
            state.insert(id.clone(), next.to_string());
            changed = true;
        }
        if !changed {
            break;
        }
    }

    let mut out = Vec::new();
    for id in &candidates {
        let Some(row) = rows.get(id) else {
            continue;
        };
        if row.deleted {
            continue;
        }
        let Some(final_status) = state.get(id) else {
            continue;
        };
        if final_status != &row.status {
            out.push((id.clone(), row.status.clone(), final_status.clone()));
        }
    }
    Ok(out)
}

/// Set (or clear) `deleted_at` on a set of tasks. Returns rows changed.
fn set_deleted_at(
    conn: &Connection,
    project_id: i64,
    ids: &[String],
    value: Option<&str>,
) -> Result<usize> {
    if ids.is_empty() {
        return Ok(0);
    }
    // ?1 = new deleted_at (NULL to restore), ?2 = updated_at, ?3 = project_id,
    // ?4.. = task ids.
    let placeholders = (1..=ids.len())
        .map(|i| format!("?{}", i + 3))
        .collect::<Vec<_>>()
        .join(",");
    let ts = now_iso();
    let deleted_value: Option<String> = value.map(|v| v.to_string());
    let mut args: Vec<&dyn rusqlite::ToSql> = vec![&deleted_value, &ts, &project_id];
    for id in ids {
        args.push(id);
    }
    let guard = match value {
        Some(_) => "deleted_at IS NULL",
        None => "deleted_at IS NOT NULL",
    };
    // Deleting a task drops its defer (a deferred tombstone is meaningless);
    // restoring leaves it cleared. This keeps DEFER_ON_DELETED to legacy rows.
    let clear_defer = if value.is_some() {
        ", defer_until = NULL"
    } else {
        ""
    };
    let sql = format!(
        "UPDATE tasks SET deleted_at = ?1, updated_at = ?2, version = version + 1{clear_defer}
          WHERE project_id = ?3 AND {guard} AND id IN ({placeholders})"
    );
    let affected = conn.execute(&sql, args.as_slice())?;
    Ok(affected)
}

fn touch_project(conn: &Connection, project_id: i64, ts: &str) -> Result<()> {
    conn.execute(
        "UPDATE projects SET updated_at = ?1 WHERE id = ?2",
        params![ts, project_id],
    )?;
    Ok(())
}

/// Who performed a write: `TSUMUGI_ACTOR`, else legacy `OPENCODE_TODO_ACTOR`,
/// else `git config user.name`, else `unknown`. Resolved once per process.
fn resolve_actor() -> String {
    static ACTOR: OnceLock<String> = OnceLock::new();
    ACTOR
        .get_or_init(|| {
            crate::config::env_first(&["TSUMUGI_ACTOR", "OPENCODE_TODO_ACTOR"])
                .or_else(git_user_name)
                .unwrap_or_else(|| "unknown".to_string())
        })
        .clone()
}

/// Public accessor for the resolved actor name.
pub fn current_actor() -> String {
    resolve_actor()
}

fn git_user_name() -> Option<String> {
    let output = std::process::Command::new("git")
        .args(["config", "user.name"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let name = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!name.is_empty()).then_some(name)
}

/// Truncate to 200 characters so notes/bodies don't bloat the log.
fn truncate200(value: Option<&str>) -> Option<String> {
    value.map(|v| {
        if v.chars().count() > 200 {
            v.chars().take(200).collect()
        } else {
            v.to_string()
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn log_activity(
    conn: &Connection,
    project_id: i64,
    task_id: Option<&str>,
    action: &str,
    field: Option<&str>,
    old_value: Option<&str>,
    new_value: Option<&str>,
    at: &str,
) -> Result<()> {
    conn.execute(
        "INSERT INTO activity_log
             (project_id, task_id, actor, action, field, old_value, new_value, at)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            project_id,
            task_id,
            resolve_actor(),
            action,
            field,
            truncate200(old_value),
            truncate200(new_value),
            at
        ],
    )?;
    Ok(())
}

/// Every 100th write, trim the oldest rows once the log exceeds 10,000.
fn maybe_thin_activity(conn: &Connection) -> Result<()> {
    static WRITES: AtomicUsize = AtomicUsize::new(0);
    let writes = WRITES.fetch_add(1, Ordering::Relaxed);
    if !writes.is_multiple_of(100) {
        return Ok(());
    }
    let count: i64 = conn.query_row("SELECT COUNT(*) FROM activity_log", [], |r| r.get(0))?;
    if count > 10_000 {
        conn.execute(
            "DELETE FROM activity_log WHERE id IN
                (SELECT id FROM activity_log ORDER BY id ASC LIMIT 100)",
            [],
        )?;
    }
    Ok(())
}

fn normalise_statuses(statuses: Option<&[String]>, include_done: bool) -> Option<Vec<String>> {
    match statuses {
        None => {
            if include_done {
                None
            } else {
                Some(OPEN_STATUSES.iter().map(|s| s.to_string()).collect())
            }
        }
        Some(list) => {
            let mut resolved: Vec<String> = list
                .iter()
                .filter_map(|s| Status::parse(s).ok())
                .map(|s| s.as_str().to_string())
                .collect();
            if include_done && !resolved.iter().any(|s| s == "done") {
                resolved.push("done".to_string());
            }
            resolved.sort();
            resolved.dedup();
            Some(resolved)
        }
    }
}

fn build_tree(mut tasks: Vec<Task>, parent_id: Option<&str>) -> Vec<Task> {
    use std::collections::HashMap;

    let mut children: HashMap<String, Vec<usize>> = HashMap::new();
    let mut index_of: HashMap<String, usize> = HashMap::new();
    for (i, task) in tasks.iter().enumerate() {
        index_of.insert(task.id.clone(), i);
    }
    for (i, task) in tasks.iter().enumerate() {
        if let Some(pid) = &task.parent_id {
            children.entry(pid.clone()).or_default().push(i);
        }
    }

    let as_roots: Vec<usize> = tasks
        .iter()
        .enumerate()
        .filter(|(_, t)| match parent_id {
            Some(pid) => t.parent_id.as_deref() == Some(pid),
            None => {
                t.parent_id.is_none()
                    || !index_of.contains_key(t.parent_id.as_deref().unwrap_or(""))
            }
        })
        .map(|(i, _)| i)
        .collect();

    let mut roots = Vec::new();
    for i in as_roots {
        roots.push(detach(&mut tasks, i, &children));
    }
    roots
}

fn detach(
    tasks: &mut [Task],
    index: usize,
    children: &std::collections::HashMap<String, Vec<usize>>,
) -> Task {
    let child_indices = children.get(&tasks[index].id).cloned().unwrap_or_default();
    let mut child_tasks = Vec::new();
    for ci in child_indices {
        child_tasks.push(detach(tasks, ci, children));
    }
    let mut task = tasks[index].clone();
    task.children = child_tasks;
    task
}

fn flatten(tasks: Vec<Task>) -> Vec<Task> {
    let mut out = Vec::new();
    for mut task in tasks {
        let children = std::mem::take(&mut task.children);
        out.push(task);
        out.extend(flatten(children));
    }
    out
}

fn default_project_name(root: &str) -> String {
    std::path::Path::new(root)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| root.to_string())
}

// ---------------------------------------------------------------------- //
// duplicate/merge support
// ---------------------------------------------------------------------- //
/// One `task_sources` row: `(task_id, file, hash, missing_since)`.
type SourceRow = (String, String, String, Option<String>);

/// A parsed task to be written by [`Store::apply_import`].
#[derive(Debug, Clone)]
pub struct ImportedTask {
    pub id: String,
    pub title: String,
    pub status: String,
    pub parent_id: Option<String>,
    pub sources: Vec<(String, Option<i64>)>,
}

/// Result of an [`Store::archive_stale`] run.
#[derive(Debug, Default)]
pub struct ArchiveOutcome {
    pub archived: usize,
    pub cleared: usize,
}

/// Read-only stale determination: tasks to archive and sources to un-mute.
#[derive(Debug, Default)]
pub struct StalePlan {
    pub stale: Vec<(String, String)>,
    pub cleared: Vec<(String, String)>,
}

/// What a hard purge would CASCADE-delete.
#[derive(Debug, Default, Clone, Copy)]
pub struct PurgeCounts {
    pub sources: usize,
    pub aliases: usize,
    pub blockers: usize,
    pub notes: usize,
    pub subtasks: usize,
}

/// A descendant task with the state needed to predict an operation's effect.
#[derive(Debug, Clone)]
pub struct Descendant {
    pub id: String,
    pub title: String,
    pub deleted_at: Option<String>,
    pub status: String,
}

/// `(missing, cleared)` source lists produced by a full sync.
pub type SyncStates = (Vec<(String, String)>, Vec<(String, String)>);

/// A single activity-log entry.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ActivityRow {
    pub at: String,
    pub actor: String,
    pub action: String,
    pub field: Option<String>,
    pub old_value: Option<String>,
    pub new_value: Option<String>,
    pub task_id: Option<String>,
}

/// Hash of a source comment: `sha1(file + normalize(text))`.
pub fn comment_hash(file: &str, text: &str) -> String {
    crate::hash::sha1_hex(format!("{file}{}", crate::similarity::normalize(text)).as_bytes())
}

/// True when *file* under *root* still contains a comment hashing to *hash*.
fn file_contains_hash(root: &Path, file: &str, hash: &str, kinds: &[String]) -> bool {
    let found =
        crate::comments::scan(&[file.to_string()], kinds, &[], root, 5_000).unwrap_or_default();
    found.iter().any(|c| comment_hash(&c.path, &c.text) == hash)
}

/// Classification of a source comment against the current ledger.
#[derive(Debug, Clone)]
pub enum CommentPlan {
    /// An identical comment (same file + hash) is already tracked.
    AlreadyTracked,
    /// A task with the same normalised title already exists.
    Duplicate(String),
    /// Not seen before.
    New,
}
/// How to reconcile the `due` date when merging.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DuePolicy {
    Earliest,
    Latest,
    Keep,
}

/// How to reconcile `priority` when merging.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PriorityPolicy {
    Max,
    Keep,
}

/// Captured inputs for a merge, produced by [`Store::merge_materials`].
#[derive(Debug)]
pub struct MergeMaterials {
    pub project_id: i64,
    pub keep_id: String,
    pub keep_title: String,
    pub keep_sort: String,
    pub keep_due: Option<String>,
    pub keep_priority: String,
    pub merge_ids: Vec<String>,
    pub due_policy: DuePolicy,
    pub priority_policy: PriorityPolicy,
    /// `(file, line, kind, hash)` rows that move to the keep task.
    pub sources: Vec<(String, Option<i64>, String, String)>,
    pub notes_count: usize,
    /// `(child_id, title, new_sort)` reparented to the keep task.
    pub children: Vec<(String, String, String)>,
    /// Tags that newly appear on the keep task.
    pub tags_add: Vec<String>,
    pub due_result: Option<String>,
    pub due_from: Option<String>,
    pub priority_result: String,
    /// Normalised titles registered as aliases of the keep task.
    pub aliases: Vec<String>,
    /// `(merge_id, previous_status)` captured before writing.
    pub from_status: Vec<(String, String)>,
    pub from_parent: Vec<(String, Option<String>)>,
    pub from_sort: Vec<(String, String)>,
    /// `(id, version)` for the keep task and every merge source, captured at
    /// plan time; `merge_apply` re-checks them inside the transaction.
    pub versions: Vec<(String, i64)>,
    pub now: String,
}

/// A pair of tasks that look like duplicates.
#[derive(Debug, Clone)]
pub struct DuplicatePair {
    /// Combined score that `threshold` compares against.
    pub score: f64,
    /// Title-only similarity (also the score base when either body is empty).
    pub title_sim: f64,
    /// Body (description + notes) similarity, `None` when either body is empty.
    pub body_sim: Option<f64>,
    /// Shared-file (+0.10) and overlapping-tag (+0.05) bonus.
    pub bonus: f64,
    pub a: String,
    pub b: String,
    pub same_file: bool,
}

/// Summary of a [`Store::merge_tasks`] run.
#[derive(Debug, Clone)]
pub struct MergeReport {
    pub keep: String,
    pub merged: Vec<String>,
    pub moved_sources: usize,
    pub dry_run: bool,
}

/// The subset of a task row that merge/unmerge needs.
struct RowLite {
    status: String,
    priority: String,
    due: Option<String>,
    parent_id: Option<String>,
    id_sort: String,
    deleted_at: Option<String>,
    merged_into: Option<String>,
    #[allow(dead_code)]
    merged_from_status: Option<String>,
    merged_from_parent: Option<String>,
    merged_from_sort: Option<String>,
}

fn last_segment(id: &str) -> &str {
    id.rsplit('.').next().unwrap_or(id)
}

fn insert_alias(conn: &Connection, project_id: i64, task_id: &str, title: &str) -> Result<()> {
    let alias = crate::similarity::normalize(title);
    if alias.is_empty() {
        return Ok(());
    }
    conn.execute(
        "INSERT OR IGNORE INTO task_aliases(project_id, alias, task_id) VALUES(?1, ?2, ?3)",
        params![project_id, alias, task_id],
    )?;
    Ok(())
}

fn row_title(conn: &Connection, project_id: i64, task_id: &str) -> Result<String> {
    Ok(conn.query_row(
        "SELECT title FROM tasks WHERE project_id = ?1 AND id = ?2",
        params![project_id, task_id],
        |r| r.get::<_, String>(0),
    )?)
}

/// True when *node* is a descendant of *ancestor* (bounded walk up the tree).
fn is_descendant(conn: &Connection, project_id: i64, node: &str, ancestor: &str) -> Result<bool> {
    let mut current = Some(node.to_string());
    let mut hops = 0;
    while let Some(cur) = current {
        let parent: Option<String> = conn
            .query_row(
                "SELECT parent_id FROM tasks WHERE project_id = ?1 AND id = ?2",
                params![project_id, cur],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten();
        match parent {
            Some(p) if p == ancestor => return Ok(true),
            Some(p) => current = Some(p),
            None => return Ok(false),
        }
        hops += 1;
        if hops > 10_000 {
            break;
        }
    }
    Ok(false)
}

/// Recompute `id_sort` for every descendant of *root_id* (`root` keeps its own).
fn recompute_subtree(conn: &Connection, project_id: i64, root_id: &str) -> Result<()> {
    let mut visited = HashSet::new();
    recompute_descendants(conn, project_id, root_id, 0, &mut visited)
}

/// Maximum tree depth walked when recomputing `id_sort` (guards runaway data).
const ID_SORT_MAX_DEPTH: usize = 16;

fn recompute_descendants(
    conn: &Connection,
    project_id: i64,
    root_id: &str,
    depth: usize,
    visited: &mut HashSet<String>,
) -> Result<()> {
    if depth > ID_SORT_MAX_DEPTH {
        bail!("id_sort recursion too deep at #{root_id}");
    }
    if !visited.insert(root_id.to_string()) {
        bail!("cycle in task tree at #{root_id}");
    }
    let root_sort: String = conn.query_row(
        "SELECT id_sort FROM tasks WHERE project_id = ?1 AND id = ?2",
        params![project_id, root_id],
        |r| r.get(0),
    )?;
    let children: Vec<String> = {
        let mut stmt =
            conn.prepare("SELECT id FROM tasks WHERE project_id = ?1 AND parent_id = ?2")?;
        let rows = stmt
            .query_map(params![project_id, root_id], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    for child in children {
        let new_sort = format!(
            "{}.{}",
            root_sort,
            crate::migrations::id_sort_key(last_segment(&child))
        );
        conn.execute(
            "UPDATE tasks SET id_sort = ?1 WHERE project_id = ?2 AND id = ?3",
            params![new_sort, project_id, child],
        )?;
        recompute_descendants(conn, project_id, &child, depth + 1, visited)?;
    }
    Ok(())
}

fn priority_rank(priority: &str) -> u8 {
    Priority::parse(priority).map(|p| p.rank()).unwrap_or(9)
}

pub(crate) fn clean_ref(value: &str) -> String {
    value.trim().trim_start_matches('#').to_string()
}

/// True when *task_id* or any ancestor is manually blocked. The flag itself is
/// stored only on the task that was manually blocked; descendants derive it.
pub(crate) fn effective_manual_block(
    conn: &Connection,
    project_id: i64,
    task_id: &str,
) -> Result<bool> {
    let mut current = Some(task_id.to_string());
    let mut visited = HashSet::new();
    let mut depth = 0usize;
    while let Some(id) = current {
        if depth > 16 || !visited.insert(id.clone()) {
            break;
        }
        let row: Option<(Option<String>, i64)> = conn
            .query_row(
                "SELECT parent_id, blocked_manual FROM tasks
                  WHERE project_id = ?1 AND id = ?2",
                params![project_id, id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((parent, manual)) = row else {
            break;
        };
        if manual != 0 {
            return Ok(true);
        }
        current = parent;
        depth += 1;
    }
    Ok(false)
}

/// Blockers of *task_id* whose own status is still open (deleted = satisfied).
/// The composite effective-blocker CTE. Two axes:
/// - `own_blocker`: blocker-transitive (`task_blockers` recursion);
/// - `anc`: the parent chain (`parent_id` recursion);
/// - `effective`: a task's own blockers plus its ancestors' blockers
///   (inherited). `MIN(inherited)` collapses a direct edge to 0.
///
/// Both recursions use `UNION`, so a corrupted blocker or parent cycle cannot
/// make them grow without bound. Placeholder `?1` is the project id.
pub(crate) fn effective_cte(depth: u8) -> String {
    format!(
        "WITH RECURSIVE
     anc(task_id, ancestor_id, depth) AS (
         SELECT id, parent_id, 0
           FROM tasks WHERE project_id = ?1 AND parent_id IS NOT NULL
         UNION
         SELECT a.task_id, t.parent_id, a.depth + 1
           FROM anc a
           JOIN tasks t ON t.project_id = ?1 AND t.id = a.ancestor_id
          WHERE a.depth < {depth} AND t.parent_id IS NOT NULL
     ),
     own_blocker(task_id, blocker_id, inherited, depth) AS (
         SELECT task_id, blocker_id, 0, 0
           FROM task_blockers WHERE project_id = ?1
         UNION
         SELECT ob.task_id, b.blocker_id, 1, ob.depth + 1
           FROM own_blocker ob
           JOIN task_blockers b ON b.project_id = ?1 AND b.task_id = ob.blocker_id
          WHERE ob.depth < {depth}
     ),
     effective(task_id, blocker_id, inherited) AS MATERIALIZED (
         SELECT task_id, blocker_id, inherited FROM own_blocker
         UNION ALL
         SELECT anc.task_id, tb.blocker_id, 1
           FROM anc
           JOIN task_blockers tb ON tb.project_id = ?1 AND tb.task_id = anc.ancestor_id
     ),
     open_blocker AS MATERIALIZED (
         SELECT DISTINCT e.task_id AS tid
           FROM effective e
           JOIN tasks bt ON bt.project_id = ?1 AND bt.id = e.blocker_id
          WHERE bt.deleted_at IS NULL
            AND bt.status NOT IN ('done','archived','merged')
     )"
    )
}

/// The `ready` CTE list: effective blockers (`open_blocker`), effective manual
/// blocks (`manual_block`), the explicit-order rank (`dep_rank`, the longest
/// `blocks` chain ending at a task), the effective defer (`eff`, the MAX of the
/// task's own and its ancestors' `defer_until`) and the ancestor-deferred set.
/// The live/todo/no-blocker/no-manual-block predicate that makes a task ready,
/// for a task-table `alias` (`tasks` or `t`).
///
/// Shared by `ready_sql` and `list --ready` so the two definitions cannot
/// drift. It references the CTEs from [`ready_cte`] and binds `?1` (project).
fn ready_guards(alias: &str) -> String {
    format!(
        "{alias}.project_id = ?1 AND {alias}.status = 'todo' AND {alias}.deleted_at IS NULL
            AND NOT EXISTS (SELECT 1 FROM open_blocker ob WHERE ob.tid = {alias}.id)
            AND NOT EXISTS (SELECT 1 FROM manual_block mb WHERE mb.tid = {alias}.id)"
    )
}

/// The not-deferred half of "ready", for a task-table `alias`.
///
/// `ready_sql` keeps an index-optimized `UNION ALL` equivalent (see the comment
/// there); this is the canonical combined form used by `list --ready`. Binds
/// `?2` (now).
fn ready_defer_guard(alias: &str) -> String {
    format!(
        "NOT EXISTS (SELECT 1 FROM ancestor_deferred ad WHERE ad.tid = {alias}.id)
            AND ({alias}.defer_until IS NULL OR {alias}.defer_until <= ?2)"
    )
}

fn ready_cte() -> String {
    format!(
        "{},
     manual_block AS MATERIALIZED (
         SELECT t.id AS tid
           FROM tasks t
          WHERE t.project_id = ?1 AND t.deleted_at IS NULL AND t.blocked_manual = 1
         UNION
         SELECT a.task_id
           FROM anc a
           JOIN tasks t ON t.project_id = ?1 AND t.id = a.ancestor_id
          WHERE t.blocked_manual = 1
     ),
     dep_rank AS NOT MATERIALIZED (
         SELECT task_id, MAX(depth) AS depth FROM own_blocker GROUP BY task_id
     ),
     eff_defer(task_id, defer_until) AS NOT MATERIALIZED (
         SELECT id, defer_until FROM tasks WHERE project_id = ?1
         UNION
         SELECT a.task_id, t.defer_until
           FROM anc a
           JOIN tasks t ON t.project_id = ?1 AND t.id = a.ancestor_id
     ),
     eff AS NOT MATERIALIZED (
         SELECT task_id, MAX(defer_until) AS eff_defer FROM eff_defer GROUP BY task_id
     ),
     ancestor_deferred AS MATERIALIZED (
         SELECT a.task_id AS tid
           FROM anc a
           JOIN tasks t ON t.project_id = ?1 AND t.id = a.ancestor_id
          WHERE t.defer_until IS NOT NULL AND t.defer_until > ?2
     )",
        effective_cte(crate::closure::RECOMPUTE_MAX_DEPTH)
    )
}

/// The `ready` query.
///
/// A task is ready when it is `todo`, live, has no open *effective* blocker, no
/// effective manual block (own or inherited), and no effective defer (`defer`
/// is inherited: the MAX of the task's own and its ancestors' `defer_until`).
///
/// The default order is the B6-1 four-tier key:
/// 1. explicit order — the longest `blocks` chain ending at the task (upstream
///    first),
/// 2. effective `defer_until` (nearest first, NULL last),
/// 3. `priority`,
/// 4. `id_sort` (the tie-break, so the order is always deterministic).
///
/// `sort_by_id` restores the pure `id_sort` order (used to detect regressions).
///
/// The defer filter is split into `IS NULL` and `<= :now` branches over the
/// task's **own** column so SQLite can use the partial `idx_tasks_defer`;
/// ancestor deferral is a separate `NOT EXISTS`. The two branches share one
/// exclusion fragment, so a blocked task cannot leak from either.
fn ready_sql(include_deferred: bool, sort_by_id: bool) -> String {
    let cte = ready_cte();
    let exclusions = ready_guards("tasks");
    let from = "FROM tasks
                 LEFT JOIN dep_rank r ON r.task_id = tasks.id
                 LEFT JOIN eff e ON e.task_id = tasks.id";
    let order = if sort_by_id {
        "ORDER BY id_sort".to_string()
    } else {
        "ORDER BY rank, (sort_defer IS NULL), sort_defer,
                   CASE priority WHEN 'urgent' THEN 0 WHEN 'high' THEN 1
                                 WHEN 'medium' THEN 2 WHEN 'low' THEN 3 ELSE 9 END,
                   id_sort"
            .to_string()
    };
    if include_deferred {
        format!(
            "{cte}
             SELECT {COLUMNS},
                    ((e.eff_defer IS NOT NULL AND e.eff_defer > ?2)
                     OR tasks.id IN (SELECT tid FROM ancestor_deferred)) AS deferred,
                    COALESCE(r.depth, -1) AS rank,
                    e.eff_defer AS sort_defer
               {from}
              WHERE {exclusions}
              {order}
              LIMIT ?3"
        )
    } else {
        // Wrap the UNION ALL so the outer ORDER BY can use expressions over the
        // subquery's columns (a compound SELECT only allows output columns).
        format!(
            "{cte}
             SELECT * FROM (
                 SELECT {COLUMNS}, 0 AS deferred, COALESCE(r.depth, -1) AS rank,
                        e.eff_defer AS sort_defer
                   {from}
                  WHERE {exclusions}
                    AND NOT EXISTS (SELECT 1 FROM ancestor_deferred ad WHERE ad.tid = tasks.id)
                    AND tasks.defer_until IS NULL
                 UNION ALL
                 SELECT {COLUMNS}, 0 AS deferred, COALESCE(r.depth, -1) AS rank,
                        e.eff_defer AS sort_defer
                   {from}
                  WHERE {exclusions}
                    AND NOT EXISTS (SELECT 1 FROM ancestor_deferred ad WHERE ad.tid = tasks.id)
                    AND tasks.defer_until <= ?2
             )
              {order}
              LIMIT ?3"
        )
    }
}

fn unresolved_blockers_conn(
    conn: &Connection,
    project_id: i64,
    task_id: &str,
) -> Result<Vec<(String, bool)>> {
    let sql = format!(
        "{}
         SELECT e.blocker_id, MIN(e.inherited)
           FROM effective e
           JOIN tasks bt ON bt.project_id = ?1 AND bt.id = e.blocker_id
          WHERE e.task_id = ?2
            AND bt.deleted_at IS NULL
            AND bt.status NOT IN ('done','archived','merged')
          GROUP BY e.blocker_id
          ORDER BY e.blocker_id",
        effective_cte(crate::closure::RECOMPUTE_MAX_DEPTH)
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(params![project_id, task_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? != 0))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Effective unresolved blockers of *task_id* as `(id, inherited)` over a raw
/// connection (shared by the invariant checks).
pub(crate) fn unresolved_blockers_of(
    conn: &Connection,
    project_id: i64,
    task_id: &str,
) -> Result<Vec<(String, bool)>> {
    unresolved_blockers_conn(conn, project_id, task_id)
}

/// Insert a dependency edge, rejecting self-references and cycles.
/// `(status, deleted_at)` for a task in `project_id`, or `None` if absent.
fn task_state(
    conn: &Connection,
    project_id: i64,
    id: &str,
) -> Result<Option<(String, Option<String>)>> {
    Ok(conn
        .query_row(
            "SELECT status, deleted_at FROM tasks WHERE project_id = ?1 AND id = ?2",
            params![project_id, id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

/// Both ends of a `blocks` edge must be live, and the blocker must be local
/// (a `blocks` edge never crosses projects; use `relates` for that).
fn ensure_blockable(
    conn: &Connection,
    project_id: i64,
    task_id: &str,
    blocker_id: &str,
) -> Result<()> {
    match task_state(conn, project_id, task_id)? {
        Some((status, deleted)) if deleted.is_none() && status != "merged" => {}
        _ => {
            return Err(coded(
                "VALIDATION",
                format!("#{task_id} is merged or deleted"),
            ))
        }
    }
    ensure_blocker_live(conn, project_id, blocker_id)
}

/// The blocker side of `ensure_blockable`: exists in this project and is live.
fn ensure_blocker_live(conn: &Connection, project_id: i64, blocker_id: &str) -> Result<()> {
    match task_state(conn, project_id, blocker_id)? {
        Some((status, deleted)) => {
            if deleted.is_some() || status == "merged" {
                return Err(coded(
                    "VALIDATION",
                    format!("cannot block on #{blocker_id} (merged or deleted)"),
                ));
            }
        }
        None => {
            let elsewhere: Option<i64> = conn
                .query_row(
                    "SELECT project_id FROM tasks WHERE id = ?1 LIMIT 1",
                    params![blocker_id],
                    |r| r.get(0),
                )
                .optional()?;
            if elsewhere.is_some() {
                return Err(coded(
                    "CROSS_PROJECT",
                    format!("blocker #{blocker_id} is in another project (use relates, or move the task)"),
                ));
            }
            return Err(coded(
                "NOT_FOUND",
                format!("blocker #{blocker_id} not found"),
            ));
        }
    }
    Ok(())
}

/// A parent specified while creating a task: it must exist in this project
/// and be live (not merged/deleted).
fn ensure_parent_for_new(conn: &Connection, project_id: i64, parent: &str) -> Result<()> {
    match task_state(conn, project_id, parent)? {
        Some((status, deleted)) => {
            if deleted.is_some() || status == "merged" {
                return Err(coded(
                    "VALIDATION",
                    format!("cannot parent under #{parent} (merged or deleted)"),
                ));
            }
        }
        None => {
            let elsewhere: Option<i64> = conn
                .query_row(
                    "SELECT project_id FROM tasks WHERE id = ?1 LIMIT 1",
                    params![parent],
                    |r| r.get(0),
                )
                .optional()?;
            if elsewhere.is_some() {
                return Err(coded(
                    "CROSS_PROJECT",
                    format!("parent #{parent} is in another project (a parent must be in the same project)"),
                ));
            }
            return Err(coded(
                "NOT_FOUND",
                format!("parent task {parent:?} not found"),
            ));
        }
    }
    Ok(())
}

/// Validate a re-parent inside the write transaction: the parent must exist in
/// this project, not be merged/deleted, and not be the task itself or one of
/// its descendants (which would make a `parent_id` cycle).
fn ensure_parentable(
    conn: &Connection,
    project_id: i64,
    task_id: &str,
    parent_id: &str,
) -> Result<()> {
    if task_id == parent_id {
        return Err(coded("CYCLE", format!("#{task_id} -> #{task_id}")));
    }
    match task_state(conn, project_id, parent_id)? {
        Some((status, deleted)) => {
            if deleted.is_some() || status == "merged" {
                return Err(coded(
                    "VALIDATION",
                    format!("cannot parent under #{parent_id} (merged or deleted)"),
                ));
            }
        }
        None => {
            let elsewhere: Option<i64> = conn
                .query_row(
                    "SELECT project_id FROM tasks WHERE id = ?1 LIMIT 1",
                    params![parent_id],
                    |r| r.get(0),
                )
                .optional()?;
            if elsewhere.is_some() {
                return Err(coded(
                    "CROSS_PROJECT",
                    format!("parent #{parent_id} is in another project (a parent must be in the same project)"),
                ));
            }
            return Err(coded("NOT_FOUND", format!("parent #{parent_id} not found")));
        }
    }
    if descendant_ids(conn, project_id, task_id)?
        .iter()
        .any(|d| d == parent_id)
    {
        return Err(coded(
            "CYCLE",
            format!("#{parent_id} is a descendant of #{task_id}"),
        ));
    }
    Ok(())
}

/// One activity row per relation change (`blockers_add`, `relates_remove`, …).
fn log_relation(
    conn: &Connection,
    project_id: i64,
    task_id: &str,
    field: &str,
    value: &str,
) -> Result<()> {
    conn.execute(
        "INSERT INTO activity_log(project_id, task_id, actor, action, field, old_value, new_value, at)
         VALUES(?1, ?2, ?3, 'relation', ?4, NULL, ?5, ?6)",
        params![project_id, task_id, current_actor(), field, value, now_iso()],
    )?;
    Ok(())
}

/// Resolve a related task's project. Same project wins; a unique other
/// project is used; anything else is ambiguous.
fn resolve_related(conn: &Connection, project_id: i64, related_id: &str) -> Result<i64> {
    let here: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM tasks WHERE project_id = ?1 AND id = ?2",
            params![project_id, related_id],
            |r| r.get(0),
        )
        .optional()?;
    if here.is_some() {
        return Ok(project_id);
    }
    let mut stmt =
        conn.prepare("SELECT project_id FROM tasks WHERE id = ?1 ORDER BY project_id")?;
    let projects: Vec<i64> = stmt
        .query_map(params![related_id], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    match projects.as_slice() {
        [] => bail!("error: related task #{related_id} not found"),
        [only] => Ok(*only),
        _ => bail!("error: related id #{related_id} is ambiguous (exists in multiple projects)"),
    }
}

/// Insert a symmetric `relates` pair (both directions, four columns each).
fn add_relation(conn: &Connection, project_id: i64, task_id: &str, related_id: &str) -> Result<()> {
    let related_project = resolve_related(conn, project_id, related_id)?;
    if related_project == project_id && task_id == related_id {
        bail!("error: cannot relate #{task_id} to itself");
    }
    conn.execute(
        "INSERT OR IGNORE INTO task_relations
             (project_id, task_id, related_project_id, related_id) VALUES(?1, ?2, ?3, ?4)",
        params![project_id, task_id, related_project, related_id],
    )?;
    conn.execute(
        "INSERT OR IGNORE INTO task_relations
             (project_id, task_id, related_project_id, related_id) VALUES(?1, ?2, ?3, ?4)",
        params![related_project, related_id, project_id, task_id],
    )?;
    Ok(())
}

fn remove_relation(
    conn: &Connection,
    project_id: i64,
    task_id: &str,
    related_id: &str,
) -> Result<()> {
    let related_project = resolve_related(conn, project_id, related_id)?;
    conn.execute(
        "DELETE FROM task_relations
          WHERE (project_id = ?1 AND task_id = ?2 AND related_project_id = ?3 AND related_id = ?4)
             OR (project_id = ?3 AND task_id = ?4 AND related_project_id = ?1 AND related_id = ?2)",
        params![project_id, task_id, related_project, related_id],
    )?;
    Ok(())
}

/// Archive `target` as superseded by `task_id`, moving the target's blockers to
/// `task_id` (excluding `task_id` itself). Returns `(was_in_progress,
/// inherited_count)`.
fn supersede_task(
    conn: &Connection,
    project_id: i64,
    task_id: &str,
    target: &str,
) -> Result<(bool, usize)> {
    if task_id == target {
        bail!("error: cannot supersede #{task_id} with itself");
    }
    // Check the chain guard first: a target that already has `superseded_by`
    // is rejected even if it is (now) archived.
    let already: Option<String> = conn
        .query_row(
            "SELECT superseded_by FROM tasks WHERE project_id = ?1 AND id = ?2",
            params![project_id, target],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    if already.is_some() {
        bail!("error: #{target} is already superseded");
    }
    let warned = match task_state(conn, project_id, target)? {
        None => bail!("error: supersede target #{target} not found"),
        Some((status, deleted)) => {
            if deleted.is_some() {
                bail!("error: #{target} is deleted");
            }
            if !matches!(status.as_str(), "todo" | "done" | "blocked" | "in_progress") {
                bail!("error: cannot supersede #{target} (status {status})");
            }
            status == "in_progress"
        }
    };
    conn.execute(
        "UPDATE tasks SET status = 'archived', archived_reason = 'superseded', superseded_by = ?1,
            forced_why = NULL,
            updated_at = ?2, version = version + 1
          WHERE project_id = ?3 AND id = ?4",
        params![task_id, now_iso(), project_id, target],
    )?;

    // Inherit the target's blockers so the replacement is not falsely ready.
    let blockers: Vec<String> = {
        let mut stmt = conn.prepare(
            "SELECT blocker_id FROM task_blockers WHERE project_id = ?1 AND task_id = ?2",
        )?;
        let rows = stmt
            .query_map(params![project_id, target], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    let mut inherited = 0usize;
    for blocker in blockers {
        if blocker == task_id || blocker == target {
            continue;
        }
        inherited += conn.execute(
            "INSERT OR IGNORE INTO task_blockers(project_id, task_id, blocker_id)
             VALUES(?1, ?2, ?3)",
            params![project_id, task_id, blocker],
        )?;
    }
    Ok((warned, inherited))
}

fn add_blocker(conn: &Connection, project_id: i64, task_id: &str, blocker_id: &str) -> Result<()> {
    if task_id == blocker_id {
        return Err(coded("CYCLE", format!("#{task_id} -> #{task_id}")));
    }
    ensure_blockable(conn, project_id, task_id, blocker_id)?;
    if let Some(path) = find_cycle(conn, project_id, task_id, blocker_id)? {
        return Err(coded("CYCLE", format_cycle(&path)));
    }
    conn.execute(
        "INSERT OR IGNORE INTO task_blockers(project_id, task_id, blocker_id) VALUES(?1, ?2, ?3)",
        params![project_id, task_id, blocker_id],
    )?;
    Ok(())
}

/// Walk *blocker_id*'s own blockers; return the path back to *task_id* if any.
fn find_cycle(
    conn: &Connection,
    project_id: i64,
    task_id: &str,
    blocker_id: &str,
) -> Result<Option<Vec<String>>> {
    let mut path = vec![task_id.to_string(), blocker_id.to_string()];
    let mut current = blocker_id.to_string();
    let mut seen = HashSet::new();
    while seen.insert(current.clone()) {
        let next: Option<String> = conn
            .query_row(
                "SELECT blocker_id FROM task_blockers
                  WHERE project_id = ?1 AND task_id = ?2 ORDER BY blocker_id LIMIT 1",
                params![project_id, current],
                |r| r.get(0),
            )
            .optional()?;
        match next {
            Some(next) => {
                path.push(next.clone());
                if next == task_id {
                    return Ok(Some(path));
                }
                current = next;
            }
            None => return Ok(None),
        }
    }
    Ok(None)
}

fn format_cycle(path: &[String]) -> String {
    path.iter()
        .take(3)
        .map(|id| format!("#{id}"))
        .collect::<Vec<_>>()
        .join(" -> ")
}

// ---------------------------------------------------------------------- //
// B6: ordering, why, unblocks (connection-based so invariants can share them)
// ---------------------------------------------------------------------- //

/// The ancestor chain of *task_id* (nearest first, excluding itself).
fn ancestor_ids_conn(conn: &Connection, project_id: i64, task_id: &str) -> Result<Vec<String>> {
    let depth = crate::closure::RECOMPUTE_MAX_DEPTH;
    let sql = format!(
        "WITH RECURSIVE up(id, parent_id, depth) AS (
             SELECT id, parent_id, 0 FROM tasks WHERE project_id = ?1 AND id = ?2
             UNION
             SELECT t.id, t.parent_id, up.depth + 1
               FROM up JOIN tasks t ON t.project_id = ?1 AND t.id = up.parent_id
              WHERE up.depth < {depth} AND up.parent_id IS NOT NULL
         )
         SELECT id FROM up WHERE depth > 0 ORDER BY depth, id"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(params![project_id, task_id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// The effective defer of a task (own ∪ ancestors, MAX). B6-3.
fn effective_defer(conn: &Connection, project_id: i64, task_id: &str) -> Result<Option<String>> {
    let depth = crate::closure::RECOMPUTE_MAX_DEPTH;
    let sql = format!(
        "WITH RECURSIVE up(id, parent_id, depth) AS (
             SELECT id, parent_id, 0 FROM tasks WHERE project_id = ?1 AND id = ?2
             UNION
             SELECT t.id, t.parent_id, up.depth + 1
               FROM up JOIN tasks t ON t.project_id = ?1 AND t.id = up.parent_id
              WHERE up.depth < {depth} AND up.parent_id IS NOT NULL
         )
         SELECT MAX(d.defer_until)
           FROM (SELECT ?2 AS id UNION SELECT id FROM up) u
           JOIN tasks d ON d.project_id = ?1 AND d.id = u.id"
    );
    conn.query_row(&sql, params![project_id, task_id], |r| r.get(0))
        .map_err(Into::into)
}

/// A single task, or `None`.
fn task_opt(conn: &Connection, project_id: i64, id: &str) -> Result<Option<Task>> {
    conn.query_row(
        &format!("SELECT {COLUMNS} FROM tasks WHERE project_id = ?1 AND id = ?2"),
        params![project_id, id],
        task_from_row,
    )
    .optional()
    .map_err(Into::into)
}

/// The B6-1 four-tier sort key of *id*.
pub(crate) fn tier_key(
    conn: &Connection,
    project_id: i64,
    id: &str,
    _now: &str,
) -> Result<TierKey> {
    let rank: i64 = conn.query_row(
        "WITH RECURSIVE own(blocker_id, depth) AS (
             SELECT blocker_id, 0 FROM task_blockers WHERE project_id = ?1 AND task_id = ?2
             UNION
             SELECT b.blocker_id, own.depth + 1
               FROM own JOIN task_blockers b
                 ON b.project_id = ?1 AND b.task_id = own.blocker_id
              WHERE own.depth < 16
         )
         SELECT COALESCE(MAX(depth), -1) FROM own",
        params![project_id, id],
        |r| r.get(0),
    )?;
    let eff = effective_defer(conn, project_id, id)?;
    let (priority, id_sort): (String, String) = conn.query_row(
        "SELECT priority, id_sort FROM tasks WHERE project_id = ?1 AND id = ?2",
        params![project_id, id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(TierKey {
        rank,
        defer_is_null: eff.is_none(),
        defer: eff.unwrap_or_default(),
        priority: tier_priority_rank(&priority),
        id_sort,
    })
}

/// The single source of truth for [`Store::start_task_versioned`] and
/// [`Store::check_start`].
///
/// It is read-only, so the dry run and the write path cannot drift apart.
fn start_verdict(
    conn: &Connection,
    project_id: i64,
    task_id: &str,
    force: bool,
    reason: Option<&str>,
    expected_version: Option<i64>,
    now: &str,
) -> Result<StartCheck> {
    let row: Option<(String, i64)> = conn
        .query_row(
            "SELECT status, version FROM tasks WHERE project_id = ?1 AND id = ?2",
            params![project_id, task_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((status, version)) = row else {
        return Ok(StartCheck::NotFound);
    };
    if let Some(expected) = expected_version {
        if expected != version {
            return Ok(StartCheck::VersionConflict {
                expected,
                actual: version,
            });
        }
    }
    if force {
        if reason.map(str::trim).filter(|r| !r.is_empty()).is_none() {
            return Ok(StartCheck::ForceReasonRequired);
        }
        if matches!(status.as_str(), "done" | "archived" | "merged") {
            return Ok(StartCheck::ForceOnTerminal { status });
        }
        let why = why_reasons(conn, project_id, task_id, now)?;
        Ok(StartCheck::Ready {
            from_status: status,
            why,
        })
    } else {
        if status == Status::InProgress.as_str() {
            return Ok(StartCheck::AlreadyInProgress);
        }
        let why = why_reasons(conn, project_id, task_id, now)?;
        if !why.is_empty() {
            return Ok(StartCheck::NotReady { why });
        }
        Ok(StartCheck::Ready {
            from_status: status,
            why,
        })
    }
}

/// The reasons a task is not ready (B6-2), ordered by the tier key of the
/// referenced task. Does **not** include the `FORCED` marker (see [`why_for`]).
pub(crate) fn why_reasons(
    conn: &Connection,
    project_id: i64,
    task_id: &str,
    now: &str,
) -> Result<Vec<WhyReason>> {
    let Some(task) = task_opt(conn, project_id, task_id)? else {
        return Ok(Vec::new());
    };
    let self_key = tier_key(conn, project_id, task_id, now)?;
    let mut reasons: Vec<(TierKey, WhyReason)> = Vec::new();
    match task.status.as_str() {
        "done" => reasons.push((self_key, WhyReason::new("STATUS_DONE", None))),
        "archived" => reasons.push((self_key, WhyReason::new("STATUS_ARCHIVED", None))),
        "merged" => reasons.push((self_key, WhyReason::new("STATUS_MERGED", None))),
        _ => {
            if effective_manual_block(conn, project_id, task_id)? {
                reasons.push((self_key.clone(), WhyReason::new("MANUAL_BLOCK", None)));
            }
            if is_future(task.defer_until.as_deref(), now) {
                reasons.push((self_key.clone(), WhyReason::new("DEFERRED", None)));
            }
            for ancestor in ancestor_ids_conn(conn, project_id, task_id)? {
                let future: Option<String> = conn.query_row(
                    "SELECT defer_until FROM tasks WHERE project_id = ?1 AND id = ?2",
                    params![project_id, ancestor],
                    |r| r.get(0),
                )?;
                if is_future(future.as_deref(), now) {
                    reasons.push((
                        tier_key(conn, project_id, &ancestor, now)?,
                        WhyReason::new("DEFERRED_BY_ANCESTOR", Some(ancestor.clone())),
                    ));
                }
            }
            for (blocker, _inherited) in unresolved_blockers_conn(conn, project_id, task_id)? {
                reasons.push((
                    tier_key(conn, project_id, &blocker, now)?,
                    WhyReason::new("BLOCKED_BY", Some(blocker.clone())),
                ));
            }
            // The explicit-order rank caps at RECOMPUTE_MAX_DEPTH, so deeper
            // chains fall back to priority/id_sort. Surface that.
            if self_key.rank >= i64::from(crate::closure::RECOMPUTE_MAX_DEPTH) {
                reasons.push((self_key, WhyReason::new("DEPTH_TRUNCATED", None)));
            }
        }
    }
    reasons.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.code.cmp(b.1.code)));
    Ok(reasons.into_iter().map(|(_, r)| r).collect())
}

/// A `forced_why` entry as stored (JSON), for parsing.
#[derive(Debug, Clone, serde::Deserialize)]
struct StoredReason {
    code: String,
    #[serde(default)]
    task_id: Option<String>,
}

/// The recorded force info of a task.
pub struct ForcedInfo {
    pub at: String,
    pub reason: String,
    pub why: Vec<(String, Option<String>)>,
}

fn forced_info_conn(
    conn: &Connection,
    project_id: i64,
    task_id: &str,
) -> Result<Option<ForcedInfo>> {
    let row: Option<(Option<String>, Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT forced_at, forced_reason, forced_why FROM tasks
              WHERE project_id = ?1 AND id = ?2",
            params![project_id, task_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((Some(at), Some(reason), why_json)) = row else {
        return Ok(None);
    };
    let stored: Vec<StoredReason> = why_json
        .as_deref()
        .and_then(|j| serde_json::from_str(j).ok())
        .unwrap_or_default();
    Ok(Some(ForcedInfo {
        at,
        reason,
        why: stored.into_iter().map(|r| (r.code, r.task_id)).collect(),
    }))
}

/// `forced_active` is derived: an `in_progress` task whose recorded force
/// reasons are not all resolved yet (B7-2-4). Never written to a column.
fn forced_active_conn(
    conn: &Connection,
    project_id: i64,
    task_id: &str,
    now: &str,
) -> Result<bool> {
    let status: Option<String> = conn
        .query_row(
            "SELECT status FROM tasks WHERE project_id = ?1 AND id = ?2",
            params![project_id, task_id],
            |r| r.get(0),
        )
        .optional()?;
    if status.as_deref() != Some("in_progress") {
        return Ok(false);
    }
    let Some(info) = forced_info_conn(conn, project_id, task_id)? else {
        return Ok(false);
    };
    if info.why.is_empty() {
        return Ok(false);
    }
    let current = why_reasons(conn, project_id, task_id, now)?;
    Ok(info
        .why
        .iter()
        .any(|(code, task)| current.iter().any(|c| c.code == code && c.task_id == *task)))
}

/// Whether a task's force is still active (connection-based; B7-2-4).
pub(crate) fn forced_active(
    conn: &Connection,
    project_id: i64,
    task_id: &str,
    now: &str,
) -> Result<bool> {
    forced_active_conn(conn, project_id, task_id, now)
}

/// The reasons a task is not ready, with the `FORCED` marker prepended while
/// the force is still active (B7-3).
pub(crate) fn why_for(
    conn: &Connection,
    project_id: i64,
    task_id: &str,
    now: &str,
) -> Result<Vec<WhyReason>> {
    let mut reasons = why_reasons(conn, project_id, task_id, now)?;
    if forced_active_conn(conn, project_id, task_id, now)? {
        if let Some(info) = forced_info_conn(conn, project_id, task_id)? {
            reasons.insert(
                0,
                WhyReason {
                    code: "FORCED",
                    task_id: None,
                    reason: Some(info.reason),
                },
            );
        }
    }
    Ok(reasons)
}

/// Tasks that would become ready if *task_id* were completed (B6-4).
pub(crate) fn unblocks(
    conn: &Connection,
    project_id: i64,
    task_id: &str,
    now: &str,
) -> Result<(Vec<Task>, bool)> {
    let closure = crate::closure::reverse_closure(conn, project_id, &[task_id.to_string()])?;
    let mut out: Vec<(TierKey, Task)> = Vec::new();
    for id in &closure.ids {
        if id == task_id {
            continue;
        }
        let Some(task) = task_opt(conn, project_id, id)? else {
            continue;
        };
        if !matches!(task.status.as_str(), "todo" | "blocked" | "in_progress") {
            continue;
        }
        let open = unresolved_blockers_conn(conn, project_id, id)?;
        if open.is_empty() || !open.iter().all(|(b, _)| b == task_id) {
            continue;
        }
        if effective_manual_block(conn, project_id, id)?
            || is_future(effective_defer(conn, project_id, id)?.as_deref(), now)
        {
            continue;
        }
        out.push((tier_key(conn, project_id, id, now)?, task));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok((out.into_iter().map(|(_, t)| t).collect(), closure.truncated))
}

/// The ids the ready query returns, for the ordering invariant.
pub(crate) fn ready_ids_at(
    conn: &Connection,
    project_id: i64,
    now: &str,
    sort_by_id: bool,
) -> Result<Vec<String>> {
    let sql = ready_sql(false, sort_by_id);
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(params![project_id, now, i64::MAX], |r| {
            r.get::<_, String>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

// ---------------------------------------------------------------------- //
// B8: critical path
// ---------------------------------------------------------------------- //

/// Upper bound on the number of nodes considered by `critical_path`.
pub const CRITICAL_PATH_MAX_NODES: usize = 5000;

/// Upper bound on the number of edges emitted by `graph` (a dense graph can
/// produce far more edges than the node cap suggests).
pub const GRAPH_MAX_EDGES: usize = 5000;

/// Depth limit for `critical_path`'s edge closure. Deliberately separate from
/// `closure::RECOMPUTE_MAX_DEPTH` (a write-path constant): a read-only analysis
/// wants a longer chain, and the two must be free to change independently.
pub const CRITICAL_PATH_MAX_DEPTH: u8 = 64;

/// The longest dependency chain in a project (B8).
#[derive(Debug)]
pub struct CriticalPath {
    pub project_id: i64,
    pub path: Vec<Task>,
    pub length: usize,
    pub truncated: bool,
    /// `Some("EMPTY")` (no nodes), `Some("SINGLE")` (a lone node), or
    /// `Some("CYCLE")` (nodes on a cycle were skipped). `length` always equals
    /// `path.len()`.
    pub reason: Option<&'static str>,
}

/// Effective-blocker edges as `(blocker_id, task_id)`.
fn effective_edges_conn(conn: &Connection, project_id: i64) -> Result<Vec<(String, String)>> {
    let sql = format!(
        "{}
         SELECT blocker_id, task_id FROM effective
          GROUP BY blocker_id, task_id",
        effective_cte(CRITICAL_PATH_MAX_DEPTH)
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(params![project_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// The longest chain of live, non-terminal tasks under the effective-blocker
/// edges. Terminal tasks are excluded from the chain (edges pass through them
/// via the transitive closure). Computed with a topological DP in Rust; ties
/// are broken by the lexicographically smallest `id_sort` sequence.
pub(crate) fn critical_path(conn: &Connection, project_id: i64) -> Result<CriticalPath> {
    // Nodes: live, non-terminal tasks. id_sort for the tie-break.
    let mut sort_of: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT id, id_sort FROM tasks
              WHERE project_id = ?1 AND deleted_at IS NULL
                AND status NOT IN ('done','archived','merged')
              ORDER BY id_sort",
        )?;
        let rows = stmt.query_map(params![project_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (id, sort) = row?;
            sort_of.insert(id, sort);
        }
    }
    if sort_of.is_empty() {
        return Ok(CriticalPath {
            project_id,
            path: Vec::new(),
            length: 0,
            truncated: false,
            reason: Some("EMPTY"),
        });
    }
    let node_count = sort_of.len();
    let truncated_nodes = node_count > CRITICAL_PATH_MAX_NODES;

    // Edges between two nodes (blocker -> task).
    let mut successors: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    let mut indegree: std::collections::HashMap<String, usize> =
        sort_of.keys().map(|id| (id.clone(), 0usize)).collect();
    for (blocker, task) in effective_edges_conn(conn, project_id)? {
        if !sort_of.contains_key(&blocker) || !sort_of.contains_key(&task) {
            continue;
        }
        successors.entry(blocker).or_default().push(task.clone());
        *indegree.get_mut(&task).unwrap() += 1;
    }

    // Best path ending at each node: (ids). Compare by (len desc, id_sort asc).
    let better = |a: &[String], b: &[String]| -> bool {
        if a.len() != b.len() {
            return a.len() > b.len();
        }
        for (x, y) in a.iter().zip(b.iter()) {
            let sx = sort_of.get(x).unwrap();
            let sy = sort_of.get(y).unwrap();
            if sx != sy {
                return sx < sy;
            }
        }
        false
    };

    let mut best: std::collections::HashMap<String, Vec<String>> = sort_of
        .keys()
        .map(|id| (id.clone(), vec![id.clone()]))
        .collect();

    // Kahn's algorithm: only acyclic nodes are processed (cycles are skipped).
    let mut queue: std::collections::VecDeque<String> = {
        let mut roots: Vec<String> = indegree
            .iter()
            .filter(|(_, d)| **d == 0)
            .map(|(id, _)| id.clone())
            .collect();
        roots.sort_by_key(|id| sort_of.get(id).cloned().unwrap_or_default());
        roots.into()
    };
    let mut processed_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    while let Some(node) = queue.pop_front() {
        processed_ids.insert(node.clone());
        let base = best
            .get(&node)
            .cloned()
            .unwrap_or_else(|| vec![node.clone()]);
        let mut succ = successors.get(&node).cloned().unwrap_or_default();
        succ.sort_by_key(|id| sort_of.get(id).cloned().unwrap_or_default());
        for next in succ {
            let mut candidate = base.clone();
            candidate.push(next.clone());
            let current = best.get(&next).unwrap();
            if better(&candidate, current) {
                best.insert(next.clone(), candidate);
            }
            let d = indegree.get_mut(&next).unwrap();
            *d -= 1;
            if *d == 0 {
                queue.push_back(next);
            }
        }
    }

    let mut best_path: Vec<String> = Vec::new();
    for (id, path) in &best {
        // Only acyclic (processed) nodes contribute to the chain.
        if processed_ids.contains(id) && better(path, &best_path) {
            best_path = path.clone();
        }
    }
    // Kahn only processes acyclic nodes; any remainder is on a cycle.
    let cyclic = processed_ids.len() < node_count;
    let best_len = best_path.len();
    let truncated = truncated_nodes || cyclic || best_len > usize::from(CRITICAL_PATH_MAX_DEPTH);

    let mut path = Vec::with_capacity(best_len);
    for id in &best_path {
        if let Some(task) = task_opt(conn, project_id, id)? {
            path.push(task);
        }
    }
    // `length` is always the number of nodes in `path`.
    let length = path.len();
    let reason = if cyclic {
        Some("CYCLE")
    } else if length <= 1 {
        Some("SINGLE")
    } else {
        None
    };
    Ok(CriticalPath {
        project_id,
        path,
        length,
        truncated,
        reason,
    })
}

// ---------------------------------------------------------------------- //
// B9: graph data
// ---------------------------------------------------------------------- //

/// Nodes and edges for one project's graph.
pub(crate) fn graph_project(
    conn: &Connection,
    project_id: i64,
    depth: u8,
    max_nodes: usize,
    include_terminal: bool,
) -> Result<(crate::graph::GraphProject, bool)> {
    let status_filter = if include_terminal {
        ""
    } else {
        " AND status NOT IN ('done','archived','merged')"
    };
    let mut nodes: Vec<crate::graph::GraphNode> = Vec::new();
    let mut index: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    {
        let sql = format!(
            "SELECT id, title FROM tasks
              WHERE project_id = ?1 AND deleted_at IS NULL{status_filter}
              ORDER BY id_sort, id"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![project_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (id, title) = row?;
            index.insert(id.clone(), nodes.len());
            nodes.push(crate::graph::GraphNode { id, title });
        }
    }
    let total_nodes = nodes.len();
    let truncated = total_nodes > max_nodes;
    if truncated {
        nodes.truncate(max_nodes);
        index.retain(|_, i| *i < max_nodes);
    }

    let mut edges: Vec<(usize, usize)> = Vec::new();
    {
        let sql = format!(
            "{}
             SELECT blocker_id, task_id FROM effective
              GROUP BY blocker_id, task_id",
            effective_cte(depth)
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![project_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (blocker, task) = row?;
            if let (Some(&from), Some(&to)) = (index.get(&blocker), index.get(&task)) {
                edges.push((from, to));
            }
        }
    }
    // Cap edges too: edges whose endpoints survived are already dropped above,
    // but a dense graph can still exceed the cap.
    let mut truncated = truncated;
    if edges.len() > GRAPH_MAX_EDGES {
        edges.truncate(GRAPH_MAX_EDGES);
        truncated = true;
    }
    let name: String = conn.query_row(
        "SELECT COALESCE(name, root) FROM projects WHERE id = ?1",
        params![project_id],
        |r| r.get(0),
    )?;
    Ok((
        crate::graph::GraphProject {
            id: project_id,
            name,
            nodes,
            edges,
        },
        truncated,
    ))
}

/// Compare two critical paths by (length desc, id_sort sequence asc) across
/// projects. Returns true when `candidate` beats `current`.
fn better_path(
    candidate: &CriticalPath,
    current: &CriticalPath,
    conn: &Connection,
    candidate_pid: i64,
    current_pid: i64,
) -> Result<bool> {
    if candidate.length != current.length {
        return Ok(candidate.length > current.length);
    }
    let sort = |pid: i64, ids: &[String]| -> Result<Vec<String>> {
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            let s: String = conn.query_row(
                "SELECT id_sort FROM tasks WHERE project_id = ?1 AND id = ?2",
                params![pid, id],
                |r| r.get(0),
            )?;
            out.push(s);
        }
        Ok(out)
    };
    let a_ids: Vec<String> = candidate.path.iter().map(|t| t.id.clone()).collect();
    let b_ids: Vec<String> = current.path.iter().map(|t| t.id.clone()).collect();
    Ok(sort(candidate_pid, &a_ids)? < sort(current_pid, &b_ids)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    // 1-3: a poisoned store mutex must not take the store down.
    #[test]
    fn lock_recovers_from_poison() {
        let store = std::sync::Arc::new(Store::new(Connection::open_in_memory().unwrap()));
        let poisoner = std::sync::Arc::clone(&store);
        let _ = std::thread::spawn(move || {
            let _guard = poisoner.lock();
            panic!("poison the store mutex");
        })
        .join();
        // Recovers instead of panicking on the poisoned lock.
        let _guard = store.lock();
    }
}
