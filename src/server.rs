// SPDX-License-Identifier: MIT OR Apache-2.0
//! The MCP server: this is what OpenCode connects to.
//!
//! Every tool returns a Markdown string so the agent can pass the result
//! straight through to the user. Tool names mirror `ai-todo` where it makes
//! sense, which keeps the environment guide's conventions working after a switch.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::Result as AnyResult;
use rmcp::handler::server::common::FromContextPart;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::tool::ToolCallContext;
use rmcp::model::{CallToolResult, ContentBlock};
use rmcp::{tool, tool_handler, tool_router, ErrorData as McpError, ServerHandler};
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::json;

// The `#[tool]` macro looks up a type literally named `Parameters` in the
// signature, so shadowing it here keeps the macro working while routing every
// deserialisation failure through `INVALID_PARAMS` (JSON-RPC -32602). The
// upstream wrapper turns the same failure into a plain `isError` tool result,
// which loses the error code. serde's `deny_unknown_fields` message already
// lists the accepted field names.
// Dry-run resolution for apply/dry_run tools goes through `crate::plan::resolve_dry_run`.
// Submodules (router methods are combined in one place).
mod helpers;
mod tools_query;
pub use helpers::*;

struct Parameters<T>(T);

impl<T: JsonSchema> JsonSchema for Parameters<T> {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        T::schema_name()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        T::json_schema(generator)
    }
}

impl<S, T: DeserializeOwned> FromContextPart<ToolCallContext<'_, S>> for Parameters<T> {
    fn from_context_part(context: &mut ToolCallContext<S>) -> Result<Self, McpError> {
        let arguments = context.arguments.take().unwrap_or_default();
        serde_json::from_value(serde_json::Value::Object(arguments))
            .map(Parameters)
            .map_err(|error| McpError::invalid_params(format!("INVALID_PARAMS: {error}"), None))
    }
}

use crate::config::{self, Config};
use crate::db;
use crate::formatting;
use crate::models::{Priority, Status, OPEN_STATUSES};
use crate::project::{self, Reason};
use crate::similarity::SimConfig;
use crate::store::{DuePolicy, PriorityPolicy, StartOutcome, Stats, Store};

