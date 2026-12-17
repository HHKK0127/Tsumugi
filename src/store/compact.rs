// SPDX-License-Identifier: MIT OR Apache-2.0
//! A11 body compaction: archive a done/archived task's description+notes into
//! one summary note, keeping the original body in `activity_log` (restorable
//! with `uncompact`).

use super::*;

use serde::{Deserialize, Serialize};

/// One task offered by `compact --older-than`.
#[derive(Debug, Clone)]
pub struct CompactCandidate {
    pub id: String,
    pub title: String,
    pub status: String,
    pub updated_at: String,
    pub note_count: usize,
    pub chars: usize,
    /// Original body: description plus note bodies joined by a blank line.
    pub body: String,
}

/// Paginated `compact --older-than` result.
#[derive(Debug, Clone)]
pub struct CompactPage {
    pub total: usize,
    pub truncated: bool,
    pub records: Vec<CompactCandidate>,
}

/// Read-only plan for `compact_apply`.
#[derive(Debug, Clone)]
pub struct CompactPlan {
    pub id: String,
    pub notes: usize,
    pub old_chars: usize,
    pub summary: String,
    pub summary_chars: usize,
}

/// Applied result of `compact_apply`.
#[derive(Debug, Clone)]
pub struct CompactOutcome {
    pub id: String,
    pub notes: usize,
    pub old_chars: usize,
    pub summary_chars: usize,
}

/// Read-only plan for `uncompact`.
#[derive(Debug, Clone)]
pub struct UncompactPlan {
    pub id: String,
    pub notes: usize,
    pub chars: usize,
}

/// Applied result of `uncompact`.
#[derive(Debug, Clone)]
pub struct UncompactOutcome {
    pub id: String,
    pub notes: usize,
    pub chars: usize,
}

#[derive(Debug, Serialize, Deserialize)]
struct ArchivedNote {
    body: String,
    created_at: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct ArchivedBody {
    description: Option<String>,
    notes: Vec<ArchivedNote>,
}

fn archived_body(description: Option<&str>, notes: &[Note]) -> ArchivedBody {
    ArchivedBody {
        description: description.map(str::to_string),
        notes: notes
            .iter()
            .map(|note| ArchivedNote {
                body: note.body.clone(),
                created_at: note.created_at.clone(),
            })
            .collect(),
    }
}

fn note_parts(description: Option<&str>, notes: &[Note]) -> String {
    let mut parts: Vec<&str> = Vec::new();
    if let Some(description) = description {
        if !description.trim().is_empty() {
            parts.push(description);
        }
    }
    for note in notes {
        parts.push(&note.body);
    }
    parts.join("\n\n")
}

/// The task body: description plus every note body.
fn task_body(description: Option<&str>, notes: &[Note]) -> String {
    note_parts(description, notes)
}

fn archived_text(archived: &ArchivedBody) -> String {
    let notes: Vec<Note> = archived
        .notes
        .iter()
        .map(|note| Note {
            body: note.body.clone(),
            created_at: note.created_at.clone(),
        })
        .collect();
    task_body(archived.description.as_deref(), &notes)
}

/// SQL predicate keeping `activity_log` rows after the project's latest
/// project-level `replace` marker. Task ids are reused by `--replace`, so rows
/// before that marker belong to a different task. `alias` aliases
/// `activity_log`; `project_expr` is its project id expression.
pub(crate) fn after_replace_boundary(alias: &str, project_expr: &str) -> String {
    format!(
        "{alias}.id > COALESCE((SELECT MAX(r.id) FROM activity_log r
                                 WHERE r.project_id = {project_expr}
                                   AND r.task_id IS NULL AND r.action = 'replace'), 0)"
    )
}

