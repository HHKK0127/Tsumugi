// SPDX-License-Identifier: MIT OR Apache-2.0
//! Database invariants (spec F28).
//!
//! Each check is read-only and returns the offending rows. `run_all` is shared
//! by `doctor --deep` and `sandbox`, so a violation surfaces the same way in
//! both. Checks are intentionally low-noise: they only flag states the code
//! cannot legitimately produce.
//!
//! Note on `tasks.position`: it is a manual ordering *hint*, not a unique key.
//! `merge_apply` re-parents children without renumbering, so two siblings can
//! legitimately share a position; `list_tasks` breaks the tie with `id_sort`.
//! There is deliberately no `POSITION_DUPLICATE` check — it would be a
//! false-positive machine.

use anyhow::Result;
use rusqlite::Connection;

use crate::migrations::SCHEMA_VERSION;

/// One broken invariant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    /// Stable check name (e.g. `BLOCKERS_SELF_REFERENCE`).
    pub check: &'static str,
    pub project_id: i64,
    /// Human-readable detail naming the offending rows.
    pub detail: String,
    /// A command that reproduces (or repairs) the broken state.
    pub reproduce: &'static str,
    /// Errors fail `doctor --deep`; warnings are reported but do not.
    pub severity: Severity,
}

/// How seriously a violation is treated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warn,
}

impl Violation {
    fn new(check: &'static str, project_id: i64, detail: String, reproduce: &'static str) -> Self {
        Self {
            check,
            project_id,
            detail,
            reproduce,
            severity: Severity::Error,
        }
    }

    fn warn(check: &'static str, project_id: i64, detail: String, reproduce: &'static str) -> Self {
        Self {
            severity: Severity::Warn,
            ..Self::new(check, project_id, detail, reproduce)
        }
    }
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warn => "warn",
        }
    }
}

type Rows = Vec<(i64, String)>;

fn rows(conn: &Connection, sql: &str) -> Result<Rows> {
    let mut stmt = conn.prepare(sql)?;
    let collected = stmt
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Rows>>()?;
    Ok(collected)
}

