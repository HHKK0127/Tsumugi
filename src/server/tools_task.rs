// SPDX-License-Identifier: MIT OR Apache-2.0
//! MCP `task` tools.

use super::*;
use rmcp::{tool, tool_router};

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct AddTaskArgs {
    /// Short, action-oriented summary of the task.
    title: String,
    /// Optional longer description.
    #[serde(default)]
    description: Option<String>,
    /// Attach as a subtask of this task id (e.g. "12").
    #[serde(default)]
    parent_id: Option<String>,
    /// Optional tags (with or without a leading '#').
    #[serde(default)]
    tags: Option<Vec<String>>,
    /// One of low, medium, high, urgent.
    #[serde(default)]
    priority: Option<String>,
    /// Optional due date (ISO `YYYY-MM-DD` or free text).
    #[serde(default)]
    due: Option<String>,
    /// Optional owner.
    #[serde(default)]
    assignee: Option<String>,
    /// Initial status (todo, in_progress, blocked, done, archived).
    #[serde(default)]
    status: Option<String>,
    /// Optional first note to attach.
    #[serde(default)]
    note: Option<String>,
    /// Tasks this one is blocked by (same project; merged/deleted rejected).
    #[serde(default)]
    blocks: Option<Vec<String>>,
    /// Bypass the duplicate-title guard.
    #[serde(default)]
    force: bool,
    /// Report what would be created without writing.
    #[serde(default)]
    dry_run: bool,
    /// Return a one-line result instead of the full task detail.
    #[serde(default)]
    quiet: bool,
    /// Override the auto-detected project root.
    #[serde(default)]
    project: Option<String>,
    /// The `plan_token` returned by a previous `dry_run`; a mismatch is
    /// `PLAN_TOKEN_MISMATCH` and writes nothing (optional).
    #[serde(default)]
    plan_token: Option<String>,
}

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
pub(super) struct StartTaskArgs {
    /// Task id (e.g. "12" or "12.3").
    task_id: String,
    /// Start even if the task is not ready; requires a non-empty `reason`.
    #[serde(default)]
    force: bool,
    /// Why the start is forced (required when `force=true`).
    #[serde(default)]
    reason: Option<String>,
    /// Optimistic lock: refuse with `VERSION_CONFLICT` when the stored version
    /// differs (read it from `get_task` / `show` first).
    #[serde(default)]
    expected_version: Option<i64>,
    /// Report the verdict without writing.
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
pub(super) struct CompleteTaskArgs {
    /// Ids to complete (e.g. ["12", "13.1"]).
    task_ids: Vec<String>,
    /// Also complete every descendant of each id.
    #[serde(default)]
    with_subtasks: bool,
    /// Why the work is complete (recorded in the activity log).
    #[serde(default)]
    reason: Option<String>,
    /// Optimistic lock: refuse with `VERSION_CONFLICT` when the stored version
    /// differs. Only valid with a single id.
    #[serde(default)]
    expected_version: Option<i64>,
    /// Report what would be completed without writing.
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
pub(super) struct UpdateTaskArgs {
    task_id: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    priority: Option<String>,
    #[serde(default)]
    due: Option<String>,
    #[serde(default)]
    assignee: Option<String>,
    /// Parent task id. Omit to leave unchanged, pass `null` to detach, or a
    /// value to re-parent (the parent must be in the same project and not a
    /// descendant of this task).
    #[serde(
        default,
        deserialize_with = "double_option",
        serialize_with = "serialize_tri_state"
    )]
    #[schemars(with = "Option<String>")]
    parent_id: Option<Option<String>>,
    #[serde(default)]
    add_tags: Option<Vec<String>>,
    #[serde(default)]
    remove_tags: Option<Vec<String>>,
    #[serde(default)]
    set_tags: Option<Vec<String>>,
    /// Optimistic-locking guard: fail if the task's version differs from this.
    #[serde(default)]
    expected_version: Option<i64>,
    /// Dry run (no writes); shows the field diff.
    #[serde(default)]
    dry_run: Option<bool>,
    /// Allow starting a blocked task (same guard as `start_task`).
    #[serde(default)]
    force: Option<bool>,
    /// Task ids this task depends on.
    #[serde(default)]
    blockers_add: Option<Vec<String>>,
    /// Task ids this task should stop depending on.
    #[serde(default)]
    blockers_remove: Option<Vec<String>>,
    /// Symmetric informational links to add (cross-project allowed).
    #[serde(default)]
    relates_add: Option<Vec<String>>,
    /// Symmetric informational links to remove.
    #[serde(default)]
    relates_remove: Option<Vec<String>>,
    /// Archive this task as superseded by the one being updated.
    #[serde(default)]
    supersedes: Option<String>,
    /// Defer until this UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`). Omit to leave
    /// unchanged, pass `null` to clear, or a value to set.
    #[serde(
        default,
        deserialize_with = "double_option",
        serialize_with = "serialize_tri_state"
    )]
    #[schemars(with = "Option<String>")]
    defer_until: Option<Option<String>>,
    /// Append a note (delegates to the `add_note` path, not a silent no-op).
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    project: Option<String>,
    /// The `plan_token` returned by a previous `dry_run`; a mismatch is
    /// `PLAN_TOKEN_MISMATCH` and writes nothing (optional).
    #[serde(default)]
    plan_token: Option<String>,
}

