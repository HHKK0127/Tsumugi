// SPDX-License-Identifier: MIT OR Apache-2.0
//! MCP `admin` tools.

use super::*;
use rmcp::{tool, tool_router};

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ProjectArg {
    /// Override the auto-detected project root.
    #[serde(default)]
    project: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ImportCommentsArgs {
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
pub(super) struct SyncCommentsArgs {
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
pub(super) struct ErrorsArgs {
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
pub(super) struct HookInstallArgs {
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
pub(super) struct ExportMarkdownArgs {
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
pub(super) struct ImportMarkdownArgs {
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
pub(super) struct AutoArchiveArgs {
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
pub(super) struct UseProjectArgs {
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
pub(super) struct ListProjectsArgs {}

#[tool_router(router = tool_router_admin, vis = "pub(super)")]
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
