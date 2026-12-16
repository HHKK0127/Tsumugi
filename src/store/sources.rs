// SPDX-License-Identifier: MIT OR Apache-2.0
//! Store `sources` operations (split out of `store.rs`; API unchanged).

use super::*;

impl Store {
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
}

/// Whether `file` is inside one of `paths` (everything when `paths` is `None`).
pub(super) fn in_scope(file: &str, paths: Option<&[String]>) -> bool {
    paths
        .map(|prefixes| {
            prefixes
                .iter()
                .any(|p| file.starts_with(p.trim_end_matches('/')))
        })
        .unwrap_or(true)
}

/// Hash of a source comment: `sha1(file + normalize(text))`.
pub fn comment_hash(file: &str, text: &str) -> String {
    crate::hash::sha1_hex(format!("{file}{}", crate::similarity::normalize(text)).as_bytes())
}

/// True when *file* under *root* still contains a comment hashing to *hash*.
pub(super) fn file_contains_hash(root: &Path, file: &str, hash: &str, kinds: &[String]) -> bool {
    let found =
        crate::comments::scan(&[file.to_string()], kinds, &[], root, 5_000).unwrap_or_default();
    found.iter().any(|c| comment_hash(&c.path, &c.text) == hash)
}
