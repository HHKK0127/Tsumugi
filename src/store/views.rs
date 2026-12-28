// SPDX-License-Identifier: MIT OR Apache-2.0
//! Store `views` operations (split out of `store.rs`; API unchanged).

use super::*;

impl Store {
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

    /// Read the activity log, newest first, scoped to a project.
    /// The `at` of the most recent transition into `in_progress`, if any. Used
    /// by `show` to report `in_progress_since` / `elapsed_seconds`.
    pub fn in_progress_since(&self, project_id: i64, id: &str) -> Result<Option<String>> {
        let conn = self.lock();
        let sql = format!(
            "SELECT a.at FROM activity_log a
              WHERE a.project_id = ?1 AND a.task_id = ?2 AND a.action = 'status'
                AND a.new_value = 'in_progress'
                AND {}
              ORDER BY a.id DESC LIMIT 1",
            super::compact::after_replace_boundary("a", "?1")
        );
        Ok(conn
            .query_row(&sql, params![project_id, id], |r| r.get(0))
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
                    assignee: r.get(4)?,
                    version: r.get(5)?,
                    blocked: r.get::<_, i64>(6)? != 0,
                    deferred: r.get::<_, i64>(7)? != 0,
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
}

/// The `list` query (the `ready` four-tier order over a status filter, with
/// the effective `blocked` flag).
pub(super) fn list_sql(status_count: usize, ready: bool, tag_count: usize) -> String {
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
         SELECT t.id, t.title, t.status, t.priority, t.assignee, t.version,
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

/// Pull `ai-todo:#<id>` from the head of a note body.
pub(super) fn extract_source_ref(body: &str) -> Option<String> {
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
