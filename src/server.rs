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
use rmcp::{tool_handler, ErrorData as McpError, ServerHandler};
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
// Submodules (router methods are combined in one place).
mod helpers;
mod tools_admin;
mod tools_note;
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

impl<S, T: DeserializeOwned + JsonSchema> FromContextPart<ToolCallContext<'_, S>>
    for Parameters<T>
{
    fn from_context_part(context: &mut ToolCallContext<S>) -> Result<Self, McpError> {
        let arguments = context.arguments.take().unwrap_or_default();
        let value = serde_json::Value::Object(arguments);
        serde_json::from_value(value.clone())
            .map(Parameters)
            .map_err(|error| {
                McpError::invalid_params(invalid_params_message::<T>(&value, &error), None)
            })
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
        - Single-task tools take `task_ids` (e.g. [\"12\"]); note text uses `body` (e.g. {\"task_ids\":[\"12\"],\"body\":\"...\"}). Old `task_id`/`note` still work with a deprecation warning until 0.4.0.\n\
        - Tasks live under the current project; call project_info to see which one.\n\
        - `TSUMUGI_TOOLS` accepts comma-separated tool names or the presets `read`, `readwrite`, `full` (default: all tools).\n\
        - Full tool/CLI details: run `tsumugi --help`.";

/// Lock the config mutex, recovering from poisoning. A panic while holding the
/// lock must not take the server down permanently.
fn lock_config(config: &Mutex<Config>) -> std::sync::MutexGuard<'_, Config> {
    config
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Read-only preset: common inspection tools only. The compaction family and
/// the rarely needed `graph` / `critical_path` are intentionally excluded.
const TOOLS_READ: &[&str] = &[
    "activity",
    "errors",
    "find_duplicates",
    "get_active_tasks",
    "get_task",
    "list_projects",
    "list_tasks",
    "project_info",
    "ready",
    "stats",
    "unblocks",
];

/// Day-to-day preset: read tools plus task/note/view mutations. Admin,
/// import/export, compaction and graph tools stay in `full`.
const TOOLS_READWRITE: &[&str] = &[
    "activity",
    "add_note",
    "add_subtask",
    "add_task",
    "archive_task",
    "complete_task",
    "delete_task",
    "errors",
    "find_duplicates",
    "get_active_tasks",
    "get_task",
    "list_projects",
    "list_tasks",
    "merge_tasks",
    "project_info",
    "purge_task",
    "ready",
    "restore_task",
    "start_task",
    "stats",
    "unarchive_task",
    "unblocks",
    "unmerge",
    "update_task",
    "views",
];

/// Expand one `TSUMUGI_TOOLS` token: preset names expand to their tool list,
/// anything else is kept verbatim for the unknown-name check.
fn expand_tool_token(token: &str, all: &[String]) -> Vec<String> {
    match token {
        "read" => TOOLS_READ.iter().map(|s| s.to_string()).collect(),
        "readwrite" => TOOLS_READWRITE.iter().map(|s| s.to_string()).collect(),
        "full" => all.to_vec(),
        other => vec![other.to_string()],
    }
}

/// Apply `TSUMUGI_TOOLS` at registration time (B9-3): unknown names fail the
/// build, everything else is disabled so it is invisible and uncallable.
/// Presets (`read`, `readwrite`, `full`) expand before validation; an
/// unfiltered server exposes all tools. Returns the instructions string (with
/// the filter note when active).
fn apply_tool_filter(router: &mut ToolRouter<TodoServer>) -> AnyResult<String> {
    let mut instructions = BASE_INSTRUCTIONS.to_string();
    let Ok(spec) = std::env::var("TSUMUGI_TOOLS") else {
        return Ok(instructions);
    };
    let all: Vec<String> = router
        .list_all()
        .iter()
        .map(|t| t.name.to_string())
        .collect();
    let mut wanted: Vec<String> = Vec::new();
    for token in spec.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        for name in expand_tool_token(token, &all) {
            if !wanted.contains(&name) {
                wanted.push(name);
            }
        }
    }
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
        Self::tool_router_task()
            + Self::tool_router_note()
            + Self::tool_router_query()
            + Self::tool_router_admin()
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