/// Every invariant, evaluated over the whole database.
pub fn run_all(conn: &Connection) -> Result<Vec<Violation>> {
    let mut out = Vec::new();

    check_schema_version(conn, &mut out)?;
    collect(
        conn,
        &mut out,
        "TASK_ORPHAN_PROJECT",
        "SELECT t.project_id, t.id FROM tasks t
          WHERE NOT EXISTS (SELECT 1 FROM projects p WHERE p.id = t.project_id)",
        "re-run `tsumugi doctor --fix` after restoring from a backup",
    )?;
    collect(
        conn,
        &mut out,
        "ARCHIVED_REASON_INVALID",
        "SELECT project_id, id FROM tasks
          WHERE archived_reason IS NOT NULL
            AND archived_reason NOT IN ('manual','auto','source_removed','superseded')",
        "restore the affected rows from a backup (`tsumugi backup --list`)",
    )?;
    collect(
        conn,
        &mut out,
        "ARCHIVED_REASON_WITHOUT_ARCHIVE",
        "SELECT project_id, id FROM tasks
          WHERE archived_reason IS NOT NULL AND status NOT IN ('archived','merged')",
        "run `tsumugi doctor --fix` to clear the stale archived_reason",
    )?;
    collect(
        conn,
        &mut out,
        "SUPERSEDED_NOT_ARCHIVED",
        "SELECT project_id, id FROM tasks
          WHERE superseded_by IS NOT NULL AND status <> 'archived'",
        "inspect with `tsumugi doctor` and re-run the supersede",
    )?;
    collect(
        conn,
        &mut out,
        "BLOCKER_SELF_REFERENCE",
        "SELECT project_id, task_id FROM task_blockers WHERE task_id = blocker_id",
        "delete the row: DELETE FROM task_blockers WHERE task_id = blocker_id",
    )?;
    collect(
        conn,
        &mut out,
        "BLOCKER_DANGLING",
        "SELECT b.project_id, b.task_id FROM task_blockers b
          WHERE NOT EXISTS (
                  SELECT 1 FROM tasks t
                   WHERE t.project_id = b.project_id AND t.id = b.blocker_id)",
        "delete the dangling edge",
    )?;
    collect(
        conn,
        &mut out,
        "RELATION_SELF_REFERENCE",
        "SELECT project_id, task_id FROM task_relations
          WHERE project_id = related_project_id AND task_id = related_id",
        "delete the self-relation",
    )?;
    collect(
        conn,
        &mut out,
        "PARENT_PROJECT_MISMATCH",
        "SELECT c.project_id, c.id FROM tasks c
          JOIN tasks p ON p.project_id = c.project_id AND p.id = c.parent_id
          WHERE c.project_id <> p.project_id",
        "re-parent the row to a task in the same project",
    )?;
    collect(
        conn,
        &mut out,
        "ID_SORT_EMPTY",
        "SELECT project_id, id FROM tasks WHERE id_sort IS NULL OR id_sort = ''",
        "run `tsumugi doctor --fix` (backfills id_sort)",
    )?;
    collect(
        conn,
        &mut out,
        "PRIORITY_UNKNOWN",
        "SELECT project_id, id FROM tasks
          WHERE priority NOT IN ('urgent','high','medium','low')",
        "set the priority to one of urgent/high/medium/low",
    )?;
    collect(
        conn,
        &mut out,
        "ID_SORT_DUPLICATE",
        "SELECT project_id, id FROM tasks
          WHERE EXISTS (
              SELECT 1 FROM tasks o
               WHERE o.project_id = tasks.project_id
                 AND o.id_sort = tasks.id_sort
                 AND o.id <> tasks.id
          )",
        "run `tsumugi doctor --fix` (recomputes id_sort)",
    )?;
    collect(
        conn,
        &mut out,
        "MERGED_WITHOUT_TARGET",
        "SELECT project_id, id FROM tasks
          WHERE status = 'merged' AND (merged_into IS NULL OR merged_from_status IS NULL)",
        "restore from a backup; the merge was interrupted",
    )?;
    collect(
        conn,
        &mut out,
        "ACTIVITY_ORPHAN_PROJECT",
        "SELECT a.project_id, COALESCE(a.task_id, '') FROM activity_log a
          WHERE NOT EXISTS (SELECT 1 FROM projects p WHERE p.id = a.project_id)",
        "delete the orphaned activity rows",
    )?;
    collect(
        conn,
        &mut out,
        "SAVED_VIEW_EMPTY",
        "SELECT project_id, name FROM saved_views WHERE name = '' OR query = ''",
        "re-save the view with a non-empty name and query",
    )?;
    collect(
        conn,
        &mut out,
        "SAVED_VIEW_DUPLICATE_NAME",
        "SELECT project_id, MIN(name) FROM saved_views
          GROUP BY project_id, lower(trim(name)) HAVING COUNT(*) > 1",
        "delete or rename one of the colliding views",
    )?;
    collect(
        conn,
        &mut out,
        "COMPACTED_SUMMARY_EMPTY",
        "WITH latest AS (
             SELECT a.project_id, a.task_id, a.action, a.new_value,
                    ROW_NUMBER() OVER (PARTITION BY a.project_id, a.task_id ORDER BY a.id DESC) AS rn
               FROM activity_log a
              WHERE a.action IN ('compact','uncompact') AND a.task_id IS NOT NULL
                AND a.id > COALESCE((SELECT MAX(r.id) FROM activity_log r
                                      WHERE r.project_id = a.project_id
                                        AND r.task_id IS NULL AND r.action = 'replace'), 0)
         )
         SELECT project_id, task_id FROM latest
          WHERE rn = 1 AND action = 'compact'
            AND (new_value IS NULL OR trim(new_value) = '')",
        "restore the summary or run `tsumugi uncompact <id>`",
    )?;
    collect(
        conn,
        &mut out,
        "COMPACTED_ORIGINAL_MISSING",
        "WITH latest AS (
             SELECT a.project_id, a.task_id, a.action, a.old_value,
                    ROW_NUMBER() OVER (PARTITION BY a.project_id, a.task_id ORDER BY a.id DESC) AS rn
               FROM activity_log a
              WHERE a.action IN ('compact','uncompact') AND a.task_id IS NOT NULL
                AND a.id > COALESCE((SELECT MAX(r.id) FROM activity_log r
                                      WHERE r.project_id = a.project_id
                                        AND r.task_id IS NULL AND r.action = 'replace'), 0)
         )
         SELECT project_id, task_id FROM latest
          WHERE rn = 1 AND action = 'compact'
            AND (old_value IS NULL OR trim(old_value) = '')",
        "restore the archived original notes from backup or run `tsumugi uncompact <id>` after repair",
    )?;
    check_saved_views_runnable(conn, &mut out)?;
    check_defer_format(conn, &mut out)?;
    collect_warn(
        conn,
        &mut out,
        "DEFER_ON_DELETED",
        "SELECT project_id, id FROM tasks
          WHERE deleted_at IS NOT NULL AND defer_until IS NOT NULL",
        "clear defer_until on the deleted row (it has no effect)",
    )?;
    collect(
        conn,
        &mut out,
        "SOURCE_ORPHAN",
        "SELECT s.project_id, s.task_id FROM task_sources s
          WHERE NOT EXISTS (
              SELECT 1 FROM tasks t
               WHERE t.project_id = s.project_id AND t.id = s.task_id)",
        "run `tsumugi sync` to reconcile sources",
    )?;
    check_parent_cycles(conn, &mut out)?;
    check_supersede_cycles(conn, &mut out)?;
    check_blocked_drift(conn, &mut out)?;
    check_ready_no_blocked(conn, &mut out)?;
    check_why_order(conn, &mut out)?;
    check_unblocks_dangling(conn, &mut out)?;
    check_forced(conn, &mut out)?;
    check_critical_path(conn, &mut out)?;
    check_graph_nodes(conn, &mut out)?;

    Ok(out)
}