// --------------------------------------------------------------------------- //
// Tool argument structs
// --------------------------------------------------------------------------- //

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AddTaskArgs {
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

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ProjectArg {
    /// Override the auto-detected project root.
    #[serde(default)]
    project: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ArchiveArgs {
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
struct UnarchiveArgs {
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
struct RestoreArgs {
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
struct PurgeArgs {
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
struct StartTaskArgs {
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
struct CompleteTaskArgs {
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
struct DeleteTaskArgs {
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
struct UpdateTaskArgs {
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
fn double_option<'de, D>(de: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(de).map(Some)
}

/// Serialize the three-state update fields distinctly (`omitted` / `null` /
/// `set`) so the argument fingerprint can tell "leave unchanged" from "clear".
fn serialize_tri_state<S>(value: &Option<Option<String>>, serializer: S) -> Result<S::Ok, S::Error>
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
struct NoteArgs {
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
struct GetTaskArgs {
    /// Task id (a leading `t#` or `#` is allowed).
    task_id: String,
    #[serde(default)]
    project: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ImportCommentsArgs {
    /// Files, directories or globs to scan (default: the project root).
    #[serde(default)]
    paths: Option<Vec<String>>,
    /// Comment keywords to match (default: TODO, FIXME, HACK, XXX, BUG).
    #[serde(default)]
    kinds: Option<Vec<String>>,
    /// When false (default) only report findings; when true create tasks.
    #[serde(default)]
    apply: bool,
    /// Explicit dry-run flag; must not contradict `apply`.
    #[serde(default)]
    dry_run: Option<bool>,
    /// Bypass the duplicate-title guard.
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
struct MergeTasksArgs {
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
struct UnmergeArgs {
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

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SyncCommentsArgs {
    /// Diff source: "staged" (index vs HEAD) or "HEAD" (previous commit vs HEAD).
    #[serde(default)]
    from_git: Option<String>,
    /// Write changes (default false = dry run).
    #[serde(default)]
    apply: bool,
    /// Explicit dry-run flag; must not contradict `apply`.
    #[serde(default)]
    dry_run: Option<bool>,
    /// Scan the whole worktree instead of a diff.
    #[serde(default)]
    full: Option<bool>,
    /// Limit to these path prefixes.
    #[serde(default)]
    paths: Option<Vec<String>>,
    #[serde(default)]
    project: Option<String>,
    /// The `plan_token` returned by a previous `dry_run`; a mismatch is
    /// `PLAN_TOKEN_MISMATCH` and writes nothing (optional).
    #[serde(default)]
    plan_token: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ErrorsArgs {
    /// Only show records newer than this (`30m`, `24h`, `7d`, or RFC3339).
    #[serde(default)]
    since: Option<String>,
    /// Only show records with this error code.
    #[serde(default)]
    code: Option<String>,
    /// Maximum number of records (default 50).
    #[serde(default)]
    limit: Option<usize>,
    /// Return raw JSONL records instead of the human format.
    #[serde(default)]
    json: bool,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct HookInstallArgs {
    /// Report the hook path without writing it.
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
struct ExportMarkdownArgs {
    /// Override the export destination.
    #[serde(default)]
    dest: Option<String>,
    /// Check only (do not write).
    #[serde(default)]
    check: bool,
    /// Shrink id columns to the current width.
    #[serde(default)]
    reflow: bool,
    /// How much of each task's notes to write: `full` (default), `first`, or
    /// `none`. `first` keeps the head note and any `ai-todo:#N` marker.
    #[serde(default)]
    notes: Option<String>,
    /// Report the destination and note mode without writing.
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
struct ImportMarkdownArgs {
    /// Path to the Markdown file to import.
    path: String,
    /// Accept the loss of notes/activity/blockers/merge targets.
    #[serde(default)]
    allow_lossy: bool,
    /// Replace an existing non-empty project.
    #[serde(default)]
    replace: bool,
    /// Parse and report the import without writing.
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    project: Option<String>,
    /// The `plan_token` returned by a previous `dry_run`; a mismatch is
    /// `PLAN_TOKEN_MISMATCH` and writes nothing (optional).
    #[serde(default)]
    plan_token: Option<String>,
    /// Confirm applying `replace` without a plan token (no effect without `replace`).
    #[serde(default)]
    yes: bool,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AutoArchiveArgs {
    /// Write changes (default false = dry run).
    #[serde(default)]
    apply: bool,
    /// Explicit dry-run flag; must not contradict `apply`.
    #[serde(default)]
    dry_run: Option<bool>,
    #[serde(default)]
    project: Option<String>,
    /// The `plan_token` returned by a previous `dry_run`; a mismatch is
    /// `PLAN_TOKEN_MISMATCH` and writes nothing (optional).
    #[serde(default)]
    plan_token: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct UseProjectArgs {
    /// Absolute path of the project to make the default.
    root: String,
    /// Report the new default without saving the config.
    #[serde(default)]
    dry_run: bool,
    /// The `plan_token` returned by a previous `dry_run`; a mismatch is
    /// `PLAN_TOKEN_MISMATCH` and writes nothing (optional).
    #[serde(default)]
    plan_token: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListProjectsArgs {}

fn default_true() -> bool {
    true
}

// --------------------------------------------------------------------------- //
// Server
// --------------------------------------------------------------------------- //

/// The MCP handler. Cheaply cloneable; the SQLite connection is shared.
#[derive(Clone)]
pub struct TodoServer {
    store: Store,
    config: Arc<Mutex<Config>>,
    root_override: Option<String>,
    db_path: PathBuf,
    logger: crate::errors::Logger,
    /// The MCP instructions, including the `TSUMUGI_TOOLS` filter note.
    instructions: String,
    #[allow(dead_code)]
    tool_router: ToolRouter<Self>,
}

/// The base MCP instructions (before the tool-filter note).
const BASE_INSTRUCTIONS: &str = "Persistent, project-scoped TODO tracking backed by SQLite.\n\
        - MCP namespace is `tsumugi`; the old `todo` key was removed in 0.2.0.\n\
        - ids are opaque: read them from a list_tasks/get_active_tasks result, never guess.\n\
        - Mutations: dry-run first, read the diff, then apply. A `dry_run` that\n\
          conflicts with `apply` is rejected.\n\
        - Blocked work: the error names the blocker(s); pass force=true only when intended.\n\
        - Pick work with `ready`, then start_task. complete_task may require a reason.\n\
        - update_task takes expected_version for optimistic locking.\n\
        - Tasks live under the current project; call project_info to see which one.\n\
        - Full tool/CLI details: run `tsumugi --help`.";

/// Lock the config mutex, recovering from poisoning. A panic while holding the
/// lock must not take the server down permanently.
fn lock_config(config: &Mutex<Config>) -> std::sync::MutexGuard<'_, Config> {
    config
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Apply `TSUMUGI_TOOLS` at registration time (B9-3): unknown names fail the
/// build, everything else is disabled so it is invisible and uncallable.
/// Returns the instructions string (with the filter note when active).
fn apply_tool_filter(router: &mut ToolRouter<TodoServer>) -> AnyResult<String> {
    let mut instructions = BASE_INSTRUCTIONS.to_string();
    let Ok(spec) = std::env::var("TSUMUGI_TOOLS") else {
        return Ok(instructions);
    };
    let wanted: Vec<String> = spec
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let all: Vec<String> = router
        .list_all()
        .iter()
        .map(|t| t.name.to_string())
        .collect();
    for name in &wanted {
        if !all.contains(name) {
            anyhow::bail!("error: UNKNOWN_TOOL_FILTER: {name:?} is not a tool");
        }
    }
    for name in &all {
        if !wanted.contains(name) {
            router.disable_route(name.clone());
        }
    }
    instructions.push_str(&format!(
        "\n- tool filter active: {}/{}",
        wanted.len(),
        all.len()
    ));
    Ok(instructions)
}

impl TodoServer {
    /// Build a server backed by the given database (or the default location).
    pub fn new(root_override: Option<String>, db_override: Option<PathBuf>) -> AnyResult<Self> {
        let path = db_override.unwrap_or_else(config::db_path);
        let conn = db::connect(&path)?;
        let mut tool_router = Self::tool_router();
        let instructions = apply_tool_filter(&mut tool_router)?;
        Ok(Self {
            store: Store::new(conn),
            config: Arc::new(Mutex::new(Config::load())),
            root_override,
            db_path: path,
            logger: crate::errors::Logger::from_env(),
            instructions,
            tool_router,
        })
    }

    fn resolve(&self, project: Option<&str>) -> AnyResult<(i64, String, Reason)> {
        let config = lock_config(&self.config).clone();
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let home = config::home_dir();
        let explicit = project.or(self.root_override.as_deref());
        let (root, reason) = project::resolve_project_root(explicit, &cwd, &home, &config);
        let root_str = root.to_string_lossy().to_string();
        let project_id = self.store.ensure_project(&root_str, None)?;
        Ok((project_id, root_str, reason))
    }

    fn tool_router() -> ToolRouter<Self> {
        Self::tool_router_remaining() + Self::tool_router_query()
    }
}

#[tool_router(router = tool_router_remaining, vis = "pub(super)")]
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

    #[tool(description = "Scan source files for TODO/FIXME comments and optionally create tasks.")]
    async fn import_comments(
        &self,
        Parameters(args): Parameters<ImportCommentsArgs>,
    ) -> Result<CallToolResult, McpError> {
        let (project_id, root, _) = self.resolve(args.project.as_deref()).map_err(internal)?;
        let fingerprint = args_fingerprint(&args);
        let dry_run = match crate::plan::resolve_dry_run(args.apply, args.dry_run) {
            Ok(value) => value,
            Err(message) => return error_result_details("VALIDATION", &message, None, json!({})),
        };
        let mut config = lock_config(&self.config).clone();
        if let Some(kinds) = &args.kinds {
            config.comment_kinds = kinds.clone();
        }
        match crate::plan::import(
            &self.store,
            project_id,
            std::path::Path::new(&root),
            &config,
            args.paths.as_deref(),
            args.force,
            dry_run,
        ) {
            Ok(plan) => {
                let rendered = crate::plan::render(&plan);
                let token = plan_token_with_inputs(project_id, &[], &rendered, &fingerprint);
                if dry_run {
                    return dry_run_plan_result(rendered, token);
                }
                if let Some(result) = plan_token_mismatch(&args.plan_token, &token) {
                    return result;
                }
                match crate::plan::commit(&self.store, &plan) {
                    Ok(outcome) => text_result(crate::plan::summary(&plan, &outcome)),
                    Err(err) => {
                        error_result_details("INTERNAL", &format!("{err}"), None, json!({}))
                    }
                }
            }
            Err(err) => error_result_details("VALIDATION", &format!("{err}"), None, json!({})),
        }
    }

    #[tool(description = "Sync TODO comments from a git diff (dry-run unless apply=true).")]
    async fn sync_comments(
        &self,
        Parameters(args): Parameters<SyncCommentsArgs>,
    ) -> Result<CallToolResult, McpError> {
        let (project_id, root, _) = self.resolve(args.project.as_deref()).map_err(internal)?;
        let fingerprint = args_fingerprint(&args);
        let dry_run = match crate::plan::resolve_dry_run(args.apply, args.dry_run) {
            Ok(value) => value,
            Err(message) => return error_result_details("VALIDATION", &message, None, json!({})),
        };
        let config = lock_config(&self.config).clone();
        let from_explicit = args.from_git.is_some();
        let from = args.from_git.as_deref().unwrap_or("HEAD").to_string();
        let plan = match crate::plan::sync(
            &self.store,
            project_id,
            std::path::Path::new(&root),
            &config,
            &from,
            from_explicit,
            dry_run,
            args.paths.as_deref(),
            args.full.unwrap_or(false),
        ) {
            Ok(plan) => plan,
            Err(err) => {
                return error_result_details("VALIDATION", &format!("{err}"), None, json!({}))
            }
        };
        let rendered = crate::plan::render(&plan);
        let version_ids: Vec<String> = match &plan {
            crate::plan::Plan::Sync(sync) => {
                sync.stale.iter().map(|target| target.id.clone()).collect()
            }
            _ => Vec::new(),
        };
        let versions = versions_of(&self.store, project_id, &version_ids)?;
        let token = plan_token_with_inputs(project_id, &versions, &rendered, &fingerprint);
        if dry_run {
            return dry_run_plan_result(rendered, token);
        }
        if let Some(result) = plan_token_mismatch(&args.plan_token, &token) {
            return result;
        }
        match crate::plan::commit(&self.store, &plan) {
            Ok(outcome) => {
                let mut out = crate::plan::summary(&plan, &outcome);
                if let crate::plan::CommitOutcome::Sync { truncated, .. } = &outcome {
                    if *truncated > 0 {
                        let full = args.full.unwrap_or(false);
                        let hint = if full {
                            let dir = args
                                .paths
                                .as_deref()
                                .and_then(|paths| paths.first())
                                .map(String::as_str)
                                .unwrap_or("<dir>");
                            format!("run sync --full --paths {dir}")
                        } else {
                            "run sync --full".to_string()
                        };
                        out.push_str(&format!(
                            "\nwarn: {truncated} {}; {hint}",
                            crate::ops::DEFERRED_MARKER
                        ));
                    }
                }
                text_result(out)
            }
            // Commit failures are SQLite/IO errors inside the store (disk full,
            // locked/corrupt DB): nothing the caller can fix by changing
            // arguments, so INTERNAL. Plan failures above (git diff, unreadable
            // inputs, bad config) are VALIDATION.
            Err(err) => error_result_details("INTERNAL", &format!("{err}"), None, json!({})),
        }
    }

    #[tool(description = "Install the tsumugi pre-commit hook (absolute path, idempotent).")]
    async fn hook_install(
        &self,
        Parameters(args): Parameters<HookInstallArgs>,
    ) -> Result<CallToolResult, McpError> {
        let (project_id, root, _) = self.resolve(args.project.as_deref()).map_err(internal)?;
        let fingerprint = args_fingerprint(&args);
        let exe = match std::env::current_exe() {
            Ok(path) => path,
            Err(err) => {
                return error_result_details("INTERNAL", &format!("{err}"), None, json!({}))
            }
        };
        if args.dry_run || args.plan_token.is_some() {
            let path = std::path::Path::new(&root).join(".git/hooks/pre-commit");
            let lines = vec![format!(
                "dry-run: would install the tsumugi block in {} (binary {})",
                path.display(),
                exe.display()
            )];
            let token = preview_token(project_id, &[], &lines, &fingerprint);
            if args.dry_run {
                return dry_run_result(project_id, lines, token);
            }
            if let Some(result) = plan_token_mismatch(&args.plan_token, &token) {
                return result;
            }
        }
        match crate::hooks::hook_install(std::path::Path::new(&root), &exe, &self.db_path) {
            Ok(crate::hooks::HookOutcome::Installed { path, locked }) => {
                let mut message = format!("Installed pre-commit hook at {}.", path.display());
                if !locked {
                    message.push_str("\nwarn: flock not found; hook runs unserialized");
                }
                text_result(message)
            }
            Ok(crate::hooks::HookOutcome::Manual { manager, block }) => {
                let text = format!(
                    "{manager} detected; add the following to the manager's pre-commit hook:\n\n{block}"
                );
                error_result_details(
                    "VALIDATION",
                    &text,
                    None,
                    json!({ "manager": manager, "block": block }),
                )
            }
            Err(err) => error_result_details("INTERNAL", &format!("{err}"), None, json!({})),
        }
    }

    #[tool(description = "Archive done tasks older than config.auto_archive_days.")]
    async fn auto_archive(
        &self,
        Parameters(args): Parameters<AutoArchiveArgs>,
    ) -> Result<CallToolResult, McpError> {
        let (project_id, _root, _) = self.resolve(args.project.as_deref()).map_err(internal)?;
        let fingerprint = args_fingerprint(&args);
        let dry_run = match crate::plan::resolve_dry_run(args.apply, args.dry_run) {
            Ok(value) => value,
            Err(message) => return error_result_details("VALIDATION", &message, None, json!({})),
        };
        let config = lock_config(&self.config).clone();
        match config.auto_archive_days {
            Some(days) => {
                let plan = match crate::plan::auto_archive(&self.store, project_id, days, dry_run) {
                    Ok(plan) => plan,
                    Err(err) => {
                        return error_result_details(
                            "VALIDATION",
                            &format!("{err}"),
                            None,
                            json!({}),
                        )
                    }
                };
                let rendered = crate::plan::render(&plan);
                let version_ids: Vec<String> = match &plan {
                    crate::plan::Plan::AutoArchive(auto) => auto
                        .targets
                        .iter()
                        .map(|target| target.id.clone())
                        .collect(),
                    _ => Vec::new(),
                };
                let versions = versions_of(&self.store, project_id, &version_ids)?;
                let token = plan_token_with_inputs(project_id, &versions, &rendered, &fingerprint);
                if dry_run {
                    return dry_run_plan_result(rendered, token);
                }
                if let Some(result) = plan_token_mismatch(&args.plan_token, &token) {
                    return result;
                }
                match crate::plan::commit(&self.store, &plan) {
                    Ok(outcome) => text_result(crate::plan::summary(&plan, &outcome)),
                    Err(err) => {
                        error_result_details("VALIDATION", &format!("{err}"), None, json!({}))
                    }
                }
            }
            None => {
                let rendered = if dry_run {
                    "dry-run\nauto_archive: 0 task(s)".to_string()
                } else {
                    "auto_archive: 0 task(s)".to_string()
                };
                let token = plan_token_with_inputs(project_id, &[], &rendered, &fingerprint);
                if dry_run {
                    return dry_run_plan_result(rendered, token);
                }
                if let Some(result) = plan_token_mismatch(&args.plan_token, &token) {
                    return result;
                }
                text_result(rendered)
            }
        }
    }

    #[tool(description = "Export the ledger to Markdown (format 2).")]
    async fn export_markdown(
        &self,
        Parameters(args): Parameters<ExportMarkdownArgs>,
    ) -> Result<CallToolResult, McpError> {
        let (project_id, root, _) = self.resolve(args.project.as_deref()).map_err(internal)?;
        let fingerprint = args_fingerprint(&args);
        let mut config = lock_config(&self.config).clone();
        if let Some(dest) = &args.dest {
            config.export_path = Some(dest.clone());
        }
        let notes = match crate::export::NotesMode::parse(args.notes.as_deref()) {
            Ok(mode) => mode,
            Err(message) => {
                return error_result_details(
                    "VALIDATION",
                    &message,
                    None,
                    json!({ "notes": args.notes }),
                )
            }
        };
        if args.dry_run || args.plan_token.is_some() {
            let path = crate::ops::export_path(std::path::Path::new(&root), &config);
            let lines = vec![format!(
                "dry-run: would export to {} (notes {}{})",
                path.display(),
                args.notes.as_deref().unwrap_or("full"),
                if args.check { " (check only)" } else { "" }
            )];
            let versions = all_versions(&self.store, project_id)?;
            let token = preview_token(project_id, &versions, &lines, &fingerprint);
            if args.dry_run {
                return dry_run_result(project_id, lines, token);
            }
            if let Some(result) = plan_token_mismatch(&args.plan_token, &token) {
                return result;
            }
        }
        match crate::export::export_markdown_with(
            &self.store,
            project_id,
            std::path::Path::new(&root),
            &config,
            args.check,
            args.reflow,
            notes,
        ) {
            Ok(outcome) => text_result(format!(
                "{} {}{}",
                if outcome.changed {
                    "wrote"
                } else {
                    "unchanged"
                },
                outcome.path.display(),
                if outcome.migrated {
                    " (migrated: format 1 -> 2)"
                } else {
                    ""
                }
            )),
            Err(err) => error_result_details("INTERNAL", &format!("{err}"), None, json!({})),
        }
    }

    #[tool(description = "Import a format 1/2 Markdown file into an empty project.")]
    async fn import_markdown(
        &self,
        Parameters(args): Parameters<ImportMarkdownArgs>,
    ) -> Result<CallToolResult, McpError> {
        let (project_id, _root, _) = self.resolve(args.project.as_deref()).map_err(internal)?;
        if args.replace && !args.dry_run && args.plan_token.is_none() && !args.yes {
            return error_result_details(
                "VALIDATION",
                crate::export::REPLACE_CONFIRM_MESSAGE,
                None,
                json!({}),
            );
        }
        let fingerprint = args_fingerprint(&args);
        if args.dry_run || args.plan_token.is_some() {
            let preview = match crate::export::preview_import(
                &self.store,
                project_id,
                std::path::Path::new(&args.path),
                args.allow_lossy,
                args.replace,
            ) {
                Ok(preview) => preview,
                Err(err) => {
                    return error_result_details("VALIDATION", &format!("{err}"), None, json!({}))
                }
            };
            let lines = preview.summary_lines(&args.path);
            let versions = all_versions(&self.store, project_id)?;
            let token = preview_token(project_id, &versions, &lines, &fingerprint);
            if args.dry_run {
                return dry_run_result(project_id, lines, token);
            }
            if let Some(result) = plan_token_mismatch(&args.plan_token, &token) {
                return result;
            }
        }
        match crate::export::import_markdown(
            &self.store,
            project_id,
            std::path::Path::new(&args.path),
            args.allow_lossy,
            args.replace,
        ) {
            Ok(message) => text_result(message),
            Err(err) => error_result_details("VALIDATION", &format!("{err}"), None, json!({})),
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

    // ---------------------------- projects ---------------------------- //
    #[tool(description = "Show which project is active and how it was resolved.")]
    async fn project_info(
        &self,
        Parameters(args): Parameters<ProjectArg>,
    ) -> Result<CallToolResult, McpError> {
        let (project_id, root, reason) = self.resolve(args.project.as_deref()).map_err(internal)?;
        let Stats { open, total, .. } = self.store.stats(project_id).map_err(internal)?;
        let mut text = format!(
            "- root: `{root}`\n- resolved by: {}\n- open: {open} / total: {total}",
            reason.as_str()
        );
        // An empty project is usually a resolution mistake; point at where the
        // tasks actually are.
        if total == 0 {
            let others: Vec<_> = self
                .store
                .list_projects()
                .map_err(internal)?
                .into_iter()
                .filter(|p| p.root != root && p.total_count > 0)
                .take(3)
                .collect();
            if !others.is_empty() {
                text.push_str(
                    "\n\nNo tasks here. Projects with tasks (switch with `use_project`):",
                );
                for project in others {
                    text.push_str(&format!(
                        "\n- **{}** — open {} / total {}\n  `{}`",
                        project.name, project.open_count, project.total_count, project.root
                    ));
                }
            }
        }
        text_result(text)
    }

    #[tool(description = "List every project that has tasks recorded.")]
    async fn list_projects(
        &self,
        Parameters(_args): Parameters<ListProjectsArgs>,
    ) -> Result<CallToolResult, McpError> {
        let projects = self.store.list_projects().map_err(internal)?;
        if projects.is_empty() {
            return text_result("No projects recorded yet.");
        }
        let mut lines = vec!["## Projects".to_string(), String::new()];
        for project in projects {
            lines.push(format!(
                "- **{}** — open {} / total {}\n  `{}`",
                project.name, project.open_count, project.total_count, project.root
            ));
        }
        text_result(lines.join("\n"))
    }

    #[tool(description = "Persist a project root as the default for future sessions.")]
    async fn use_project(
        &self,
        Parameters(args): Parameters<UseProjectArgs>,
    ) -> Result<CallToolResult, McpError> {
        let fingerprint = args_fingerprint(&args);
        if args.dry_run || args.plan_token.is_some() {
            let project_id = self
                .store
                .find_project_id(&args.root)
                .map_err(internal)?
                .unwrap_or(0);
            let lines = vec![format!(
                "dry-run: would set the default project to `{}`",
                args.root
            )];
            let token = preview_token(project_id, &[], &lines, &fingerprint);
            if args.dry_run {
                return dry_run_result(project_id, lines, token);
            }
            if let Some(result) = plan_token_mismatch(&args.plan_token, &token) {
                return result;
            }
        }
        {
            let mut config = lock_config(&self.config);
            config.default_project = Some(args.root.clone());
            config.save().map_err(internal)?;
        }
        self.store
            .ensure_project(&args.root, None)
            .map_err(internal)?;
        text_result(format!("Default project set to `{}`.", args.root))
    }

    #[tool(
        description = "Read the persistent error log (newest first). Optional \
            since/code filters and a limit; json=true returns raw JSONL records."
    )]
    async fn errors(
        &self,
        Parameters(args): Parameters<ErrorsArgs>,
    ) -> Result<CallToolResult, McpError> {
        let limit = args.limit.unwrap_or(50);
        let read_limit = if args.json { usize::MAX } else { limit };
        match self
            .logger
            .read(args.since.as_deref(), args.code.as_deref(), read_limit)
        {
            Ok(records) => {
                if args.json {
                    let recs: Vec<crate::output::Record> = records
                        .iter()
                        .map(|r| {
                            use serde_json::Value;
                            crate::output::record(vec![
                                ("at", Value::from(r.at.clone())),
                                ("code", Value::from(r.code.clone())),
                                ("tool", Value::from(r.tool.clone())),
                                (
                                    "task_id",
                                    r.task_id.clone().map(Value::from).unwrap_or(Value::Null),
                                ),
                                (
                                    "project",
                                    r.project_root
                                        .clone()
                                        .map(Value::from)
                                        .unwrap_or(Value::Null),
                                ),
                                ("message", Value::from(r.message.clone())),
                            ])
                        })
                        .collect();
                    let (slice, total, truncated) =
                        crate::output::paginate(recs, Some(limit), None);
                    text_result(crate::output::render(
                        crate::output::Mode::Json,
                        &slice,
                        total,
                        truncated,
                        &[],
                    ))
                } else {
                    text_result(crate::errors::render_human(&records))
                }
            }
            Err(err) => error_result_details("INTERNAL", &format!("{err}"), None, json!({})),
        }
    }
}

#[tool_handler(name = "tsumugi")]
impl ServerHandler for TodoServer {
    /// List the (possibly filtered) tools from `self.tool_router`. The macro's
    /// default rebuilds a fresh router, which would ignore `TSUMUGI_TOOLS`.
    async fn list_tools(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ListToolsResult, McpError> {
        Ok(rmcp::model::ListToolsResult {
            result_type: Some(rmcp::model::ResultType::COMPLETE),
            tools: self.tool_router.list_all(),
            meta: None,
            next_cursor: None,
            ttl_ms: None,
            cache_scope: None,
        })
    }

    /// Look up a tool from `self.tool_router` (disabled tools return `None`).
    fn get_tool(&self, name: &str) -> Option<rmcp::model::Tool> {
        self.tool_router.get(name).cloned()
    }

    /// The server info and (dynamically built) instructions. Defining this
    /// makes the macro skip its own, so the `TSUMUGI_TOOLS` note can be added.
    fn get_info(&self) -> rmcp::model::ServerConfig {
        rmcp::model::ServerConfig::new(
            rmcp::model::ServerCapabilities::builder()
                .enable_tools()
                .build(),
        )
        .with_server_info(rmcp::model::Implementation::new(
            "tsumugi",
            env!("CARGO_PKG_VERSION"),
        ))
        .with_instructions(self.instructions.clone())
    }

    /// Wrap the generated dispatch so every failure is persisted exactly once
    /// (M10). Successes write nothing; a logging failure never changes the
    /// original result.
    async fn call_tool(
        &self,
        request: rmcp::model::CallToolRequestParams,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::CallToolResponse, McpError> {
        let tool = request.name.to_string();
        let args = request
            .arguments
            .as_ref()
            .map(|m| serde_json::Value::Object(m.clone()));
        let tcc = rmcp::handler::server::tool::ToolCallContext::new(self, request, context);
        let mut result = self.tool_router.call(tcc).await;
        self.append_warnings(&mut result);
        self.log_tool_error(&tool, args.as_ref(), &result);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 1-3: a poisoned config mutex must not take the server down.
    #[test]
    fn lock_config_recovers_from_poison() {
        let config = Arc::new(Mutex::new(Config::default()));
        let poisoner = Arc::clone(&config);
        let _ = std::thread::spawn(move || {
            let _guard = poisoner.lock().unwrap();
            panic!("poison the mutex");
        })
        .join();
        assert!(config.is_poisoned(), "mutex should be poisoned");
        // Recovers instead of panicking on the poisoned lock.
        let guard = lock_config(&config);
        assert!(!guard.require_reason);
    }

    fn commit_code(err: &anyhow::Error) -> (String, String) {
        let result = commit_error(err).expect("commit_error is infallible");
        let sc = result.structured_content.expect("structuredContent");
        (
            sc["error"]["code"].as_str().unwrap_or_default().to_string(),
            sc["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
        )
    }

    // A plain error (no CodedError) falls back to INTERNAL, verbatim. The code
    // is never guessed from the message text any more: rewording a message
    // must not be able to change the code.
    #[test]
    fn commit_error_defaults_to_internal_without_a_coded_error() {
        let (code, message) = commit_code(&anyhow::anyhow!("database is locked"));
        assert_eq!(code, "INTERNAL");
        assert_eq!(message, "database is locked");

        // A message that merely looks like a code prefix is still INTERNAL.
        let (code, message) = commit_code(&anyhow::anyhow!("VERSION_CONFLICT: #1 changed"));
        assert_eq!(code, "INTERNAL");
        assert_eq!(message, "VERSION_CONFLICT: #1 changed");
    }

    // A `CodedError` carries its code as data.
    #[test]
    fn commit_error_uses_a_coded_error() {
        let (code, message) = commit_code(&crate::coded::coded("VERSION_CONFLICT", "#1 changed"));
        assert_eq!(code, "VERSION_CONFLICT");
        assert_eq!(message, "#1 changed");

        let (code, message) = commit_code(&crate::coded::coded("NOT_FOUND", "task #9 not found"));
        assert_eq!(code, "NOT_FOUND");
        assert_eq!(message, "task #9 not found");
    }
}
