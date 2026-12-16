// SPDX-License-Identifier: MIT OR Apache-2.0
//! MCP `query` tools.

use super::*;
use rmcp::{tool, tool_router};

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ListTasksArgs {
    /// Return the M5 output contract (single JSON object).
    #[serde(default)]
    json: bool,
    /// Filter to a single status or a comma-separated list (todo, in_progress, ...).
    #[serde(default)]
    status: Option<String>,
    /// Only tasks carrying this tag.
    #[serde(default)]
    tag: Option<String>,
    /// Include completed and archived tasks.
    #[serde(default)]
    include_done: bool,
    /// Include soft-deleted tasks.
    #[serde(default)]
    include_deleted: bool,
    /// Run a saved view (by name, or a raw query string) instead of the filters.
    #[serde(default)]
    view: Option<String>,
    /// Maximum number of top-level tasks to return (default 50; 0 = unlimited).
    #[serde(default)]
    limit: Option<usize>,
    /// Number of top-level tasks to skip, for paging.
    #[serde(default)]
    offset: Option<usize>,
    /// Deprecated: prefer `json`. `format: "json"` is the same as `json: true`
    /// (both return the M5 envelope).
    #[serde(default)]
    format: Option<String>,
    /// Add `ready` and `why` (reasons a task is not ready) to each JSON record.
    #[serde(default)]
    why: bool,
    /// Override the auto-detected project root.
    #[serde(default)]
    project: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ActiveTasksArgs {
    /// Return the M5 output contract (single JSON object).
    #[serde(default)]
    json: bool,
    /// Maximum number of tasks to return (default 50; 0 = unlimited).
    #[serde(default)]
    limit: Option<usize>,
    /// Number of tasks to skip, for paging.
    #[serde(default)]
    offset: Option<usize>,
    /// Only return tasks with no unresolved blockers.
    #[serde(default)]
    ready_only: bool,
    /// Truncate each title to this many characters (0 = unlimited; default
    /// 120, the same as `list --max-title`). A cut title ends with `…` and its
    /// row gains `title_truncated: true`.
    #[serde(default)]
    max_title: Option<usize>,
    /// Deprecated: prefer `json`. `format: "json"` is the same as `json: true`
    /// (both return the M5 envelope).
    #[serde(default)]
    format: Option<String>,
    /// Override the auto-detected project root.
    #[serde(default)]
    project: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct StatsArgs {
    /// Return the M5 output contract (single JSON object).
    #[serde(default)]
    json: bool,
    /// Deprecated: prefer `json`. `format: "json"` is the same as `json: true`
    /// (both return the M5 envelope).
    #[serde(default)]
    format: Option<String>,
    /// Override the auto-detected project root.
    #[serde(default)]
    project: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ReadyArgs {
    /// Maximum tasks to return (default 20). Applies to the ready body only.
    #[serde(default)]
    limit: Option<usize>,
    /// Return the M5 output contract (single JSON object).
    #[serde(default)]
    json: bool,
    /// Include deferred tasks (and mark them with `deferred: true`).
    #[serde(default)]
    include_deferred: bool,
    /// Also return the ancestor chain of the ready tasks as context rows
    /// (`context_only: true`); context is not counted as ready and not limited.
    #[serde(default)]
    include_parents: bool,
    /// Add `ready` and `why` (the reasons a task is not ready) to each row.
    #[serde(default)]
    why: bool,
    /// `id` restores the pure `id_sort` order (default: the B6-1 four-tier key).
    #[serde(default)]
    sort: Option<String>,
    /// Also return in-progress tasks whose force is still active, marked
    /// `forced: true`. Off by default.
    #[serde(default)]
    include_forced: bool,
    #[serde(default)]
    project: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct UnblocksArgs {
    /// The task whose completion is being considered.
    task_id: String,
    /// Return the M5 output contract (single JSON object).
    #[serde(default)]
    json: bool,
    #[serde(default)]
    project: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct CriticalPathArgs {
    /// Return the M5 output contract (single JSON object).
    #[serde(default)]
    json: bool,
    /// Consider every project and return the single longest chain.
    #[serde(default)]
    all_projects: bool,
    #[serde(default)]
    project: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct GraphArgs {
    /// "mermaid" (default) or "dot".
    #[serde(default)]
    format: Option<String>,
    /// Edge-closure depth (default RECOMPUTE_MAX_DEPTH).
    #[serde(default)]
    depth: Option<u8>,
    /// Maximum nodes per project (default 300); excess is reported as truncated.
    #[serde(default)]
    max_nodes: Option<usize>,
    /// Include done/archived/merged tasks.
    #[serde(default)]
    include_terminal: bool,
    /// Render every project as its own subgraph.
    #[serde(default)]
    all_projects: bool,
    #[serde(default)]
    project: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct FindDuplicatesArgs {
    /// Return the M5 output contract (single JSON object).
    #[serde(default)]
    json: bool,
    /// Minimum similarity to report (default: the tuned suggest threshold).
    #[serde(default)]
    threshold: Option<f64>,
    /// Maximum pairs to return (default 50).
    #[serde(default)]
    limit: Option<usize>,
    /// Only compare live (non-archived) tasks. Default: archived is included;
    /// set `live_only=true` to compare open tasks only.
    #[serde(default)]
    live_only: bool,
    #[serde(default)]
    project: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ViewsArgs {
    /// One of: save, list, delete.
    action: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    query: Option<String>,
    /// Return the M5 output contract (single JSON object); only for `list`.
    #[serde(default)]
    json: bool,
    /// Report the save/delete without writing (`list` is already read-only).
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

#[tool_router(router = tool_router_query, vis = "pub(super)")]
impl TodoServer {
    #[tool(description = "List tasks as a Markdown tree.")]
    async fn list_tasks(
        &self,
        Parameters(args): Parameters<ListTasksArgs>,
    ) -> Result<CallToolResult, McpError> {
        let (project_id, root, _) = self.resolve(args.project.as_deref()).map_err(internal)?;
        if let Some(view) = args.view.clone() {
            let query = self
                .store
                .view_get(project_id, &view)
                .map_err(internal)?
                .unwrap_or(view);
            let tasks = crate::ops::run_view(&self.store, project_id, &query).map_err(internal)?;
            if tasks.is_empty() {
                return text_result(format!("No tasks match view `{query}`."));
            }
            let total = tasks.len();
            let offset = args.offset.unwrap_or(0);
            let shown = page(&tasks, offset, args.limit.unwrap_or(DEFAULT_LIMIT));
            if args.json {
                let mut records = Vec::new();
                if args.why {
                    let now = crate::models::now_iso();
                    flatten_records_why(&self.store, project_id, &shown, &now, &mut records);
                } else {
                    flatten_records(&shown, &mut records);
                }
                return text_result(crate::output::render(
                    crate::output::Mode::Json,
                    &records,
                    total,
                    shown.len() < total,
                    &[],
                ));
            }
            let mut body =
                formatting::render_tree(&shown, Some(&format!("## View `{query}` in `{root}`")));
            if let Some(note) = paging_note(offset, shown.len(), total) {
                body.push_str(&format!("\n\n{note}"));
            }
            return text_result(body);
        }
        let statuses = args.status.map(|s| {
            s.split(',')
                .map(|part| part.trim().to_string())
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
        });
        let tag = args
            .tag
            .as_deref()
            .map(|t| t.trim_start_matches('#').to_string());
        let tasks = self
            .store
            .list_tasks(
                project_id,
                statuses.as_deref(),
                tag.as_deref(),
                args.include_done,
                None,
                args.include_deleted,
            )
            .map_err(internal)?;
        let total = tasks.len();
        let offset = args.offset.unwrap_or(0);
        let shown = page(&tasks, offset, args.limit.unwrap_or(DEFAULT_LIMIT));
        // `format: "json"` is the deprecated spelling of `json: true`; both
        // return the same M5 envelope.
        if args.json || wants_json(&args.format) {
            let mut records = Vec::new();
            if args.why {
                let now = crate::models::now_iso();
                flatten_records_why(&self.store, project_id, &shown, &now, &mut records);
            } else {
                flatten_records(&shown, &mut records);
            }
            return text_result(crate::output::render(
                crate::output::Mode::Json,
                &records,
                total,
                shown.len() < total,
                &[],
            ));
        }
        let mut body = formatting::render_tree(&shown, Some(&format!("## Tasks in `{root}`")));
        if let Some(note) = paging_note(offset, shown.len(), total) {
            body.push_str(&format!("\n\n{note}"));
        }
        text_result(body)
    }

    #[tool(description = "Return every open task (todo/in_progress/blocked), most urgent first.")]
    async fn get_active_tasks(
        &self,
        Parameters(args): Parameters<ActiveTasksArgs>,
    ) -> Result<CallToolResult, McpError> {
        let (project_id, root, _) = self.resolve(args.project.as_deref()).map_err(internal)?;
        let mut tasks = self.store.get_active_tasks(project_id).map_err(internal)?;
        if args.ready_only {
            let mut ready = Vec::new();
            for task in tasks {
                if self
                    .store
                    .unresolved_blockers(project_id, &task.id)
                    .map_err(internal)?
                    .is_empty()
                {
                    ready.push(task);
                }
            }
            tasks = ready;
        }
        if tasks.is_empty() {
            return text_result(format!("No open tasks in `{root}`."));
        }
        let total = tasks.len();
        let offset = args.offset.unwrap_or(0);
        let mut shown = page(&tasks, offset, args.limit.unwrap_or(DEFAULT_LIMIT));
        // `max_title` is display-only: cut every shown title and remember which
        // ones were cut so the structured rows can carry `title_truncated`.
        // The default (120) matches `list --max-title`; 0 is unlimited.
        let max = args.max_title.unwrap_or(120);
        let mut cut: std::collections::HashSet<String> = std::collections::HashSet::new();
        for task in &mut shown {
            let (title, truncated) = formatting::truncate_title(&task.title, max);
            if truncated {
                cut.insert(task.id.clone());
            }
            task.title = title;
        }
        if args.json || wants_json(&args.format) {
            let mut records = Vec::new();
            flatten_records(&shown, &mut records);
            for record in &mut records {
                let is_cut = record
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(|id| cut.contains(id))
                    .unwrap_or(false);
                if is_cut {
                    record.insert("title_truncated".to_string(), serde_json::Value::Bool(true));
                }
            }
            return text_result(crate::output::render(
                crate::output::Mode::Json,
                &records,
                total,
                shown.len() < total,
                &[],
            ));
        }
        let mut body = formatting::render_tree(&shown, None);
        if let Some(note) = paging_note(offset, shown.len(), total) {
            body.push_str(&format!("\n\n{note}"));
        }
        text_result(format!("## Active tasks in `{root}`\n\n{body}"))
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

    #[tool(description = "Save, list, or delete named views (query strings).")]
    async fn views(
        &self,
        Parameters(args): Parameters<ViewsArgs>,
    ) -> Result<CallToolResult, McpError> {
        let (project_id, _root, _) = self.resolve(args.project.as_deref()).map_err(internal)?;
        let fingerprint = args_fingerprint(&args);
        match args.action.as_str() {
            "save" => {
                let (Some(name), Some(query)) = (args.name.as_deref(), args.query.as_deref())
                else {
                    return error_result_details(
                        "VALIDATION",
                        "save requires name and query",
                        None,
                        json!({}),
                    );
                };
                // Reject a view that would not run, with the same parser
                // `list --view` uses (so a broken view cannot be saved). The
                // check runs before the dry-run branch so the preview cannot
                // claim a broken query would be saved.
                if let Err(err) = crate::ops::parse_strict(query) {
                    return commit_error(&err);
                }
                if args.dry_run || args.plan_token.is_some() {
                    let lines = vec![format!("dry-run: would save view `{name}` = `{query}`")];
                    let token = preview_token(project_id, &[], &lines, &fingerprint);
                    if args.dry_run {
                        return dry_run_result(project_id, lines, token);
                    }
                    if let Some(result) = plan_token_mismatch(&args.plan_token, &token) {
                        return result;
                    }
                }
                self.store
                    .view_save(project_id, name, query)
                    .map_err(internal)?;
                text_result(format!("Saved view `{name}` = `{query}`."))
            }
            "list" => {
                let rows = self.store.view_list(project_id).map_err(internal)?;
                if args.json {
                    let records: Vec<crate::output::Record> = rows
                        .iter()
                        .map(|(name, query)| {
                            use serde_json::Value;
                            crate::output::record(vec![
                                ("name", Value::from(name.clone())),
                                ("query", Value::from(query.clone())),
                            ])
                        })
                        .collect();
                    let total = records.len();
                    return text_result(crate::output::render(
                        crate::output::Mode::Json,
                        &records,
                        total,
                        false,
                        &[],
                    ));
                }
                if rows.is_empty() {
                    return text_result("No saved views.");
                }
                text_result(
                    rows.iter()
                        .map(|(name, query)| format!("- **{name}**: `{query}`"))
                        .collect::<Vec<_>>()
                        .join("\n"),
                )
            }
            "delete" => {
                let Some(name) = args.name.as_deref() else {
                    return error_result_details(
                        "VALIDATION",
                        "delete requires name",
                        None,
                        json!({ "action": "delete" }),
                    );
                };
                if args.dry_run || args.plan_token.is_some() {
                    let count = self
                        .store
                        .view_list(project_id)
                        .map_err(internal)?
                        .iter()
                        .filter(|(saved, _)| saved == name)
                        .count();
                    let lines = vec![format!(
                        "dry-run: would delete {count} view(s) named `{name}`"
                    )];
                    let token = preview_token(project_id, &[], &lines, &fingerprint);
                    if args.dry_run {
                        return dry_run_result(project_id, lines, token);
                    }
                    if let Some(result) = plan_token_mismatch(&args.plan_token, &token) {
                        return result;
                    }
                }
                let deleted = self.store.view_delete(project_id, name).map_err(internal)?;
                text_result(format!("Deleted {deleted} view(s)."))
            }
            other => error_result_details(
                "VALIDATION",
                &format!("unknown action {other:?}"),
                Some("use save, list, delete"),
                json!({ "action": other }),
            ),
        }
    }

    #[tool(
        description = "Score candidate duplicate task pairs (highest score first, capped at `limit`)."
    )]
    async fn find_duplicates(
        &self,
        Parameters(args): Parameters<FindDuplicatesArgs>,
    ) -> Result<CallToolResult, McpError> {
        let (project_id, _root, _) = self.resolve(args.project.as_deref()).map_err(internal)?;
        let cfg = SimConfig::default();
        let threshold = args.threshold.unwrap_or(cfg.suggest_threshold);
        let limit = args.limit.unwrap_or(DEFAULT_LIMIT);
        let include_archived = !args.live_only;
        if args.json {
            let pairs = self
                .store
                .find_duplicates(project_id, &cfg, threshold, usize::MAX, include_archived)
                .map_err(internal)?;
            let records: Vec<crate::output::Record> = pairs
                .iter()
                .map(|p| {
                    use serde_json::Value;
                    crate::output::record(vec![
                        ("score", Value::from(p.score)),
                        ("title_sim", Value::from(p.title_sim)),
                        ("body_sim", p.body_sim.map_or(Value::Null, Value::from)),
                        ("bonus", Value::from(p.bonus)),
                        ("a", Value::from(p.a.clone())),
                        ("b", Value::from(p.b.clone())),
                        ("same_file", Value::from(p.same_file)),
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
        let pairs = self
            .store
            .find_duplicates(project_id, &cfg, threshold, limit, include_archived)
            .map_err(internal)?;
        if pairs.is_empty() {
            return text_result("No duplicate candidates.");
        }
        let mut lines: Vec<String> = pairs
            .iter()
            .map(|p| {
                let body = p
                    .body_sim
                    .map_or_else(|| "-".to_string(), |v| format!("{v:.2}"));
                let tag = if p.same_file { " same_file" } else { "" };
                format!(
                    "score={:.2} title_sim={:.2} body_sim={} bonus={:.2}  #{} <-> #{}{}",
                    p.score, p.title_sim, body, p.bonus, p.a, p.b, tag
                )
            })
            .collect();
        lines.push(format!("{} pairs", pairs.len()));
        text_result(lines.join("\n"))
    }

    #[tool(description = "Return the next actionable tasks: todo, unblocked, most urgent first.")]
    async fn ready(
        &self,
        Parameters(args): Parameters<ReadyArgs>,
    ) -> Result<CallToolResult, McpError> {
        let (project_id, root, _) = self.resolve(args.project.as_deref()).map_err(internal)?;
        let limit = args.limit.unwrap_or(20);
        let sort_by_id = args.sort.as_deref() == Some("id");
        let now = crate::models::now_iso();
        // Fetch everything so `total` is the real ready count; `limit` then
        // applies to the ready body only (never to context).
        let all = self
            .store
            .ready_rows_at(
                project_id,
                usize::MAX,
                args.include_deferred,
                sort_by_id,
                &now,
            )
            .map_err(internal)?;
        let ready_count = all.len();
        let truncated = ready_count > limit;
        let body: Vec<crate::store::ReadyRow> = all.into_iter().take(limit).collect();

        // `--include-forced`: in-progress tasks whose force is still active.
        let forced: Vec<crate::models::Task> = if args.include_forced {
            self.store
                .forced_in_progress(project_id, &now)
                .map_err(internal)?
        } else {
            Vec::new()
        };
        let forced_count = forced.len();

        // `--include-parents`: the ancestor chain of the returned body, deduped
        // and sorted by id_sort. Ancestors are emitted even if blocked.
        let mut context: Vec<crate::models::Task> = Vec::new();
        if args.include_parents {
            use std::collections::HashSet;
            let body_ids: HashSet<&str> = body.iter().map(|r| r.task.id.as_str()).collect();
            let mut seen: HashSet<String> = HashSet::new();
            let mut ids: Vec<String> = Vec::new();
            for row in &body {
                for aid in self
                    .store
                    .ancestor_ids(project_id, &row.task.id)
                    .map_err(internal)?
                {
                    if !body_ids.contains(aid.as_str()) && seen.insert(aid.clone()) {
                        ids.push(aid);
                    }
                }
            }
            for id in ids {
                if let Some(task) = self.store.get_task(project_id, &id).map_err(internal)? {
                    context.push(task);
                }
            }
            context.sort_by(|a, b| a.id_sort.cmp(&b.id_sort).then_with(|| a.id.cmp(&b.id)));
        }
        let context_count = context.len();

        if args.json {
            let mut records: Vec<crate::output::Record> = Vec::new();
            for task in &forced {
                let mut record = task_record(task);
                record.insert("forced".to_string(), serde_json::Value::Bool(true));
                records.push(record);
            }
            for task in &context {
                let mut record = ready_record(task, true, args.include_deferred, false);
                if args.why {
                    record.insert("ready".to_string(), serde_json::Value::Bool(false));
                    record.insert(
                        "why".to_string(),
                        serde_json::Value::Array(why_values(
                            &self.store,
                            project_id,
                            &task.id,
                            &now,
                        )),
                    );
                }
                records.push(record);
            }
            for row in &body {
                let mut record =
                    ready_record(&row.task, false, args.include_deferred, row.deferred);
                if args.why {
                    record.insert("ready".to_string(), serde_json::Value::Bool(true));
                    record.insert(
                        "why".to_string(),
                        serde_json::Value::Array(why_values(
                            &self.store,
                            project_id,
                            &row.task.id,
                            &now,
                        )),
                    );
                }
                records.push(record);
            }
            let mut root_obj = serde_json::Map::new();
            root_obj.insert(
                "v".to_string(),
                serde_json::Value::from(crate::output::VERSION),
            );
            root_obj.insert("total".to_string(), serde_json::Value::from(ready_count));
            root_obj.insert("truncated".to_string(), serde_json::Value::Bool(truncated));
            if args.include_parents {
                root_obj.insert(
                    "context_count".to_string(),
                    serde_json::Value::from(context_count),
                );
            }
            if args.include_forced {
                root_obj.insert(
                    "forced_count".to_string(),
                    serde_json::Value::from(forced_count),
                );
            }
            root_obj.insert(
                "records".to_string(),
                serde_json::Value::Array(
                    records.into_iter().map(serde_json::Value::Object).collect(),
                ),
            );
            return text_result(serde_json::Value::Object(root_obj).to_string());
        }

        if body.is_empty() && context.is_empty() && forced.is_empty() {
            return text_result(format!("Nothing ready in `{root}`."));
        }
        let mut out = format!("## Ready in `{root}`\n\n");
        for task in &forced {
            out.push_str(&format!("- forced: `#{}` {}\n", task.id, task.title));
        }
        for task in &context {
            out.push_str(&format!("- context: `#{}` {}\n", task.id, task.title));
        }
        if !context.is_empty() {
            out.push('\n');
        }
        let tasks: Vec<crate::models::Task> = body.into_iter().map(|row| row.task).collect();
        out.push_str(&formatting::render_tree(&tasks, None));
        text_result(out)
    }

    #[tool(description = "Tasks that would become ready if this task were completed.")]
    async fn unblocks(
        &self,
        Parameters(args): Parameters<UnblocksArgs>,
    ) -> Result<CallToolResult, McpError> {
        let (project_id, _root, _) = self.resolve(args.project.as_deref()).map_err(internal)?;
        let id = clean_id(&args.task_id);
        let now = crate::models::now_iso();
        let (tasks, truncated) = self
            .store
            .unblocks(project_id, &id, &now)
            .map_err(internal)?;
        if args.json {
            let records: Vec<crate::output::Record> = tasks.iter().map(task_record).collect();
            let mut root_obj = serde_json::Map::new();
            root_obj.insert(
                "v".to_string(),
                serde_json::Value::from(crate::output::VERSION),
            );
            root_obj.insert("total".to_string(), serde_json::Value::from(tasks.len()));
            root_obj.insert("truncated".to_string(), serde_json::Value::Bool(truncated));
            root_obj.insert(
                "records".to_string(),
                serde_json::Value::Array(
                    records.into_iter().map(serde_json::Value::Object).collect(),
                ),
            );
            return text_result(serde_json::Value::Object(root_obj).to_string());
        }
        if tasks.is_empty() {
            return text_result(format!("Completing #{id} would unblock nothing."));
        }
        let list = tasks
            .iter()
            .map(|t| format!("- `#{}` {}", t.id, t.title))
            .collect::<Vec<_>>()
            .join("\n");
        let note = if truncated {
            "\n\nwarn: recompute truncated at 16"
        } else {
            ""
        };
        text_result(format!(
            "Completing #{id} would unblock {} task(s):\n\n{list}{note}",
            tasks.len()
        ))
    }

    #[tool(description = "The longest dependency chain of remaining work (critical path).")]
    async fn critical_path(
        &self,
        Parameters(args): Parameters<CriticalPathArgs>,
    ) -> Result<CallToolResult, McpError> {
        let cp = if args.all_projects {
            self.store.critical_path_all().map_err(internal)?
        } else {
            let (project_id, _root, _) = self.resolve(args.project.as_deref()).map_err(internal)?;
            self.store.critical_path(project_id).map_err(internal)?
        };
        if args.json {
            let mut root = serde_json::Map::new();
            root.insert(
                "project_id".to_string(),
                serde_json::Value::from(cp.project_id),
            );
            root.insert(
                "path".to_string(),
                serde_json::Value::Array(
                    cp.path
                        .iter()
                        .map(|t| serde_json::Value::from(t.id.clone()))
                        .collect(),
                ),
            );
            root.insert("length".to_string(), serde_json::Value::from(cp.length));
            root.insert(
                "truncated".to_string(),
                serde_json::Value::Bool(cp.truncated),
            );
            if let Some(reason) = cp.reason {
                root.insert("reason".to_string(), serde_json::Value::from(reason));
            }
            let value = serde_json::Value::Object(root);
            let mut result = text_result(value.to_string())?;
            result.structured_content = Some(value);
            return Ok(result);
        }
        let mut out = String::new();
        for task in &cp.path {
            out.push_str(&format!("#{} {}\n", task.id, task.title));
        }
        match cp.reason {
            Some(reason) => out.push_str(&format!("length: 0 ({reason})\n")),
            None => out.push_str(&format!("length: {}\n", cp.length)),
        }
        out.push_str(&format!("truncated: {}", cp.truncated));
        text_result(out)
    }

    #[tool(description = "Render the dependency graph as mermaid or dot.")]
    async fn graph(
        &self,
        Parameters(args): Parameters<GraphArgs>,
    ) -> Result<CallToolResult, McpError> {
        let format = match args.format.as_deref() {
            None => crate::graph::Format::Mermaid,
            Some(value) => match crate::graph::Format::parse(value) {
                Some(format) => format,
                None => {
                    return error_result_details(
                        "VALIDATION",
                        &format!("unknown format {value:?} (use mermaid or dot)"),
                        None,
                        json!({ "format": value }),
                    )
                }
            },
        };
        let depth = args.depth.unwrap_or(crate::closure::RECOMPUTE_MAX_DEPTH);
        let max_nodes = args.max_nodes.unwrap_or(300);
        let (projects, truncated) = if args.all_projects {
            self.store
                .graph_all(depth, max_nodes, args.include_terminal)
                .map_err(internal)?
        } else {
            let (project_id, _root, _) = self.resolve(args.project.as_deref()).map_err(internal)?;
            let (project, truncated) = self
                .store
                .graph(project_id, depth, max_nodes, args.include_terminal)
                .map_err(internal)?;
            (vec![project], truncated)
        };
        text_result(crate::graph::render(format, &projects, truncated))
    }

    #[tool(description = "Show task counts by status, priority and tag.")]
    async fn stats(
        &self,
        Parameters(args): Parameters<StatsArgs>,
    ) -> Result<CallToolResult, McpError> {
        let (project_id, root, _) = self.resolve(args.project.as_deref()).map_err(internal)?;
        let data = self.store.stats(project_id).map_err(internal)?;
        if args.json || wants_json(&args.format) {
            let mut records = Vec::new();
            for (key, count) in &data.by_status {
                records.push(stats_record("status", key, *count));
            }
            for (key, count) in &data.open_by_priority {
                records.push(stats_record("priority", key, *count));
            }
            for (key, count) in &data.tags {
                records.push(stats_record("tag", key, *count));
            }
            let total = records.len();
            return text_result(crate::output::render(
                crate::output::Mode::Json,
                &records,
                total,
                false,
                &[],
            ));
        }
        text_result(format!(
            "## Stats for `{root}`\n\n{}",
            formatting::render_stats(&data)
        ))
    }
}
