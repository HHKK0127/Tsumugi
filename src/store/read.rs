// SPDX-License-Identifier: MIT OR Apache-2.0
//! Store `read` operations (split out of `store.rs`; API unchanged).

use super::*;

impl Store {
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
        sort_active(&mut flat);
        Ok(flat)
    }

    /// `get_active_tasks --ready-only`: open tasks with no open effective
    /// blocker, selected by one query that reuses `effective_cte` (the
    /// previous implementation queried `unresolved_blockers` once per task).
    pub(crate) fn get_active_tasks_ready(&self, project_id: i64) -> Result<Vec<Task>> {
        let conn = self.lock();
        let sql = format!(
            "{}
             SELECT {COLUMNS} FROM tasks
              WHERE project_id = ?1 AND deleted_at IS NULL
                AND status IN ('todo','in_progress','blocked')
                AND NOT EXISTS (SELECT 1 FROM open_blocker ob WHERE ob.tid = tasks.id)
              ORDER BY position, id_sort",
            effective_cte(crate::closure::RECOMPUTE_MAX_DEPTH)
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut flat = stmt
            .query_map(params![project_id], task_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        populate_tags_notes(&conn, project_id, &mut flat)?;
        sort_active(&mut flat);
        Ok(flat)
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

    pub(super) fn count_matching(
        &self,
        project_id: i64,
        ids: &[String],
        guard: &str,
    ) -> Result<usize> {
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

    /// Ancestor tasks of all *body_ids* in one query (anc CTE). Body ids are
    /// excluded; each ancestor appears once and carries tags/notes. Used by
    /// `ready --include-parents` (previously one query per body task and one
    /// `get_task` per ancestor).
    pub(crate) fn ancestor_tasks(&self, project_id: i64, body_ids: &[String]) -> Result<Vec<Task>> {
        if body_ids.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.lock();
        let depth = crate::closure::RECOMPUTE_MAX_DEPTH;
        let placeholders = (0..body_ids.len())
            .map(|i| format!("?{}", i + 2))
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "WITH RECURSIVE anc(task_id, ancestor_id, depth) AS (
                 SELECT id, parent_id, 0 FROM tasks
                  WHERE project_id = ?1 AND id IN ({placeholders})
                 UNION
                 SELECT a.task_id, t.parent_id, a.depth + 1
                   FROM anc a
                   JOIN tasks t ON t.project_id = ?1 AND t.id = a.ancestor_id
                  WHERE a.depth < {depth} AND t.parent_id IS NOT NULL
             )
             SELECT {COLUMNS} FROM tasks
              WHERE project_id = ?1
                AND id IN (SELECT ancestor_id FROM anc WHERE ancestor_id IS NOT NULL)
                AND id NOT IN ({placeholders})
              ORDER BY id_sort, id"
        );
        let pid = project_id;
        let mut refs: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(body_ids.len() + 1);
        refs.push(&pid);
        for id in body_ids {
            refs.push(id);
        }
        let mut stmt = conn.prepare(&sql)?;
        let mut tasks = stmt
            .query_map(refs.as_slice(), task_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        populate_tags_notes(&conn, project_id, &mut tasks)?;
        Ok(tasks)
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

fn sort_active(tasks: &mut [Task]) {
    tasks.sort_by(|a, b| {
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
}

fn fetch_tags_many(
    conn: &Connection,
    project_id: i64,
    ids: &[String],
) -> Result<HashMap<String, Vec<String>>> {
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let placeholders = (0..ids.len())
        .map(|i| format!("?{}", i + 2))
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!(
        "SELECT task_id, tag FROM tags
          WHERE project_id = ?1 AND task_id IN ({placeholders})
          ORDER BY task_id, tag"
    );
    let pid = project_id;
    let mut refs: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(ids.len() + 1);
    refs.push(&pid);
    for id in ids {
        refs.push(id);
    }
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(refs.as_slice(), |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    for row in rows {
        let (task_id, tag) = row?;
        out.entry(task_id).or_default().push(tag);
    }
    Ok(out)
}

fn fetch_notes_many(
    conn: &Connection,
    project_id: i64,
    ids: &[String],
) -> Result<HashMap<String, Vec<Note>>> {
    let mut out: HashMap<String, Vec<Note>> = HashMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let placeholders = (0..ids.len())
        .map(|i| format!("?{}", i + 2))
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!(
        "SELECT task_id, body, created_at FROM notes
          WHERE project_id = ?1 AND task_id IN ({placeholders})
          ORDER BY task_id, id"
    );
    let pid = project_id;
    let mut refs: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(ids.len() + 1);
    refs.push(&pid);
    for id in ids {
        refs.push(id);
    }
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(refs.as_slice(), |r| {
        Ok((
            r.get::<_, String>(0)?,
            Note {
                body: r.get(1)?,
                created_at: r.get(2)?,
            },
        ))
    })?;
    for row in rows {
        let (task_id, note) = row?;
        out.entry(task_id).or_default().push(note);
    }
    Ok(out)
}

fn populate_tags_notes(conn: &Connection, project_id: i64, tasks: &mut [Task]) -> Result<()> {
    let ids: Vec<String> = tasks.iter().map(|t| t.id.clone()).collect();
    let mut tags = fetch_tags_many(conn, project_id, &ids)?;
    let mut notes = fetch_notes_many(conn, project_id, &ids)?;
    for task in tasks {
        if let Some(found) = tags.remove(&task.id) {
            task.tags = found;
        }
        if let Some(found) = notes.remove(&task.id) {
            task.notes = found;
        }
    }
    Ok(())
}

/// Numeric priority rank (matches the ready ORDER BY).
pub(super) fn tier_priority_rank(priority: &str) -> i64 {
    match priority {
        "urgent" => 0,
        "high" => 1,
        "medium" => 2,
        "low" => 3,
        _ => 9,
    }
}

/// True when a `defer_until` value is strictly in the future of `now`.
pub(super) fn is_future(defer: Option<&str>, now: &str) -> bool {
    defer.map(|d| d > now).unwrap_or(false)
}

pub(super) fn row_to_ready(row: &rusqlite::Row<'_>) -> rusqlite::Result<ReadyRow> {
    Ok(ReadyRow {
        task: task_from_row(row)?,
        deferred: row.get::<_, i64>(21)? != 0,
    })
}

pub(super) fn collect_counts(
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

/// Maximum tree depth walked when recomputing `id_sort` (guards runaway data).
pub(super) const ID_SORT_MAX_DEPTH: usize = 16;

pub(super) fn format_cycle(path: &[String]) -> String {
    path.iter()
        .take(3)
        .map(|id| format!("#{id}"))
        .collect::<Vec<_>>()
        .join(" -> ")
}

// ---------------------------------------------------------------------- //
// B6: ordering, why, unblocks (connection-based so invariants can share them)
// ---------------------------------------------------------------------- //

/// A single task, or `None`.
pub(super) fn task_opt(conn: &Connection, project_id: i64, id: &str) -> Result<Option<Task>> {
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
pub(super) fn start_verdict(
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

pub(super) fn forced_info_conn(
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
pub(super) fn forced_active_conn(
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

/// Effective-blocker edges as `(blocker_id, task_id)`.
pub(super) fn effective_edges_conn(
    conn: &Connection,
    project_id: i64,
) -> Result<Vec<(String, String)>> {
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
pub(super) fn better_path(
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
