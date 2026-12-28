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

// Submodules (existing call paths are preserved by re-export).
mod views;
use views::*;
mod merge;
use merge::*;
mod sources;
pub use sources::*;
mod read;
pub use read::*;
mod relations;
pub(crate) use relations::*;
mod mutate;
pub use mutate::*;
mod compact;
pub(crate) use compact::after_replace_boundary;
pub use compact::*;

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

    /// Emit a `deprecated: old -> new` warning through the result warnings
    /// channel (MCP appends it to the tool response).
    pub(crate) fn warn_deprecated(&self, old: &str, new: &str) {
        self.warn(format!("deprecated: {old} -> {new}"));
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
}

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

/// One row of the `list` output.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ListRow {
    pub id: String,
    pub title: String,
    pub status: String,
    pub priority: String,
    pub assignee: Option<String>,
    pub tags: Vec<String>,
    pub blocked: bool,
    pub deferred: bool,
    pub version: i64,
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

fn opt_text(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Outcome of a blocked/todo recompute.
pub(crate) struct Recompute {
    pub changed: usize,
    pub truncated: bool,
    pub evaluated: usize,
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

fn priority_rank(priority: &str) -> u8 {
    Priority::parse(priority).map(|p| p.rank()).unwrap_or(9)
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