/// Whether the task's latest compaction event is `compact` (not `uncompact`).
fn is_compacted_conn(conn: &Connection, project_id: i64, task_id: &str) -> Result<bool> {
    let sql = format!(
        "SELECT a.action FROM activity_log a
          WHERE a.project_id = ?1 AND a.task_id = ?2
            AND a.action IN ('compact','uncompact')
            AND {}
          ORDER BY a.id DESC LIMIT 1",
        after_replace_boundary("a", "?1")
    );
    let action: Option<String> = conn
        .query_row(&sql, params![project_id, task_id], |r| r.get(0))
        .optional()?;
    Ok(action.as_deref() == Some("compact"))
}

/// `activity_log` archival row with full values (not truncated to 200 chars).
#[allow(clippy::too_many_arguments)]
fn insert_activity_full(
    conn: &Connection,
    project_id: i64,
    task_id: &str,
    action: &str,
    field: Option<&str>,
    old_value: Option<&str>,
    new_value: Option<&str>,
    at: &str,
) -> Result<()> {
    conn.execute(
        "INSERT INTO activity_log
             (project_id, task_id, actor, action, field, old_value, new_value, at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            project_id,
            task_id,
            resolve_actor(),
            action,
            field,
            old_value,
            new_value,
            at
        ],
    )?;
    Ok(())
}