/// Every live (not deleted) task id in the project.
fn live_task_ids(conn: &Connection, project_id: i64) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT id FROM tasks WHERE project_id = ?1 AND deleted_at IS NULL ORDER BY id_sort",
    ) {
        if let Ok(rows) = stmt.query_map([project_id], |r| r.get::<_, String>(0)) {
            out = rows.flatten().collect();
        }
    }
    out
}

fn project_ids(conn: &Connection) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare("SELECT id FROM projects")?;
    let rows = stmt
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// `WHY_ORDER_INCONSISTENT`: the `ready` list must be non-decreasing under the
/// B6-1 four-tier key, and each task's `why` must be ordered the same way.
fn check_why_order(conn: &Connection, out: &mut Vec<Violation>) -> Result<()> {
    let now = crate::models::now_iso();
    for pid in project_ids(conn)? {
        let ids = crate::store::ready_ids_at(conn, pid, &now, false)?;
        let mut previous: Option<crate::store::TierKey> = None;
        for id in &ids {
            let key = crate::store::tier_key(conn, pid, id, &now)?;
            if let Some(prev) = &previous {
                if key < *prev {
                    out.push(Violation::new(
                        "WHY_ORDER_INCONSISTENT",
                        pid,
                        format!("#{id} is out of ready order"),
                        "check the ready ORDER BY (B6-1)",
                    ));
                    break;
                }
            }
            previous = Some(key);
        }
        for id in live_task_ids(conn, pid) {
            let reasons = crate::store::why_for(conn, pid, &id, &now)?;
            let keys = reasons
                .iter()
                .filter_map(|r| r.task_id.as_deref())
                .map(|t| crate::store::tier_key(conn, pid, t, &now))
                .collect::<Result<Vec<_>>>()?;
            if keys.windows(2).any(|w| w[1] < w[0]) {
                out.push(Violation::new(
                    "WHY_ORDER_INCONSISTENT",
                    pid,
                    format!("#{id} why reasons are out of order"),
                    "check why_for ordering (B6-2)",
                ));
            }
        }
    }
    Ok(())
}

/// `UNBLOCKS_DANGLING`: `unblocks` must only return ids that exist.
fn check_unblocks_dangling(conn: &Connection, out: &mut Vec<Violation>) -> Result<()> {
    let now = crate::models::now_iso();
    for pid in project_ids(conn)? {
        for id in live_task_ids(conn, pid) {
            let (tasks, _) = crate::store::unblocks(conn, pid, &id, &now)?;
            for task in tasks {
                let exists: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM tasks WHERE project_id = ?1 AND id = ?2",
                    rusqlite::params![pid, task.id],
                    |r| r.get(0),
                )?;
                if exists == 0 {
                    out.push(Violation::new(
                        "UNBLOCKS_DANGLING",
                        pid,
                        format!("unblocks(#{id}) returned missing #{}", task.id),
                        "check the reverse closure in unblocks",
                    ));
                }
            }
        }
    }
    Ok(())
}

