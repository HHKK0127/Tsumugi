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
mod tools_task;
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

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ProjectArg {
    /// Override the auto-detected project root.
    #[serde(default)]
    project: Option<String>,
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
        Self::tool_router_remaining() + Self::tool_router_task() + Self::tool_router_query()
    }
}

#[tool_router(router = tool_router_remaining, vis = "pub(super)")]
impl TodoServer {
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