fn compact_plan_conn(
    conn: &Connection,
    project_id: i64,
    task_id: &str,
    summary: &str,
) -> Result<CompactPlan> {
    let row: Option<(String, Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT status, deleted_at, description FROM tasks
              WHERE project_id = ?1 AND id = ?2",
            params![project_id, task_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let (status, deleted_at, description) =
        row.ok_or_else(|| coded("NOT_FOUND", format!("task #{task_id} not found")))?;
    if deleted_at.is_some() {
        return Err(coded(
            "VALIDATION",
            format!("cannot compact deleted task #{task_id}"),
        ));
    }
    if status != "done" && status != "archived" {
        return Err(coded(
            "VALIDATION",
            format!("cannot compact task #{task_id} with status {status:?} (only done/archived)"),
        ));
    }
    let summary = summary.trim();
    if summary.is_empty() {
        return Err(coded("VALIDATION", "summary must not be empty"));
    }
    if is_compacted_conn(conn, project_id, task_id)? {
        return Err(coded(
            "VALIDATION",
            format!("task #{task_id} is already compacted; run uncompact #{task_id} first"),
        ));
    }
    let notes = fetch_notes(conn, project_id, task_id)?;
    let body = task_body(description.as_deref(), &notes);
    if body.trim().is_empty() {
        return Err(coded(
            "VALIDATION",
            format!("task #{task_id} has no body to compact"),
        ));
    }
    Ok(CompactPlan {
        id: task_id.to_string(),
        notes: notes.len(),
        old_chars: body.chars().count(),
        summary: summary.to_string(),
        summary_chars: summary.chars().count(),
    })
}

/// Final note body for a compacted task, preserving an `ai-todo:#N`
/// `source_ref` marker from the original first note.
fn compacted_body(original_first: Option<&Note>, summary: &str) -> String {
    match original_first.and_then(|note| extract_source_ref(&note.body)) {
        Some(marker) if !summary.starts_with(&marker) => format!("{marker}\n\n{summary}"),
        _ => summary.to_string(),
    }
}

impl Store {
    /// Read-only plan for `compact_apply` (for `--dry-run` and its token).
    pub fn compact_plan(
        &self,
        project_id: i64,
        task_id: &str,
        summary: &str,
    ) -> Result<CompactPlan> {
        let conn = self.lock();
        compact_plan_conn(&conn, project_id, task_id, summary)
    }

    /// Candidate tasks for `compact --older-than` (read-only).
    pub fn compact_candidates(
        &self,
        project_id: i64,
        cutoff: &str,
        min_chars: usize,
    ) -> Result<Vec<CompactCandidate>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, title, status, updated_at, description FROM tasks
              WHERE project_id = ?1 AND deleted_at IS NULL
                AND status IN ('done','archived')
                AND updated_at <= ?2
              ORDER BY updated_at, id_sort, id",
        )?;
        let rows = stmt
            .query_map(params![project_id, cutoff], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut out = Vec::new();
        for (id, title, status, updated_at, description) in rows {
            if is_compacted_conn(&conn, project_id, &id)? {
                continue;
            }
            let notes = fetch_notes(&conn, project_id, &id)?;
            let body = task_body(description.as_deref(), &notes);
            let chars = body.chars().count();
            if body.trim().is_empty() || chars < min_chars {
                continue;
            }
            out.push(CompactCandidate {
                id,
                title,
                status,
                updated_at,
                note_count: notes.len(),
                chars,
                body,
            });
        }
        Ok(out)
    }

    /// Paginated candidate list (`compact --older-than`). `limit == 0` means
    /// all remaining records. `total` is the full candidate count and
    /// `truncated` says whether more records follow this page.
    pub fn compact_page(
        &self,
        project_id: i64,
        cutoff: &str,
        min_chars: usize,
        limit: usize,
        offset: usize,
    ) -> Result<CompactPage> {
        let all = self.compact_candidates(project_id, cutoff, min_chars)?;
        let total = all.len();
        let start = offset.min(total);
        let end = if limit == 0 {
            total
        } else {
            (start + limit).min(total)
        };
        let records = all[start..end].to_vec();
        let truncated = end < total;
        Ok(CompactPage {
            total,
            truncated,
            records,
        })
    }

    /// Whether a task is currently compacted (`compacted` marker).
    pub fn is_compacted(&self, project_id: i64, task_id: &str) -> Result<bool> {
        let conn = self.lock();
        is_compacted_conn(&conn, project_id, task_id)
    }

    /// Replace a done/archived task's description+notes with *summary*. The
    /// original body is archived as JSON in an `activity_log` row
    /// (`action=compact`).
    pub fn compact_apply(
        &self,
        project_id: i64,
        task_id: &str,
        summary: &str,
    ) -> Result<CompactOutcome> {
        let mut guard = self.lock();
        let tx = guard.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let plan = compact_plan_conn(&tx, project_id, task_id, summary)?;
        let description: Option<String> = tx.query_row(
            "SELECT description FROM tasks WHERE project_id = ?1 AND id = ?2",
            params![project_id, task_id],
            |r| r.get(0),
        )?;
        let original = fetch_notes(&tx, project_id, task_id)?;
        let archived = archived_body(description.as_deref(), &original);
        let archived_json = serde_json::to_string(&archived)?;
        let final_body = compacted_body(original.first(), &plan.summary);
        let ts = now_iso();
        tx.execute(
            "DELETE FROM notes WHERE project_id = ?1 AND task_id = ?2",
            params![project_id, task_id],
        )?;
        tx.execute(
            "INSERT INTO notes(project_id, task_id, body, created_at) VALUES(?1, ?2, ?3, ?4)",
            params![project_id, task_id, final_body, ts],
        )?;
        tx.execute(
            "UPDATE tasks SET description = NULL, updated_at = ?1, version = version + 1
              WHERE project_id = ?2 AND id = ?3",
            params![ts, project_id, task_id],
        )?;
        insert_activity_full(
            &tx,
            project_id,
            task_id,
            "compact",
            Some("body"),
            Some(&archived_json),
            Some(&plan.summary),
            &ts,
        )?;
        touch_project(&tx, project_id, &ts)?;
        tx.commit()?;
        Ok(CompactOutcome {
            id: plan.id,
            notes: plan.notes,
            old_chars: plan.old_chars,
            summary_chars: plan.summary_chars,
        })
    }
}

fn uncompact_state_conn(
    conn: &Connection,
    project_id: i64,
    task_id: &str,
) -> Result<(ArchivedBody, String)> {
    let exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM tasks WHERE project_id = ?1 AND id = ?2",
            params![project_id, task_id],
            |r| r.get(0),
        )
        .optional()?;
    if exists.is_none() {
        return Err(coded("NOT_FOUND", format!("task #{task_id} not found")));
    }
    let sql = format!(
        "SELECT a.action, a.old_value, a.new_value FROM activity_log a
          WHERE a.project_id = ?1 AND a.task_id = ?2
            AND a.action IN ('compact','uncompact')
            AND {}
          ORDER BY a.id DESC LIMIT 1",
        after_replace_boundary("a", "?1")
    );
    let row: Option<(String, Option<String>, Option<String>)> = conn
        .query_row(&sql, params![project_id, task_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?;
    let Some((action, old_value, new_value)) = row else {
        return Err(coded(
            "VALIDATION",
            format!("task #{task_id} is not compacted"),
        ));
    };
    if action != "compact" {
        return Err(coded(
            "VALIDATION",
            format!("task #{task_id} is not compacted"),
        ));
    }
    let summary = new_value.unwrap_or_default();
    if summary.trim().is_empty() {
        return Err(coded(
            "VALIDATION",
            format!("compacted summary for #{task_id} is empty; cannot uncompact"),
        ));
    }
    let archived: ArchivedBody =
        serde_json::from_str(old_value.as_deref().unwrap_or("")).map_err(|_| {
            coded(
                "INTERNAL",
                format!("archived original body for #{task_id} is missing or corrupt"),
            )
        })?;
    if archived.notes.is_empty() && archived.description.is_none() {
        return Err(coded(
            "INTERNAL",
            format!("archived original body for #{task_id} is empty"),
        ));
    }
    let original_first = archived.notes.first().map(|note| Note {
        body: note.body.clone(),
        created_at: note.created_at.clone(),
    });
    let expected = compacted_body(original_first.as_ref(), &summary);
    let current_description: Option<String> = conn.query_row(
        "SELECT description FROM tasks WHERE project_id = ?1 AND id = ?2",
        params![project_id, task_id],
        |r| r.get(0),
    )?;
    let current = fetch_notes(conn, project_id, task_id)?;
    if current_description.is_some() || current.len() != 1 || current[0].body != expected {
        return Err(coded(
            "VALIDATION",
            format!("task #{task_id} body changed since compaction; refusing to uncompact"),
        ));
    }
    Ok((archived, summary))
}

impl Store {
    /// Read-only plan for `uncompact`.
    pub fn uncompact_plan(&self, project_id: i64, task_id: &str) -> Result<UncompactPlan> {
        let conn = self.lock();
        let (archived, _summary) = uncompact_state_conn(&conn, project_id, task_id)?;
        Ok(UncompactPlan {
            id: task_id.to_string(),
            notes: archived.notes.len(),
            chars: archived_text(&archived).chars().count(),
        })
    }

    /// Restore a compacted task's original description+notes from its
    /// `compact` activity row.
    pub fn uncompact(&self, project_id: i64, task_id: &str) -> Result<UncompactOutcome> {
        let mut guard = self.lock();
        let tx = guard.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (archived, summary) = uncompact_state_conn(&tx, project_id, task_id)?;
        let ts = now_iso();
        tx.execute(
            "DELETE FROM notes WHERE project_id = ?1 AND task_id = ?2",
            params![project_id, task_id],
        )?;
        for note in &archived.notes {
            tx.execute(
                "INSERT INTO notes(project_id, task_id, body, created_at) VALUES(?1, ?2, ?3, ?4)",
                params![project_id, task_id, note.body, note.created_at],
            )?;
        }
        tx.execute(
            "UPDATE tasks SET description = ?1, updated_at = ?2, version = version + 1
              WHERE project_id = ?3 AND id = ?4",
            params![archived.description, ts, project_id, task_id],
        )?;
        let restored = format!("restored={} note(s)", archived.notes.len());
        insert_activity_full(
            &tx,
            project_id,
            task_id,
            "uncompact",
            Some("body"),
            Some(&summary),
            Some(&restored),
            &ts,
        )?;
        touch_project(&tx, project_id, &ts)?;
        tx.commit()?;
        Ok(UncompactOutcome {
            id: task_id.to_string(),
            notes: archived.notes.len(),
            chars: archived_text(&archived).chars().count(),
        })
    }
}
