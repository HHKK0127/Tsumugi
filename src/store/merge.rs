// SPDX-License-Identifier: MIT OR Apache-2.0
//! Store `merge` operations (split out of `store.rs`; API unchanged).

use super::*;

impl Store {
    pub(super) fn load_sim_inputs(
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

    pub(super) fn fetch_row(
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
}

pub(super) fn last_segment(id: &str) -> &str {
    id.rsplit('.').next().unwrap_or(id)
}

pub(super) fn insert_alias(
    conn: &Connection,
    project_id: i64,
    task_id: &str,
    title: &str,
) -> Result<()> {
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

pub(super) fn row_title(conn: &Connection, project_id: i64, task_id: &str) -> Result<String> {
    Ok(conn.query_row(
        "SELECT title FROM tasks WHERE project_id = ?1 AND id = ?2",
        params![project_id, task_id],
        |r| r.get::<_, String>(0),
    )?)
}

/// True when *node* is a descendant of *ancestor* (bounded walk up the tree).
pub(super) fn is_descendant(
    conn: &Connection,
    project_id: i64,
    node: &str,
    ancestor: &str,
) -> Result<bool> {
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