/// Deserialize a three-state optional field: absent (default `None`), `null`
/// (`Some(None)`), or a value (`Some(Some(v))`).
pub(super) fn double_option<'de, D>(de: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(de).map(Some)
}

/// Serialize the three-state update fields distinctly (`omitted` / `null` /
/// `set`) so the argument fingerprint can tell "leave unchanged" from "clear".
pub(super) fn serialize_tri_state<S>(
    value: &Option<Option<String>>,
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    use serde::ser::SerializeMap;
    let mut map = serializer.serialize_map(Some(1))?;
    match value {
        None => map.serialize_entry("omitted", &true)?,
        Some(None) => map.serialize_entry("null", &true)?,
        Some(Some(text)) => map.serialize_entry("set", text)?,
    }
    map.end()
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

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct MergeTasksArgs {
    /// Task id to keep.
    keep_id: String,
    /// Task ids to merge into `keep_id`.
    merge_ids: Vec<String>,
    /// How to reconcile `due`: earliest | latest | keep.
    #[serde(default)]
    due: Option<String>,
    /// How to reconcile `priority`: max | keep.
    #[serde(default)]
    priority: Option<String>,
    /// Compute the result without writing.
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
pub(super) struct UnmergeArgs {
    /// Id of the merged task to unmerge.
    task_id: String,
    /// Report the restore without writing.
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    project: Option<String>,
    /// The `plan_token` returned by a previous `dry_run`; a mismatch is
    /// `PLAN_TOKEN_MISMATCH` and writes nothing (optional).
    #[serde(default)]
    plan_token: Option<String>,
}

pub(super) fn default_true() -> bool {
    true
}

// --------------------------------------------------------------------------- //
// Server
// --------------------------------------------------------------------------- //

#[tool_router(router = tool_router_task, vis = "pub(super)")]
impl TodoServer {
    // ------------------------------ tasks ------------------------------ //
    #[tool(description = "Create a new TODO task. Returns the created task with its id.")]
    async fn add_task(
        &self,
        Parameters(args): Parameters<AddTaskArgs>,
    ) -> Result<CallToolResult, McpError> {
        let (project_id, _root, _) = self.resolve(args.project.as_deref()).map_err(internal)?;
        let fingerprint = args_fingerprint(&args);
        if args.title.trim().is_empty() {
            return error_result_details(
                "VALIDATION",
                "title must not be empty",
                None,
                json!({ "title": args.title }),
            );
        }
        if !args.force {
            if let Some(existing) = self
                .store
                .lookup_alias(project_id, &args.title)
                .map_err(internal)?
            {
                return error_result_details(
                    "DUPLICATE",
                    &format!("duplicate of #{existing}"),
                    Some("use force=true to add anyway"),
                    json!({ "task_id": existing }),
                );
            }
        }
        // Validate the enums before the dry-run branch, so a dry run fails
        // with the same VALIDATION code as a real write.
        if let Some(value) = args.priority.as_deref() {
            if let Err(message) = Priority::parse(value) {
                return error_result_details(
                    "VALIDATION",
                    &message,
                    None,
                    json!({ "priority": value }),
                );
            }
        }
        if let Some(value) = args.status.as_deref() {
            if let Err(message) = Status::parse(value) {
                return error_result_details(
                    "VALIDATION",
                    &message,
                    None,
                    json!({ "status": value }),
                );
            }
        }
        let tags = args.tags.clone().unwrap_or_default();
        let blocks = args.blocks.clone().unwrap_or_default();
        // Parent and blockers are checked before the preview so a dry run
        // fails with the same code as the write (NOT_FOUND / CROSS_PROJECT /
        // VALIDATION).
        if let Err(err) =
            self.store
                .validate_add_inputs(project_id, args.parent_id.as_deref(), &blocks)
        {
            return commit_error(&err);
        }
        if args.dry_run || args.plan_token.is_some() {
            let lines = vec![format!(
                "dry-run: would add {:?} (priority {}, tags {:?})",
                args.title,
                args.priority.as_deref().unwrap_or("medium"),
                tags
            )];
            let token = preview_token(project_id, &[], &lines, &fingerprint);
            if args.dry_run {
                return dry_run_result(project_id, lines, token);
            }
            if let Some(result) = plan_token_mismatch(&args.plan_token, &token) {
                return result;
            }
        }
        let task = match self.store.add_task_with_blockers(
            project_id,
            &args.title,
            args.description.as_deref(),
            args.status.as_deref(),
            args.priority.as_deref(),
            args.due.as_deref(),
            args.assignee.as_deref(),
            &tags,
            args.parent_id.as_deref(),
            args.note.as_deref(),
            None,
            &blocks,
        ) {
            Ok(task) => task,
            Err(err) => return commit_error(&err),
        };
        if args.quiet {
            return text_result(format!("Created {}.", crate::id::display_id(&task.id)));
        }
        text_result(format!(
            "Created task.\n\n{}",
            formatting::render_task_detail(&task)
        ))
    }

    #[tool(description = "Create a subtask under an existing task.")]
    async fn add_subtask(
        &self,
        Parameters(args): Parameters<AddTaskArgs>,
    ) -> Result<CallToolResult, McpError> {
        if args.parent_id.is_none() {
            return error_result_details(
                "VALIDATION",
                "parent_id is required for add_subtask",
                None,
                json!({}),
            );
        }
        if args.title.trim().is_empty() {
            return error_result_details(
                "VALIDATION",
                "title must not be empty",
                None,
                json!({ "title": args.title }),
            );
        }
        let (project_id, _root, _) = self.resolve(args.project.as_deref()).map_err(internal)?;
        let fingerprint = args_fingerprint(&args);
        let parent = clean_id(args.parent_id.as_deref().unwrap_or_default());
        // The parent must exist. The check runs before the dry-run branch so
        // both paths return the same code (NOT_FOUND).
        if self
            .store
            .task_state(project_id, &parent)
            .map_err(internal)?
            .is_none()
        {
            return error_result_details(
                "NOT_FOUND",
                &format!("parent task {parent:?} not found"),
                None,
                json!({ "parent_id": parent }),
            );
        }
        // Same duplicate-title guard as `add_task`.
        if !args.force {
            if let Some(existing) = self
                .store
                .lookup_alias(project_id, &args.title)
                .map_err(internal)?
            {
                return error_result_details(
                    "DUPLICATE",
                    &format!("duplicate of #{existing}"),
                    Some("use force=true to add anyway"),
                    json!({ "task_id": existing }),
                );
            }
        }
        // Same validation as the write path, before the preview.
        if let Some(value) = args.priority.as_deref() {
            if let Err(message) = Priority::parse(value) {
                return error_result_details(
                    "VALIDATION",
                    &message,
                    None,
                    json!({ "priority": value }),
                );
            }
        }
        if let Some(value) = args.status.as_deref() {
            if let Err(message) = Status::parse(value) {
                return error_result_details(
                    "VALIDATION",
                    &message,
                    None,
                    json!({ "status": value }),
                );
            }
        }
        let tags = args.tags.clone().unwrap_or_default();
        let blocks = args.blocks.clone().unwrap_or_default();
        // Parent state and blockers are checked before the preview too (same
        // code as the write).
        if let Err(err) = self
            .store
            .validate_add_inputs(project_id, Some(parent.as_str()), &blocks)
        {
            return commit_error(&err);
        }
        if args.dry_run || args.plan_token.is_some() {
            let lines = vec![format!(
                "dry-run: would add subtask {:?} under #{} (priority {}, tags {:?})",
                args.title,
                parent,
                args.priority.as_deref().unwrap_or("medium"),
                tags
            )];
            let mut version_ids = vec![parent.clone()];
            version_ids.extend(blocks.iter().map(|blocker| clean_id(blocker)));
            let versions = versions_of(&self.store, project_id, &version_ids)?;
            let token = preview_token(project_id, &versions, &lines, &fingerprint);
            if args.dry_run {
                return dry_run_result(project_id, lines, token);
            }
            if let Some(result) = plan_token_mismatch(&args.plan_token, &token) {
                return result;
            }
        }
        let task = match self.store.add_task_with_blockers(
            project_id,
            &args.title,
            args.description.as_deref(),
            args.status.as_deref(),
            args.priority.as_deref(),
            args.due.as_deref(),
            args.assignee.as_deref(),
            &tags,
            Some(parent.as_str()),
            args.note.as_deref(),
            None,
            &blocks,
        ) {
            Ok(task) => task,
            Err(err) => return commit_error(&err),
        };
        if args.quiet {
            return text_result(format!("Created {}.", crate::id::display_id(&task.id)));
        }
        text_result(format!(
            "Created subtask.\n\n{}",
            formatting::render_task_detail(&task)
        ))
    }

    #[tool(description = "Mark a task as in progress.")]
    async fn start_task(
        &self,
        Parameters(args): Parameters<StartTaskArgs>,
    ) -> Result<CallToolResult, McpError> {
        let (project_id, _root, _) = self.resolve(args.project.as_deref()).map_err(internal)?;
        let fingerprint = args_fingerprint(&args);
        let id = clean_id(&args.task_id);
        if args.dry_run || args.plan_token.is_some() {
            let verdict = self
                .store
                .check_start(
                    project_id,
                    &id,
                    args.force,
                    args.reason.as_deref(),
                    args.expected_version,
                )
                .map_err(internal)?;
            match verdict {
                crate::store::StartCheck::Ready { from_status, why } => {
                    let version = args
                        .expected_version
                        .map(|value| value.to_string())
                        .unwrap_or_else(|| "none".to_string());
                    let mut lines = vec![format!(
                        "dry-run: would start #{id} ({from_status} -> in_progress, version {version})"
                    )];
                    for reason in &why {
                        lines.push(format!("  overriding: {}", reason.code));
                    }
                    let versions = versions_of(&self.store, project_id, std::slice::from_ref(&id))?;
                    let token = preview_token(project_id, &versions, &lines, &fingerprint);
                    if args.dry_run {
                        return dry_run_result(project_id, lines, token);
                    }
                    if let Some(result) = plan_token_mismatch(&args.plan_token, &token) {
                        return result;
                    }
                }
                crate::store::StartCheck::NotFound => {
                    return error_result_details(
                        "NOT_FOUND",
                        &format!("task {id:?} not found"),
                        None,
                        json!({ "task_id": id }),
                    )
                }
                crate::store::StartCheck::AlreadyInProgress => {
                    return error_result_details(
                        "ALREADY_IN_PROGRESS",
                        &format!("#{id} is already in progress"),
                        None,
                        json!({ "task_id": id }),
                    )
                }
                crate::store::StartCheck::NotReady { why } => {
                    return error_result_details(
                        "NOT_READY",
                        &format!("#{id} is not ready to start"),
                        Some("inspect details.why, or pass force=true with a reason"),
                        json!({ "task_id": id, "why": why }),
                    )
                }
                crate::store::StartCheck::ForceReasonRequired => {
                    return error_result_details(
                        "FORCE_REASON_REQUIRED",
                        &format!("force=true on #{id} requires a non-empty reason"),
                        Some("pass reason=\"...\""),
                        json!({ "task_id": id }),
                    )
                }
                crate::store::StartCheck::ForceOnTerminal { status } => {
                    let code = if status == "done" {
                        "FORCE_ON_DONE"
                    } else {
                        "FORCE_ON_ARCHIVED"
                    };
                    return error_result_details(
                        code,
                        &format!("cannot force #{id}: its status is {status}"),
                        None,
                        json!({ "task_id": id, "status": status }),
                    );
                }
                crate::store::StartCheck::VersionConflict { expected, actual } => {
                    return error_result_details(
                        "VERSION_CONFLICT",
                        &format!("#{id} changed: expected version {expected}, found {actual}"),
                        Some("re-read the task and retry with the new version"),
                        json!({ "task_id": id, "expected": expected, "actual": actual }),
                    )
                }
            }
        }
        match self.store.start_task_versioned(
            project_id,
            &id,
            args.force,
            args.reason.as_deref(),
            args.expected_version,
        ) {
            Ok(StartOutcome::Started(task)) => text_result_with(
                format!(
                    "Started task #{id}.\n\n{}",
                    formatting::render_task_detail(&task)
                ),
                state_single(&self.store, project_id, &task.id)?,
            ),
            Ok(StartOutcome::NotFound) => error_result_details(
                "NOT_FOUND",
                &format!("task {id:?} not found"),
                None,
                json!({ "task_id": id }),
            ),
            Ok(StartOutcome::AlreadyInProgress) => error_result_details(
                "ALREADY_IN_PROGRESS",
                &format!("#{id} is already in progress"),
                None,
                json!({ "task_id": id }),
            ),
            Ok(StartOutcome::NotReady { why }) => error_result_details(
                "NOT_READY",
                &format!("#{id} is not ready to start"),
                Some("inspect details.why, or pass force=true with a reason"),
                json!({ "task_id": id, "why": why }),
            ),
            Ok(StartOutcome::ForceReasonRequired) => error_result_details(
                "FORCE_REASON_REQUIRED",
                &format!("force=true on #{id} requires a non-empty reason"),
                Some("pass reason=\"...\""),
                json!({ "task_id": id }),
            ),
            Ok(StartOutcome::ForceOnTerminal { status }) => {
                let code = if status == "done" {
                    "FORCE_ON_DONE"
                } else {
                    "FORCE_ON_ARCHIVED"
                };
                error_result_details(
                    code,
                    &format!("cannot force #{id}: its status is {status}"),
                    None,
                    json!({ "task_id": id, "status": status }),
                )
            }
            Ok(StartOutcome::VersionConflict { expected, actual }) => error_result_details(
                "VERSION_CONFLICT",
                &format!("#{id} changed: expected version {expected}, found {actual}"),
                Some("re-read the task and retry with the new version"),
                json!({ "task_id": id, "expected": expected, "actual": actual }),
            ),
            Err(err) => error_result_details("INTERNAL", &format!("{err}"), None, json!({})),
        }
    }

    #[tool(
        description = "Complete one or more tasks by id. `reason` is optional \
            but recommended (recorded in the activity log); `config.require_reason` \
            can make it mandatory."
    )]
    async fn complete_task(
        &self,
        Parameters(args): Parameters<CompleteTaskArgs>,
    ) -> Result<CallToolResult, McpError> {
        let (project_id, _root, _) = self.resolve(args.project.as_deref()).map_err(internal)?;
        let fingerprint = args_fingerprint(&args);
        let require_reason = lock_config(&self.config).require_reason;
        let reason = args.reason.as_deref();
        if require_reason && reason.map(|value| value.trim().is_empty()).unwrap_or(true) {
            return error_result_details("VALIDATION", "reason required", None, json!({}));
        }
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
                            "dry-run: would complete #{id} (now done){}",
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
                    if let Some(task) = self.store.get_task(project_id, id).map_err(internal)? {
                        targets.push(format!("#{} {}", task.id, task.title));
                    }
                }
                let mut lines = vec![format!(
                    "dry-run: would complete {} task(s){}",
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
            // A version identifies one row, so the lock is only meaningful for
            // a single id.
            if ids.len() != 1 {
                return error_result_details(
                    "VALIDATION",
                    "expected_version requires exactly one task id",
                    Some("pass a single task_id, or omit expected_version"),
                    json!({ "task_ids": ids }),
                );
            }
            let id = &ids[0];
            return match self.store.complete_task_versioned(
                project_id,
                id,
                args.with_subtasks,
                reason,
                Some(expected),
            ) {
                Ok(crate::store::CompleteOutcome::Completed { affected }) => text_result_with(
                    format!("Completed {affected} task(s)."),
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
            .complete_tasks(project_id, &ids, args.with_subtasks, reason)
            .map_err(internal)?;
        text_result_with(
            format!("Completed {affected} task(s)."),
            state_many(&self.store, project_id, &ids)?,
        )
    }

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

    #[tool(description = "Update fields on an existing task.")]
    async fn update_task(
        &self,
        Parameters(args): Parameters<UpdateTaskArgs>,
    ) -> Result<CallToolResult, McpError> {
        let (project_id, _root, _) = self.resolve(args.project.as_deref()).map_err(internal)?;
        let fingerprint = args_fingerprint(&args);
        let id = clean_id(&args.task_id);
        let dry_run = args.dry_run.unwrap_or(false);
        // `note` is appended through the `add_note` path (its own version bump),
        // not as an update field.
        let note = args.note.clone();
        if let Some(body) = &note {
            if body.trim().is_empty() {
                return error_result_details(
                    "VALIDATION",
                    "note body must not be empty",
                    None,
                    json!({ "task_id": id }),
                );
            }
        }
        let request = crate::plan::UpdateRequest {
            title: args.title,
            description: args.description,
            status: args.status,
            priority: args.priority,
            due: args.due,
            assignee: args.assignee,
            add_tags: args.add_tags.unwrap_or_default(),
            remove_tags: args.remove_tags.unwrap_or_default(),
            set_tags: args.set_tags,
            blockers_add: args.blockers_add.unwrap_or_default(),
            blockers_remove: args.blockers_remove.unwrap_or_default(),
            relates_add: args.relates_add.unwrap_or_default(),
            relates_remove: args.relates_remove.unwrap_or_default(),
            supersedes: args.supersedes,
            defer_until: args.defer_until,
            parent_id: args.parent_id,
            expected_version: args.expected_version,
            force: args.force.unwrap_or(false),
        };
        // `note` is written by `plan::commit` in the same transaction as the
        // field update (a separate `add_note` would break atomicity).
        match crate::plan::update(&self.store, project_id, &id, request, note, dry_run) {
            Ok(plan) => {
                let rendered = crate::plan::render(&plan);
                let versions = versions_of(&self.store, project_id, std::slice::from_ref(&id))?;
                let token = plan_token_with_inputs(project_id, &versions, &rendered, &fingerprint);
                if dry_run {
                    return dry_run_plan_result(rendered, token);
                }
                if let Some(result) = plan_token_mismatch(&args.plan_token, &token) {
                    return result;
                }
                match crate::plan::commit(&self.store, &plan) {
                    Ok(outcome) => text_result_with(
                        crate::plan::summary(&plan, &outcome),
                        state_single(&self.store, project_id, &id)?,
                    ),
                    Err(err) => commit_error(&err),
                }
            }
            // The plan's own check (e.g. VERSION_CONFLICT) also carries a code.
            Err(err) => commit_error(&err),
        }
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

    #[tool(description = "Merge tasks into a keep task (spec 3.1).")]
    async fn merge_tasks(
        &self,
        Parameters(args): Parameters<MergeTasksArgs>,
    ) -> Result<CallToolResult, McpError> {
        let (project_id, _root, _) = self.resolve(args.project.as_deref()).map_err(internal)?;
        let fingerprint = args_fingerprint(&args);
        let due = match args.due.as_deref() {
            Some("earliest") => DuePolicy::Earliest,
            Some("latest") => DuePolicy::Latest,
            _ => DuePolicy::Keep,
        };
        let priority = match args.priority.as_deref() {
            Some("max") => PriorityPolicy::Max,
            _ => PriorityPolicy::Keep,
        };
        let keep = clean_id(&args.keep_id);
        let merge_ids: Vec<String> = args.merge_ids.iter().map(|s| clean_id(s)).collect();
        match crate::plan::merge(
            &self.store,
            project_id,
            &keep,
            &merge_ids,
            due,
            priority,
            args.dry_run,
        ) {
            Ok(plan) => {
                let rendered = crate::plan::render(&plan);
                let versions: Vec<i64> = match &plan {
                    crate::plan::Plan::Merge(merge) => merge
                        .materials
                        .versions
                        .iter()
                        .map(|(_, version)| *version)
                        .collect(),
                    _ => Vec::new(),
                };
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
                        state_merge(&self.store, project_id, &keep, &merge_ids)?,
                    ),
                    Err(err) => commit_error(&err),
                }
            }
            Err(err) => error_result_details("VALIDATION", &format!("{err}"), None, json!({})),
        }
    }

    #[tool(description = "Undo a merge (restore status, parent and sort key).")]
    async fn unmerge(
        &self,
        Parameters(args): Parameters<UnmergeArgs>,
    ) -> Result<CallToolResult, McpError> {
        let (project_id, _root, _) = self.resolve(args.project.as_deref()).map_err(internal)?;
        let fingerprint = args_fingerprint(&args);
        let id = clean_id(&args.task_id);
        if args.dry_run || args.plan_token.is_some() {
            let Some(task) = self.store.get_task(project_id, &id).map_err(internal)? else {
                return error_result_details(
                    "VALIDATION",
                    &format!("#{id} is not merged"),
                    None,
                    json!({ "task_id": id }),
                );
            };
            let Some(target) = task.merged_into.as_deref() else {
                return error_result_details(
                    "VALIDATION",
                    &format!("#{id} is not merged"),
                    None,
                    json!({ "task_id": id }),
                );
            };
            let lines = vec![format!(
                "dry-run: would unmerge #{id} (merged into #{target})"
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
        match self.store.unmerge(project_id, &id) {
            Ok(true) => text_result_with(
                format!("Unmerged #{id}."),
                state_single(&self.store, project_id, &id)?,
            ),
            Ok(false) => error_result_details(
                "VALIDATION",
                &format!("#{id} is not merged"),
                None,
                json!({ "task_id": id }),
            ),
            Err(err) => error_result_details("INTERNAL", &format!("{err}"), None, json!({})),
        }
    }
}