fn check_schema_version(conn: &Connection, out: &mut Vec<Violation>) -> Result<()> {
    let version = crate::migrations::user_version(conn)?;
    if version != SCHEMA_VERSION {
        out.push(Violation::new(
            "SCHEMA_VERSION_MISMATCH",
            0,
            format!("user_version={version}, expected {SCHEMA_VERSION}"),
            "run `tsumugi migrate`",
        ));
    }
    Ok(())
}

fn collect(
    conn: &Connection,
    out: &mut Vec<Violation>,
    check: &'static str,
    sql: &str,
    reproduce: &'static str,
) -> Result<()> {
    collect_with(conn, out, check, sql, reproduce, false)
}

/// Like [`collect`], but reported as a warning.
fn collect_warn(
    conn: &Connection,
    out: &mut Vec<Violation>,
    check: &'static str,
    sql: &str,
    reproduce: &'static str,
) -> Result<()> {
    collect_with(conn, out, check, sql, reproduce, true)
}

fn collect_with(
    conn: &Connection,
    out: &mut Vec<Violation>,
    check: &'static str,
    sql: &str,
    reproduce: &'static str,
    warn: bool,
) -> Result<()> {
    let found = rows(conn, sql)?;
    if !found.is_empty() {
        let sample = found
            .iter()
            .take(3)
            .map(|(pid, id)| {
                if id.is_empty() {
                    format!("p{pid}")
                } else {
                    format!("p{pid}/#{id}")
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        let detail = format!("{} row(s): {sample}", found.len());
        out.push(if warn {
            Violation::warn(check, found[0].0, detail, reproduce)
        } else {
            Violation::new(check, found[0].0, detail, reproduce)
        });
    }
    Ok(())
}

/// `defer_until` values that are not strict UTC `YYYY-MM-DDTHH:MM:SSZ`.
fn check_defer_format(conn: &Connection, out: &mut Vec<Violation>) -> Result<()> {
    let mut stmt = conn
        .prepare("SELECT project_id, id, defer_until FROM tasks WHERE defer_until IS NOT NULL")?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (pid, id, value) in rows {
        if crate::models::parse_defer_until(&value).is_err() {
            out.push(Violation::new(
                "DEFER_FORMAT",
                pid,
                format!("#{id}: {value:?} is not YYYY-MM-DDTHH:MM:SSZ"),
                "clear or re-set the defer_until value",
            ));
        }
    }
    Ok(())
}

/// A `parent_id` chain that loops back on itself.
fn check_parent_cycles(conn: &Connection, out: &mut Vec<Violation>) -> Result<()> {
    let sql = "WITH RECURSIVE walk(project_id, start, id, depth) AS (
                   SELECT project_id, id, parent_id, 0 FROM tasks WHERE parent_id IS NOT NULL
                   UNION ALL
                   SELECT w.project_id, w.start, t.parent_id, w.depth + 1
                     FROM walk w
                     JOIN tasks t ON t.project_id = w.project_id AND t.id = w.id
                    WHERE w.depth < 64 AND t.parent_id IS NOT NULL
               )
               SELECT project_id, start FROM walk WHERE id = start";
    for (pid, id) in rows(conn, sql)? {
        out.push(Violation::new(
            "PARENT_CYCLE",
            pid,
            format!("#{id} is its own ancestor"),
            "break the cycle by clearing parent_id on one of the rows",
        ));
    }
    Ok(())
}

/// A `superseded_by` chain that loops back on itself.
fn check_supersede_cycles(conn: &Connection, out: &mut Vec<Violation>) -> Result<()> {
    let sql = "WITH RECURSIVE walk(project_id, start, id, depth) AS (
                   SELECT project_id, id, superseded_by, 0 FROM tasks WHERE superseded_by IS NOT NULL
                   UNION ALL
                   SELECT w.project_id, w.start, t.superseded_by, w.depth + 1
                     FROM walk w
                     JOIN tasks t ON t.project_id = w.project_id AND t.id = w.id
                    WHERE w.depth < 64 AND t.superseded_by IS NOT NULL
               )
               SELECT project_id, start FROM walk WHERE id = start";
    for (pid, id) in rows(conn, sql)? {
        out.push(Violation::new(
            "SUPERSEDE_CYCLE",
            pid,
            format!("#{id} supersedes itself transitively"),
            "clear superseded_by on one of the rows",
        ));
    }
    Ok(())
}

/// `blocked`/`todo` disagreeing with the effective-blocker graph.
fn check_blocked_drift(conn: &Connection, out: &mut Vec<Violation>) -> Result<()> {
    let projects: Vec<i64> = {
        let mut stmt = conn.prepare("SELECT id FROM projects")?;
        let rows = stmt
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    for pid in projects {
        let ids: Vec<String> = {
            let mut stmt = conn.prepare(
                "SELECT id FROM tasks WHERE project_id = ?1 AND deleted_at IS NULL ORDER BY id_sort",
            )?;
            let rows = stmt
                .query_map([pid], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        let drift = crate::store::blocked_status_plan(conn, pid, &ids)?;
        if !drift.is_empty() {
            let sample = drift
                .iter()
                .take(3)
                .map(|(id, old, new)| format!("#{id} {old}->{new}"))
                .collect::<Vec<_>>()
                .join(", ");
            out.push(Violation::new(
                "BLOCKED_STATE_DRIFT",
                pid,
                format!("{} task(s): {sample}", drift.len()),
                "run `tsumugi doctor --fix` or `tsumugi recompute --all`",
            ));
        }
    }
    Ok(())
}

/// Semantic: a task that the `ready` query returns must not have an open
/// effective blocker or an effective manual block.
fn check_ready_no_blocked(conn: &Connection, out: &mut Vec<Violation>) -> Result<()> {
    let projects: Vec<i64> = {
        let mut stmt = conn.prepare("SELECT id FROM projects")?;
        let rows = stmt
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    for pid in projects {
        let ready: Vec<String> = {
            let mut stmt = conn.prepare(
                "SELECT id FROM tasks t
                  WHERE t.project_id = ?1 AND t.status = 'todo' AND t.deleted_at IS NULL
                    AND NOT EXISTS (
                        SELECT 1 FROM task_blockers b
                        JOIN tasks bt ON bt.project_id = b.project_id AND bt.id = b.blocker_id
                         WHERE b.project_id = t.project_id AND b.task_id = t.id
                           AND bt.deleted_at IS NULL
                           AND bt.status NOT IN ('done','archived','merged')
                    )",
            )?;
            let rows = stmt
                .query_map([pid], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        for id in ready {
            let open = !crate::store::unresolved_blockers_of(conn, pid, &id)?.is_empty();
            let manual = crate::store::effective_manual_block(conn, pid, &id)?;
            if open || manual {
                out.push(Violation::new(
                    "READY_CONTAINS_BLOCKED",
                    pid,
                    format!("#{id} is returned by `ready` but is blocked"),
                    "run `tsumugi doctor --fix`",
                ));
            }
        }
    }
    Ok(())
}

/// A saved view's query is stored but has no execution engine yet, so this is
/// a conservative structural check: a query that is empty, contains control
/// characters, or has unbalanced quotes/brackets can never be valid under any
/// grammar. When a view-execution language lands, replace this with a real
/// parse/run and keep the same violation code.
fn check_saved_views_runnable(conn: &Connection, out: &mut Vec<Violation>) -> Result<()> {
    let mut stmt = conn.prepare("SELECT project_id, name, query FROM saved_views")?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (pid, name, query) in rows {
        if let Some(reason) = query_unrunnable(&query) {
            out.push(Violation::new(
                "SAVED_VIEW_UNRUNNABLE",
                pid,
                format!("view {name:?}: {reason}"),
                "re-save the view with a valid query",
            ));
        }
    }
    Ok(())
}

/// `None` when the string is plausibly a query; `Some(reason)` otherwise.
fn query_unrunnable(query: &str) -> Option<String> {
    if query.trim().is_empty() {
        return Some("query is empty".to_string());
    }
    if query.chars().any(|c| c.is_control()) {
        return Some("query contains a control character".to_string());
    }
    crate::ops::parse_strict(query).err().map(|e| e.to_string())
}

/// B7-4: forced-start bookkeeping.
fn check_forced(conn: &Connection, out: &mut Vec<Violation>) -> Result<()> {
    collect(
        conn,
        out,
        "FORCED_WITHOUT_REASON",
        "SELECT project_id, id FROM tasks
          WHERE forced_at IS NOT NULL
            AND (forced_reason IS NULL OR trim(forced_reason) = '')",
        "re-force with a reason, or clear forced_at",
    )?;
    collect(
        conn,
        out,
        "FORCED_ON_TERMINAL",
        "SELECT project_id, id FROM tasks
          WHERE forced_why IS NOT NULL AND status IN ('done','archived','merged')",
        "clear forced_why on the terminal task",
    )?;
    let now = crate::models::now_iso();
    for pid in project_ids(conn)? {
        let ids: Vec<String> = {
            let mut stmt = conn.prepare(
                "SELECT id FROM tasks
                  WHERE project_id = ?1 AND status = 'in_progress' AND forced_at IS NOT NULL
                  ORDER BY id_sort",
            )?;
            let rows = stmt
                .query_map([pid], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        for id in ids {
            if !crate::store::forced_active(conn, pid, &id, &now)? {
                out.push(Violation::warn(
                    "FORCED_STALE",
                    pid,
                    format!("#{id}: forced_at is set but the force is no longer active"),
                    "the reasons were resolved; complete the task or clear forced_at",
                ));
            }
        }
    }
    Ok(())
}

/// B8-4: the critical path must reference live tasks and be contiguous.
fn check_critical_path(conn: &Connection, out: &mut Vec<Violation>) -> Result<()> {
    for pid in project_ids(conn)? {
        let cp = crate::store::critical_path(conn, pid)?;
        for task in &cp.path {
            let exists: i64 = conn.query_row(
                "SELECT COUNT(*) FROM tasks WHERE project_id = ?1 AND id = ?2",
                rusqlite::params![pid, task.id],
                |r| r.get(0),
            )?;
            if exists == 0 {
                out.push(Violation::new(
                    "CRITICAL_PATH_DANGLING",
                    pid,
                    format!("critical_path returned missing #{}", task.id),
                    "check critical_path's node filter",
                ));
            }
        }
        for pair in cp.path.windows(2) {
            let (from, to) = (&pair[0].id, &pair[1].id);
            let connected: i64 = conn.query_row(
                &format!(
                    "{} SELECT COUNT(*) FROM effective WHERE blocker_id = ?2 AND task_id = ?3",
                    crate::store::effective_cte(crate::closure::RECOMPUTE_MAX_DEPTH)
                ),
                rusqlite::params![pid, from, to],
                |r| r.get(0),
            )?;
            if connected == 0 {
                out.push(Violation::new(
                    "CRITICAL_PATH_DISCONNECTED",
                    pid,
                    format!("#{from} -> #{to} is not an edge"),
                    "check the critical_path DP edges",
                ));
            }
        }
    }
    Ok(())
}

/// B9-4: every graph edge endpoint must be a real, listed task.
fn check_graph_nodes(conn: &Connection, out: &mut Vec<Violation>) -> Result<()> {
    for pid in project_ids(conn)? {
        let (graph, _) = crate::store::graph_project(
            conn,
            pid,
            crate::closure::RECOMPUTE_MAX_DEPTH,
            usize::MAX,
            true,
        )?;
        for node in &graph.nodes {
            let exists: i64 = conn.query_row(
                "SELECT COUNT(*) FROM tasks WHERE project_id = ?1 AND id = ?2",
                rusqlite::params![pid, node.id],
                |r| r.get(0),
            )?;
            if exists == 0 {
                out.push(Violation::new(
                    "GRAPH_NODE_MISSING",
                    pid,
                    format!("graph lists missing #{}", node.id),
                    "check graph_project's node query",
                ));
            }
        }
        for (from, to) in &graph.edges {
            if *from >= graph.nodes.len() || *to >= graph.nodes.len() {
                out.push(Violation::new(
                    "GRAPH_NODE_MISSING",
                    pid,
                    format!("graph edge {from}->{to} is out of range"),
                    "check graph_project's edge filter",
                ));
            }
        }
    }
    Ok(())
}
