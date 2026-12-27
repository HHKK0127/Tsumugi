// SPDX-License-Identifier: MIT OR Apache-2.0
//! MCP note/activity, detail inspection and lifecycle tools.

use super::*;
use chrono::{Duration, SecondsFormat, Utc};
use rmcp::{tool, tool_router};

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ArchiveArgs {
    /// Ids to archive (moved to the 'archived' status).
    task_ids: Vec<String>,
    /// Also archive every descendant of each id.
    #[serde(default)]
    with_subtasks: bool,
    /// Optimistic lock: refuse with `VERSION_CONFLICT` when the stored version
    /// differs. Only valid with a single id.
    #[serde(default)]
    expected_version: Option<i64>,
    /// Recorded in the activity log.
    #[serde(default)]
    reason: Option<String>,
    /// Report what would be archived without writing.
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    project: Option<String>,
    /// The `plan_token` returned by a previous `dry_run`; a mismatch is
    /// `PLAN_TOKEN_MISMATCH` and writes nothing (optional).
    #[serde(default)]
    plan_token: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct UnarchiveArgs {
    /// Ids to move back to the 'todo' status.
    task_ids: Vec<String>,
    /// Optimistic lock: refuse with `VERSION_CONFLICT` when the stored version
    /// differs. Only valid with a single id.
    #[serde(default)]
    expected_version: Option<i64>,
    /// Report what would be restored to 'todo' without writing.
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    project: Option<String>,
    /// The `plan_token` returned by a previous `dry_run`; a mismatch is
    /// `PLAN_TOKEN_MISMATCH` and writes nothing (optional).
    #[serde(default)]
    plan_token: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct RestoreArgs {
    /// Ids of soft-deleted / archived tasks to bring back.
    task_ids: Vec<String>,
    /// Also restore descendants (default true).
    #[serde(default = "default_true")]
    with_subtasks: bool,
    /// Dry run (no writes).
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    project: Option<String>,
    /// The `plan_token` returned by a previous `dry_run`; a mismatch is
    /// `PLAN_TOKEN_MISMATCH` and writes nothing (optional).
    #[serde(default)]
    plan_token: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct PurgeArgs {
    /// Ids of tasks to remove permanently (cannot be undone).
    task_ids: Vec<String>,
    /// Dry run (no writes).
    #[serde(default)]
    dry_run: bool,
    /// Allow purging tasks that are not soft-deleted yet.
    #[serde(default)]
    force: bool,
    #[serde(default)]
    project: Option<String>,
    /// The `plan_token` returned by a previous `dry_run`; a mismatch is
    /// `PLAN_TOKEN_MISMATCH` and writes nothing (optional).
    #[serde(default)]
    plan_token: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct DeleteTaskArgs {
    /// Ids to delete.
    task_ids: Vec<String>,
    /// Also delete subtasks (default true); when false subtasks are promoted.
    #[serde(default = "default_true")]
    with_subtasks: bool,
    /// Permanently remove instead of soft-deleting (delegates to `purge`).
    #[serde(default)]
    purge: bool,
    /// Dry run (no writes).
    #[serde(default)]
    dry_run: bool,
    /// Allow purging tasks that are not soft-deleted yet.
    #[serde(default)]
    force: Option<bool>,
    #[serde(default)]
    project: Option<String>,
    /// The `plan_token` returned by a previous `dry_run`; a mismatch is
    /// `PLAN_TOKEN_MISMATCH` and writes nothing (optional).
    #[serde(default)]
    plan_token: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct NoteArgs {
    /// Task ids (exactly one).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    task_ids: Option<Vec<String>>,
    /// Deprecated alias for `task_ids`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    task_id: Option<String>,
    /// Note body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    body: Option<String>,
    /// Deprecated alias for `body`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    note: Option<String>,
    /// Report the note that would be added without writing.
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    project: Option<String>,
    /// The `plan_token` returned by a previous `dry_run`; a mismatch is
    /// `PLAN_TOKEN_MISMATCH` and writes nothing (optional).
    #[serde(default)]
    plan_token: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct GetTaskArgs {
    /// Task ids (exactly one; a leading `t#` or `#` is allowed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    task_ids: Option<Vec<String>>,
    /// Deprecated alias for `task_ids`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    task_id: Option<String>,
    #[serde(default)]
    project: Option<String>,
}

pub(super) fn default_true() -> bool {
    true
}

// --------------------------------------------------------------------------- //
// Server
// --------------------------------------------------------------------------- //

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ActivityArgs {
    /// Return the M5 output contract (single JSON object).
    #[serde(default)]
    json: bool,
    /// Only entries for this task (array of one), plus project-level `replace`
    /// markers (history before a `replace` row belongs to a different task
    /// reusing the id).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    task_ids: Option<Vec<String>>,
    /// Deprecated alias for `task_ids`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    task_id: Option<String>,
    /// Only entries at or after this ISO timestamp.
    #[serde(default)]
    since: Option<String>,
    /// Maximum entries to return (default 50).
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    project: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct CompactArgs {
    /// Only tasks whose updated_at is older than this many days.
    older_than: u32,
    /// Minimum total body characters to report (default 200).
    #[serde(default)]
    min_chars: Option<usize>,
    /// Maximum candidates to return (default 10; 0 = all).
    #[serde(default)]
    limit: Option<usize>,
    /// Number of candidates to skip (for paging; default 0).
    #[serde(default)]
    offset: Option<usize>,
    /// Return the M5 JSON output contract.
    #[serde(default)]
    json: bool,
    #[serde(default)]
    project: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct CompactApplyArgs {
    /// Task ids (exactly one; a leading `t#` or `#` is allowed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    task_ids: Option<Vec<String>>,
    /// Deprecated alias for `task_ids`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    task_id: Option<String>,
    /// Non-empty summary to keep as the only note.
    summary: String,
    /// Report what would change without writing.
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    project: Option<String>,
    /// The `plan_token` returned by a previous `dry_run`; a mismatch is
    /// `PLAN_TOKEN_MISMATCH` and writes nothing (optional).
    #[serde(default)]
    plan_token: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct UncompactArgs {
    /// Task ids (exactly one; a leading `t#` or `#` is allowed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    task_ids: Option<Vec<String>>,
    /// Deprecated alias for `task_ids`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    task_id: Option<String>,
    /// Report what would change without writing.
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    project: Option<String>,
    /// The `plan_token` returned by a previous `dry_run`; a mismatch is
    /// `PLAN_TOKEN_MISMATCH` and writes nothing (optional).
    #[serde(default)]
    plan_token: Option<String>,
}

#[tool_router(router = tool_router_note, vis = "pub(super)")]
impl TodoServer {
    #[tool(description = "Archive one or more tasks (moves them to the 'archived' status).")]
    async fn archive_task(
        &self,
        Parameters(args): Parameters<ArchiveArgs>,
    ) -> Result<CallToolResult, McpError> {
        let (project_id, _root, _) = self.resolve(args.project.as_deref()).map_err(internal)?;
        let fingerprint = args_fingerprint(&args);
        let ids: Vec<String> = args.task_ids.iter().map(|s| clean_id(s)).collect();
        if args.dry_run || args.plan_token.is_some() {
            let lines = if let Some(expected) = args.expected_version {
                if ids.len() != 1 {
                    return error_result_details(
                        "VALIDATION",
                        "expected_version requires exactly one task id",
                        Some("pass exactly one task_ids entry, or omit expected_version"),
                        json!({ "task_ids": ids }),
                    );
                }
                let id = &ids[0];
                let outcome = self
                    .store
                    .check_complete(project_id, id, Some(expected))
                    .map_err(internal)?;
                match outcome {
                    crate::store::CompleteOutcome::Completed { .. } => {
                        vec![format!(
                            "dry-run: would archive #{id} (now archived){}",
                            if args.with_subtasks {
                                " (and their subtasks)"
                            } else {
                                ""
                            }
                        )]
                    }
                    crate::store::CompleteOutcome::VersionConflict {
                        task_id,
                        expected,
                        actual,
                    } => {
                        return error_result_details(
                            "VERSION_CONFLICT",
                            &format!(
                                "#{task_id} changed: expected version {expected}, found {actual}"
                            ),
                            Some("re-read the task and retry with the new version"),
                            json!({ "task_id": task_id, "expected": expected, "actual": actual }),
                        );
                    }
                    crate::store::CompleteOutcome::NotFound { task_id } => {
                        return error_result_details(
                            "NOT_FOUND",
                            &format!("task {task_id:?} not found"),
                            None,
                            json!({ "task_id": task_id }),
                        );
                    }
                }
            } else {
                let mut targets = Vec::new();
                for id in &ids {
                    if let Some((title, status, _, _)) =
                        self.store.task_state(project_id, id).map_err(internal)?
                    {
                        targets.push(format!("#{id} {title} ({status})"));
                    }
                }
                let mut lines = vec![format!(
                    "dry-run: would archive {} task(s){}",
                    targets.len(),
                    if args.with_subtasks {
                        " (and their subtasks)"
                    } else {
                        ""
                    }
                )];
                for target in &targets {
                    lines.push(format!("- {target}"));
                }
                lines
            };
            let versions = versions_of(&self.store, project_id, &ids)?;
            let token = preview_token(project_id, &versions, &lines, &fingerprint);
            if args.dry_run {
                return dry_run_result(project_id, lines, token);
            }
            if let Some(result) = plan_token_mismatch(&args.plan_token, &token) {
                return result;
            }
        }
        if let Some(expected) = args.expected_version {
            if ids.len() != 1 {
                return error_result_details(
                    "VALIDATION",
                    "expected_version requires exactly one task id",
                    Some("pass exactly one task_ids entry, or omit expected_version"),
                    json!({ "task_ids": ids }),
                );
            }
            let id = &ids[0];
            return match self.store.set_status_versioned(
                project_id,
                id,
                Status::Archived,
                args.with_subtasks,
                args.reason.as_deref(),
                Some(expected),
            ) {
                Ok(crate::store::CompleteOutcome::Completed { affected }) => text_result_with(
                    format!("Archived {affected} task(s)."),
                    state_many(&self.store, project_id, &ids)?,
                ),
                Ok(crate::store::CompleteOutcome::VersionConflict {
                    task_id,
                    expected,
                    actual,
                }) => error_result_details(
                    "VERSION_CONFLICT",
                    &format!("#{task_id} changed: expected version {expected}, found {actual}"),
                    Some("re-read the task and retry with the new version"),
                    json!({ "task_id": task_id, "expected": expected, "actual": actual }),
                ),
                Ok(crate::store::CompleteOutcome::NotFound { task_id }) => error_result_details(
                    "NOT_FOUND",
                    &format!("task {task_id:?} not found"),
                    None,
                    json!({ "task_id": task_id }),
                ),
                Err(err) => error_result_details("INTERNAL", &format!("{err}"), None, json!({})),
            };
        }
        let affected = self
            .store
            .set_status_many(project_id, &ids, Status::Archived, args.with_subtasks)
            .map_err(internal)?;
        text_result_with(
            format!("Archived {affected} task(s)."),
            state_many(&self.store, project_id, &ids)?,
        )
    }

    #[tool(description = "Move one or more archived/done tasks back to the 'todo' status.")]
    async fn unarchive_task(
        &self,
        Parameters(args): Parameters<UnarchiveArgs>,
    ) -> Result<CallToolResult, McpError> {
        let (project_id, _root, _) = self.resolve(args.project.as_deref()).map_err(internal)?;
        let fingerprint = args_fingerprint(&args);
        let ids: Vec<String> = args.task_ids.iter().map(|s| clean_id(s)).collect();
        if args.dry_run || args.plan_token.is_some() {
            let lines = if let Some(expected) = args.expected_version {
                if ids.len() != 1 {
                    return error_result_details(
                        "VALIDATION",
                        "expected_version requires exactly one task id",
                        Some("pass exactly one task_ids entry, or omit expected_version"),
                        json!({ "task_ids": ids }),
                    );
                }
                let id = &ids[0];
                let outcome = self
                    .store
                    .check_complete(project_id, id, Some(expected))
                    .map_err(internal)?;
                match outcome {
                    crate::store::CompleteOutcome::Completed { .. } => {
                        vec![format!("dry-run: would unarchive #{id} (now todo)")]
                    }
                    crate::store::CompleteOutcome::VersionConflict {
                        task_id,
                        expected,
                        actual,
                    } => {
                        return error_result_details(
                            "VERSION_CONFLICT",
                            &format!(
                                "#{task_id} changed: expected version {expected}, found {actual}"
                            ),
                            Some("re-read the task and retry with the new version"),
                            json!({ "task_id": task_id, "expected": expected, "actual": actual }),
                        );
                    }
                    crate::store::CompleteOutcome::NotFound { task_id } => {
                        return error_result_details(
                            "NOT_FOUND",
                            &format!("task {task_id:?} not found"),
                            None,
                            json!({ "task_id": task_id }),
                        );
                    }
                }
            } else {
                let mut targets = Vec::new();
                for id in &ids {
                    if let Some((title, status, _, _)) =
                        self.store.task_state(project_id, id).map_err(internal)?
                    {
                        targets.push(format!("#{id} {title} ({status})"));
                    }
                }
                let mut lines = vec![format!(
                    "dry-run: would move {} task(s) to todo",
                    targets.len()
                )];
                for target in &targets {
                    lines.push(format!("- {target}"));
                }
                lines
            };
            let versions = versions_of(&self.store, project_id, &ids)?;
            let token = preview_token(project_id, &versions, &lines, &fingerprint);
            if args.dry_run {
                return dry_run_result(project_id, lines, token);
            }
            if let Some(result) = plan_token_mismatch(&args.plan_token, &token) {
                return result;
            }
        }
        if let Some(expected) = args.expected_version {
            if ids.len() != 1 {
                return error_result_details(
                    "VALIDATION",
                    "expected_version requires exactly one task id",
                    Some("pass exactly one task_ids entry, or omit expected_version"),
                    json!({ "task_ids": ids }),
                );
            }
            let id = &ids[0];
            return match self.store.set_status_versioned(
                project_id,
                id,
                Status::Todo,
                false,
                None,
                Some(expected),
            ) {
                Ok(crate::store::CompleteOutcome::Completed { affected }) => text_result_with(
                    format!("Unarchived {affected} task(s)."),
                    state_many(&self.store, project_id, &ids)?,
                ),
                Ok(crate::store::CompleteOutcome::VersionConflict {
                    task_id,
                    expected,
                    actual,
                }) => error_result_details(
                    "VERSION_CONFLICT",
                    &format!("#{task_id} changed: expected version {expected}, found {actual}"),
                    Some("re-read the task and retry with the new version"),
                    json!({ "task_id": task_id, "expected": expected, "actual": actual }),
                ),
                Ok(crate::store::CompleteOutcome::NotFound { task_id }) => error_result_details(
                    "NOT_FOUND",
                    &format!("task {task_id:?} not found"),
                    None,
                    json!({ "task_id": task_id }),
                ),
                Err(err) => error_result_details("INTERNAL", &format!("{err}"), None, json!({})),
            };
        }
        let affected = self
            .store
            .set_status_many(project_id, &ids, Status::Todo, false)
            .map_err(internal)?;
        text_result_with(
            format!("Unarchived {affected} task(s)."),
            state_many(&self.store, project_id, &ids)?,
        )
    }

    #[tool(description = "Restore one or more soft-deleted / archived tasks.")]
    async fn restore_task(
        &self,
        Parameters(args): Parameters<RestoreArgs>,
    ) -> Result<CallToolResult, McpError> {
        let (project_id, _root, _) = self.resolve(args.project.as_deref()).map_err(internal)?;
        let fingerprint = args_fingerprint(&args);
        let ids: Vec<String> = args.task_ids.iter().map(|s| clean_id(s)).collect();
        match crate::plan::restore(
            &self.store,
            project_id,
            &ids,
            args.with_subtasks,
            args.dry_run,
        ) {
            Ok(plan) => {
                let rendered = crate::plan::render(&plan);
                let version_ids: Vec<String> = match &plan {
                    crate::plan::Plan::Restore(restore) => restore
                        .targets
                        .iter()
                        .map(|target| target.id.clone())
                        .chain(restore.descendants.iter().map(|d| d.id.clone()))
                        .collect(),
                    _ => Vec::new(),
                };
                let versions = versions_of(&self.store, project_id, &version_ids)?;
                let token = plan_token_with_inputs(project_id, &versions, &rendered, &fingerprint);
                if args.dry_run {
                    return dry_run_plan_result(rendered, token);
                }
                if let Some(result) = plan_token_mismatch(&args.plan_token, &token) {
                    return result;
                }
                match crate::plan::commit(&self.store, &plan) {
                    Ok(outcome) => text_result_with(
                        crate::plan::summary(&plan, &outcome),
                        state_many_deleted(&self.store, project_id, &ids)?,
                    ),
                    Err(err) => {
                        error_result_details("INTERNAL", &format!("{err}"), None, json!({}))
                    }
                }
            }
            Err(err) => error_result_details("VALIDATION", &format!("{err}"), None, json!({})),
        }
    }

    #[tool(description = "Permanently remove tasks (cannot be undone).")]
    async fn purge_task(
        &self,
        Parameters(args): Parameters<PurgeArgs>,
    ) -> Result<CallToolResult, McpError> {
        let (project_id, _root, _) = self.resolve(args.project.as_deref()).map_err(internal)?;
        let fingerprint = args_fingerprint(&args);
        let ids: Vec<String> = args.task_ids.iter().map(|s| clean_id(s)).collect();
        self.run_purge(
            project_id,
            &ids,
            args.force,
            args.dry_run,
            &args.plan_token,
            &fingerprint,
        )
    }

    #[tool(description = "Return one task in full (the CLI `show` record, as JSON).")]
    async fn get_task(
        &self,
        Parameters(args): Parameters<GetTaskArgs>,
    ) -> Result<CallToolResult, McpError> {
        let (project_id, root, _) = self.resolve(args.project.as_deref()).map_err(internal)?;
        let raw_id = match resolve_single_task_id(
            &self.store,
            args.task_ids.as_deref(),
            args.task_id.as_deref(),
        ) {
            Ok(id) => id,
            Err(message) => return error_result_details("VALIDATION", message, None, json!({})),
        };
        let id = clean_id(&raw_id);
        match crate::ops::task_detail_json(&self.store, project_id, &root, &id).map_err(internal)? {
            Some(value) => {
                let text = serde_json::to_string(&value).unwrap_or_default();
                text_result_with(text, value)
            }
            None => error_result_details(
                "NOT_FOUND",
                &format!("task {id:?} not found"),
                None,
                json!({ "task_id": id }),
            ),
        }
    }

    #[tool(description = "Delete one or more tasks (and their subtasks by default).")]
    async fn delete_task(
        &self,
        Parameters(args): Parameters<DeleteTaskArgs>,
    ) -> Result<CallToolResult, McpError> {
        let (project_id, _root, _) = self.resolve(args.project.as_deref()).map_err(internal)?;
        let fingerprint = args_fingerprint(&args);
        let ids: Vec<String> = args.task_ids.iter().map(|s| clean_id(s)).collect();
        if args.purge {
            // `delete_task(purge=true)` is a thin alias for the `purge` tool.
            return self.run_purge(
                project_id,
                &ids,
                args.force.unwrap_or(false),
                args.dry_run,
                &args.plan_token,
                &fingerprint,
            );
        }
        self.run_delete(
            project_id,
            &ids,
            args.with_subtasks,
            args.dry_run,
            &args.plan_token,
            &fingerprint,
        )
    }

    fn run_delete(
        &self,
        project_id: i64,
        ids: &[String],
        with_subtasks: bool,
        dry_run: bool,
        plan_token: &Option<String>,
        fingerprint: &str,
    ) -> Result<CallToolResult, McpError> {
        match crate::plan::delete(&self.store, project_id, ids, with_subtasks, dry_run) {
            Ok(plan) => {
                let rendered = crate::plan::render(&plan);
                let version_ids: Vec<String> = match &plan {
                    crate::plan::Plan::Delete(delete) => delete
                        .targets
                        .iter()
                        .map(|target| target.id.clone())
                        .chain(delete.descendants.iter().map(|d| d.id.clone()))
                        .collect(),
                    _ => Vec::new(),
                };
                let versions = versions_of(&self.store, project_id, &version_ids)?;
                let token = plan_token_with_inputs(project_id, &versions, &rendered, fingerprint);
                if dry_run {
                    return dry_run_plan_result(rendered, token);
                }
                if let Some(result) = plan_token_mismatch(plan_token, &token) {
                    return result;
                }
                match crate::plan::commit(&self.store, &plan) {
                    Ok(outcome) => text_result_with(
                        crate::plan::summary(&plan, &outcome),
                        state_many_deleted(&self.store, project_id, ids)?,
                    ),
                    Err(err) => {
                        error_result_details("INTERNAL", &format!("{err}"), None, json!({}))
                    }
                }
            }
            Err(err) => error_result_details("VALIDATION", &format!("{err}"), None, json!({})),
        }
    }

    fn run_purge(
        &self,
        project_id: i64,
        ids: &[String],
        force: bool,
        dry_run: bool,
        plan_token: &Option<String>,
        fingerprint: &str,
    ) -> Result<CallToolResult, McpError> {
        match crate::plan::purge(&self.store, project_id, ids, force, dry_run) {
            Ok(plan) => {
                let rendered = crate::plan::render(&plan);
                let version_ids: Vec<String> = match &plan {
                    crate::plan::Plan::Purge(purge) => purge
                        .targets
                        .iter()
                        .map(|target| target.id.clone())
                        .collect(),
                    _ => Vec::new(),
                };
                let versions = versions_of(&self.store, project_id, &version_ids)?;
                let token = plan_token_with_inputs(project_id, &versions, &rendered, fingerprint);
                if dry_run {
                    return dry_run_plan_result(rendered, token);
                }
                if let Some(result) = plan_token_mismatch(plan_token, &token) {
                    return result;
                }
                match crate::plan::commit(&self.store, &plan) {
                    Ok(outcome) => {
                        // Purged rows are gone; report the count, not the (empty) rows.
                        let purged = match &outcome {
                            crate::plan::CommitOutcome::Purge { purged } => *purged,
                            _ => 0,
                        };
                        text_result_with(
                            crate::plan::summary(&plan, &outcome),
                            state_purged(purged),
                        )
                    }
                    Err(err) => {
                        error_result_details("INTERNAL", &format!("{err}"), None, json!({}))
                    }
                }
            }
            Err(err) => error_result_details("VALIDATION", &format!("{err}"), None, json!({})),
        }
    }

    #[tool(description = "Attach a timestamped note to a task.")]
    async fn add_note(
        &self,
        Parameters(args): Parameters<NoteArgs>,
    ) -> Result<CallToolResult, McpError> {
        let (project_id, _root, _) = self.resolve(args.project.as_deref()).map_err(internal)?;
        let raw_id = match resolve_single_task_id(
            &self.store,
            args.task_ids.as_deref(),
            args.task_id.as_deref(),
        ) {
            Ok(id) => id,
            Err(message) => return error_result_details("VALIDATION", message, None, json!({})),
        };
        let body = match resolve_body(&self.store, args.body.as_deref(), args.note.as_deref()) {
            Ok(Some(body)) => body,
            Ok(None) => String::new(),
            Err(message) => return error_result_details("VALIDATION", message, None, json!({})),
        };
        let fingerprint = args_fingerprint(&args);
        let id = clean_id(&raw_id);
        if body.trim().is_empty() {
            return error_result_details(
                "VALIDATION",
                "body must not be empty",
                None,
                json!({ "task_ids": [id] }),
            );
        }
        if self
            .store
            .get_task(project_id, &id)
            .map_err(internal)?
            .is_none()
        {
            return error_result_details(
                "NOT_FOUND",
                &format!("task {id:?} not found"),
                None,
                json!({ "task_id": id }),
            );
        }
        if args.dry_run || args.plan_token.is_some() {
            let lines = vec![format!(
                "dry-run: would add a {}-char note to #{}",
                body.chars().count(),
                id
            )];
            let versions = versions_of(&self.store, project_id, std::slice::from_ref(&id))?;
            let token = preview_token(project_id, &versions, &lines, &fingerprint);
            if args.dry_run {
                return dry_run_result(project_id, lines, token);
            }
            if let Some(result) = plan_token_mismatch(&args.plan_token, &token) {
                return result;
            }
        }
        match self
            .store
            .add_note(project_id, &id, &body)
            .map_err(internal)?
        {
            Some((note_id, _)) => {
                let mut value = state_single(&self.store, project_id, &id)?;
                value["note_id"] = json!(note_id);
                text_result_with(format!("Added note to #{id}."), value)
            }
            None => error_result_details(
                "NOT_FOUND",
                &format!("task {id:?} not found"),
                None,
                json!({ "task_id": id }),
            ),
        }
    }

    #[tool(description = "Show the activity log (newest first).")]
    async fn activity(
        &self,
        Parameters(args): Parameters<ActivityArgs>,
    ) -> Result<CallToolResult, McpError> {
        let (project_id, _root, _) = self.resolve(args.project.as_deref()).map_err(internal)?;
        let limit = args.limit.unwrap_or(50);
        let task_id = match resolve_optional_single_task_id(
            &self.store,
            args.task_ids.as_deref(),
            args.task_id.as_deref(),
        ) {
            Ok(id) => id.map(|value| clean_id(&value)),
            Err(message) => return error_result_details("VALIDATION", message, None, json!({})),
        };
        if args.json {
            let rows = self
                .store
                .activity(
                    project_id,
                    task_id.as_deref(),
                    args.since.as_deref(),
                    usize::MAX,
                )
                .map_err(internal)?;
            let records: Vec<crate::output::Record> = rows
                .iter()
                .map(|row| {
                    use serde_json::Value;
                    crate::output::record(vec![
                        ("at", Value::from(row.at.clone())),
                        ("actor", Value::from(row.actor.clone())),
                        ("action", Value::from(row.action.clone())),
                        (
                            "field",
                            row.field.clone().map(Value::from).unwrap_or(Value::Null),
                        ),
                        (
                            "old_value",
                            row.old_value
                                .clone()
                                .map(Value::from)
                                .unwrap_or(Value::Null),
                        ),
                        (
                            "new_value",
                            row.new_value
                                .clone()
                                .map(Value::from)
                                .unwrap_or(Value::Null),
                        ),
                        (
                            "task_id",
                            row.task_id.clone().map(Value::from).unwrap_or(Value::Null),
                        ),
                    ])
                })
                .collect();
            let (slice, total, truncated) = crate::output::paginate(records, Some(limit), None);
            return text_result(crate::output::render(
                crate::output::Mode::Json,
                &slice,
                total,
                truncated,
                &[],
            ));
        }
        let rows = self
            .store
            .activity(project_id, task_id.as_deref(), args.since.as_deref(), limit)
            .map_err(internal)?;
        if rows.is_empty() {
            return text_result("No activity.");
        }
        let lines: Vec<String> = rows
            .iter()
            .map(|row| {
                let mut line = format!("{}  {}  {}", row.at, row.actor, row.action);
                if let Some(field) = &row.field {
                    line.push_str(&format!("  {field}"));
                }
                match (&row.old_value, &row.new_value) {
                    (Some(old), Some(new)) => line.push_str(&format!("  {old} -> {new}")),
                    (None, Some(new)) => line.push_str(&format!("  {new}")),
                    (Some(old), None) => line.push_str(&format!("  {old}")),
                    _ => {}
                }
                if let Some(task_id) = &row.task_id {
                    line.push_str(&format!("  #{task_id}"));
                }
                line
            })
            .collect();
        text_result(lines.join("\n"))
    }
    #[tool(
        description = "List old done/archived tasks with long bodies (description+notes) as compaction candidates; returns candidate bodies for a summarizer."
    )]
    async fn compact(
        &self,
        Parameters(args): Parameters<CompactArgs>,
    ) -> Result<CallToolResult, McpError> {
        let (project_id, _root, _) = self.resolve(args.project.as_deref()).map_err(internal)?;
        let days = match Duration::try_days(args.older_than as i64) {
            Some(days) => days,
            None => {
                return error_result_details(
                    "VALIDATION",
                    "older_than is too large",
                    None,
                    json!({ "older_than": args.older_than }),
                )
            }
        };
        let cutoff = (Utc::now() - days).to_rfc3339_opts(SecondsFormat::Secs, true);
        let min_chars = args.min_chars.unwrap_or(200);
        let limit = args.limit.unwrap_or(10);
        let offset = args.offset.unwrap_or(0);
        let page = self
            .store
            .compact_page(project_id, &cutoff, min_chars, limit, offset)
            .map_err(internal)?;
        if args.json {
            let records: Vec<crate::output::Record> = page
                .records
                .iter()
                .map(|c| {
                    use serde_json::Value;
                    crate::output::record(vec![
                        ("id", Value::from(c.id.clone())),
                        ("title", Value::from(c.title.clone())),
                        ("status", Value::from(c.status.clone())),
                        ("updated_at", Value::from(c.updated_at.clone())),
                        ("note_count", Value::from(c.note_count)),
                        ("chars", Value::from(c.chars)),
                        ("body", Value::from(c.body.clone())),
                    ])
                })
                .collect();
            return text_result(crate::output::render(
                crate::output::Mode::Json,
                &records,
                page.total,
                page.truncated,
                &[],
            ));
        }
        if page.total == 0 {
            return text_result("No compaction candidates.");
        }
        let mut lines = vec![format!(
            "# compaction candidates: total={}, offset={}, shown={}, truncated={} (older than {} day(s), min {} chars)",
            page.total,
            offset,
            page.records.len(),
            page.truncated,
            args.older_than,
            min_chars
        )];
        for c in &page.records {
            lines.push(format!(
                "\n## #{} [{}] {} (updated {}, {} note(s), {} chars)",
                c.id, c.status, c.title, c.updated_at, c.note_count, c.chars
            ));
            lines.push(c.body.clone());
        }
        if page.truncated {
            lines.push("\n_more candidates exist; pass `offset` to page._".to_string());
        }
        text_result(lines.join("\n"))
    }

    #[tool(
        description = "Replace a done/archived task's body (description+notes) with a non-empty summary; the original is archived in activity_log and can be restored with uncompact."
    )]
    async fn compact_apply(
        &self,
        Parameters(args): Parameters<CompactApplyArgs>,
    ) -> Result<CallToolResult, McpError> {
        let (project_id, _root, _) = self.resolve(args.project.as_deref()).map_err(internal)?;
        let raw_id = match resolve_single_task_id(
            &self.store,
            args.task_ids.as_deref(),
            args.task_id.as_deref(),
        ) {
            Ok(id) => id,
            Err(message) => return error_result_details("VALIDATION", message, None, json!({})),
        };
        let fingerprint = args_fingerprint(&args);
        let id = clean_id(&raw_id);
        let summary = args.summary.clone();
        if args.dry_run || args.plan_token.is_some() {
            let plan = match self.store.compact_plan(project_id, &id, &summary) {
                Ok(plan) => plan,
                Err(err) => return commit_error(&err),
            };
            let lines = vec![format!(
                "dry-run: would compact #{}: {} note(s) ({} chars) -> summary ({} chars)",
                plan.id, plan.notes, plan.old_chars, plan.summary_chars
            )];
            let versions = versions_of(&self.store, project_id, std::slice::from_ref(&id))?;
            let token = preview_token(project_id, &versions, &lines, &fingerprint);
            if args.dry_run {
                return dry_run_result(project_id, lines, token);
            }
            if let Some(result) = plan_token_mismatch(&args.plan_token, &token) {
                return result;
            }
        }
        match self.store.compact_apply(project_id, &id, &summary) {
            Ok(outcome) => text_result(format!(
                "compacted #{}: {} note(s) ({} chars) -> summary ({} chars)",
                outcome.id, outcome.notes, outcome.old_chars, outcome.summary_chars
            )),
            Err(err) => commit_error(&err),
        }
    }

    #[tool(
        description = "Restore a compacted task's original description+notes from activity_log."
    )]
    async fn uncompact(
        &self,
        Parameters(args): Parameters<UncompactArgs>,
    ) -> Result<CallToolResult, McpError> {
        let (project_id, _root, _) = self.resolve(args.project.as_deref()).map_err(internal)?;
        let raw_id = match resolve_single_task_id(
            &self.store,
            args.task_ids.as_deref(),
            args.task_id.as_deref(),
        ) {
            Ok(id) => id,
            Err(message) => return error_result_details("VALIDATION", message, None, json!({})),
        };
        let fingerprint = args_fingerprint(&args);
        let id = clean_id(&raw_id);
        if args.dry_run || args.plan_token.is_some() {
            let plan = match self.store.uncompact_plan(project_id, &id) {
                Ok(plan) => plan,
                Err(err) => return commit_error(&err),
            };
            let lines = vec![format!(
                "dry-run: would uncompact #{}: restore {} note(s) ({} chars)",
                plan.id, plan.notes, plan.chars
            )];
            let versions = versions_of(&self.store, project_id, std::slice::from_ref(&id))?;
            let token = preview_token(project_id, &versions, &lines, &fingerprint);
            if args.dry_run {
                return dry_run_result(project_id, lines, token);
            }
            if let Some(result) = plan_token_mismatch(&args.plan_token, &token) {
                return result;
            }
        }
        match self.store.uncompact(project_id, &id) {
            Ok(outcome) => text_result(format!(
                "uncompacted #{}: restored {} note(s) ({} chars)",
                outcome.id, outcome.notes, outcome.chars
            )),
            Err(err) => commit_error(&err),
        }
    }
}
