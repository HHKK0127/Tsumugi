// SPDX-License-Identifier: MIT OR Apache-2.0
//! Store `relations` operations (split out of `store.rs`; API unchanged).

use super::*;

impl Store {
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
}

pub(super) fn descendant_ids(
    conn: &Connection,
    project_id: i64,
    task_id: &str,
) -> Result<Vec<String>> {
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
pub(super) fn direct_dependents(
    conn: &Connection,
    project_id: i64,
    blocker_id: &str,
) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT task_id FROM task_blockers WHERE project_id = ?1 AND blocker_id = ?2
          ORDER BY task_id",
    )?;
    let rows = stmt
        .query_map(params![project_id, blocker_id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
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

pub(super) fn load_sim_rows(conn: &Connection, project_id: i64) -> Result<HashMap<String, SimRow>> {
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

pub(super) fn load_blocker_edges(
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
pub(super) fn sim_ancestors(id: &str, rows: &HashMap<String, SimRow>) -> Vec<String> {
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
pub(super) fn sim_structural_blockers(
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

pub(super) fn sim_blocker_open(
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

pub(super) fn simulate_blocked_changes_conn(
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

/// Recompute `id_sort` for every descendant of *root_id* (`root` keeps its own).
pub(super) fn recompute_subtree(conn: &Connection, project_id: i64, root_id: &str) -> Result<()> {
    let mut visited = HashSet::new();
    recompute_descendants(conn, project_id, root_id, 0, &mut visited)
}

pub(super) fn recompute_descendants(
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
pub(super) fn ready_guards(alias: &str) -> String {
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
pub(super) fn ready_defer_guard(alias: &str) -> String {
    format!(
        "NOT EXISTS (SELECT 1 FROM ancestor_deferred ad WHERE ad.tid = {alias}.id)
            AND ({alias}.defer_until IS NULL OR {alias}.defer_until <= ?2)"
    )
}

pub(super) fn ready_cte() -> String {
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
pub(super) fn ready_sql(include_deferred: bool, sort_by_id: bool) -> String {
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

pub(super) fn unresolved_blockers_conn(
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
pub(super) fn task_state(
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
pub(super) fn ensure_blockable(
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
pub(super) fn ensure_blocker_live(
    conn: &Connection,
    project_id: i64,
    blocker_id: &str,
) -> Result<()> {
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
pub(super) fn ensure_parent_for_new(
    conn: &Connection,
    project_id: i64,
    parent: &str,
) -> Result<()> {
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
pub(super) fn ensure_parentable(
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
pub(super) fn log_relation(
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
pub(super) fn resolve_related(conn: &Connection, project_id: i64, related_id: &str) -> Result<i64> {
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
pub(super) fn add_relation(
    conn: &Connection,
    project_id: i64,
    task_id: &str,
    related_id: &str,
) -> Result<()> {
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

pub(super) fn remove_relation(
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
pub(super) fn supersede_task(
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

pub(super) fn add_blocker(
    conn: &Connection,
    project_id: i64,
    task_id: &str,
    blocker_id: &str,
) -> Result<()> {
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
pub(super) fn find_cycle(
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

/// The ancestor chain of *task_id* (nearest first, excluding itself).
pub(super) fn ancestor_ids_conn(
    conn: &Connection,
    project_id: i64,
    task_id: &str,
) -> Result<Vec<String>> {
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
pub(super) fn effective_defer(
    conn: &Connection,
    project_id: i64,
    task_id: &str,
) -> Result<Option<String>> {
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
