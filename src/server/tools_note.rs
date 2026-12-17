// SPDX-License-Identifier: MIT OR Apache-2.0
//! MCP note/activity, detail inspection and lifecycle tools.

use super::*;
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
    task_id: String,
    /// Note body.
    note: String,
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
    /// Task id (a leading `t#` or `#` is allowed).
    task_id: String,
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
    /// Only entries for this task, plus project-level `replace` markers
    /// (history before a `replace` row belongs to a different task reusing the id).
    #[serde(default)]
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
                        Some("pass a single task_id, or omit expected_version"),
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
                    Some("pass a single task_id, or omit expected_version"),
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
                        Some("pass a single task_id, or omit expected_version"),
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
                    Some("pass a single task_id, or omit expected_version"),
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
        let id = clean_id(&args.task_id);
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
        let fingerprint = args_fingerprint(&args);
        let id = clean_id(&args.task_id);
        if args.note.trim().is_empty() {
            return error_result_details(
                "VALIDATION",
                "note body must not be empty",
                None,
                json!({ "task_id": id }),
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
                args.note.chars().count(),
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
            .add_note(project_id, &id, &args.note)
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
        let task_id = args.task_id.as_deref().map(clean_id);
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
}
