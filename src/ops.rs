// SPDX-License-Identifier: MIT OR Apache-2.0
//! Shared operations used by both the MCP tools and the CLI.

use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::comments;
use crate::config::Config;
use crate::store::{Store, Task};

/// Comment keywords to match, falling back to the built-in defaults.
/// The full task record shared by the CLI `show` and the MCP `get_task`, so
/// the two cannot drift. `None` means the task does not exist.
pub fn task_detail_json(
    store: &Store,
    project_id: i64,
    root: &str,
    id: &str,
) -> Result<Option<serde_json::Value>> {
    let Some(task) = store.get_task(project_id, id)? else {
        return Ok(None);
    };
    let now = crate::models::now_iso();
    let blocked = store.is_blocked(project_id, id, &now)?;
    let source_ref = store.source_ref(project_id, id)?;
    let sources = store.task_sources(project_id, id)?;
    let activity = store.activity(project_id, Some(id), None, 100)?;
    // Only an `in_progress` task has a start; both fields are null otherwise.
    let in_progress_since = if task.status == "in_progress" {
        store.in_progress_since(project_id, id)?
    } else {
        None
    };
    let elapsed_seconds = in_progress_since
        .as_deref()
        .and_then(|since| elapsed_seconds(since, &now));
    Ok(Some(serde_json::json!({
        "project": root,
        "id": task.id,
        "title": task.title,
        "description": task.description,
        "status": task.status,
        "priority": task.priority,
        "due": task.due,
        "assignee": task.assignee,
        "parent_id": task.parent_id,
        "tags": task.tags,
        "blocked": blocked,
        "version": task.version,
        "source_ref": source_ref,
        "archived_reason": task.archived_reason,
        "defer_until": task.defer_until,
        "compacted": store.is_compacted(project_id, &task.id)?,
        "in_progress_since": in_progress_since,
        "elapsed_seconds": elapsed_seconds,
        "notes": task
            .notes
            .iter()
            .map(|n| serde_json::json!({"body": n.body, "created_at": n.created_at}))
            .collect::<Vec<_>>(),
        "sources": sources
            .iter()
            .map(|(file, line)| serde_json::json!({"file": file, "line": line}))
            .collect::<Vec<_>>(),
        "activity": activity
            .iter()
            .map(|a| serde_json::json!({
                "at": a.at, "action": a.action, "field": a.field,
                "old_value": a.old_value, "new_value": a.new_value,
            }))
            .collect::<Vec<_>>(),
    })))
}

/// Seconds between two `YYYY-MM-DDTHH:MM:SSZ` stamps, clamped at 0. `None` if
/// either does not parse.
fn elapsed_seconds(since: &str, now: &str) -> Option<i64> {
    let since = chrono::DateTime::parse_from_rfc3339(since).ok()?;
    let now = chrono::DateTime::parse_from_rfc3339(now).ok()?;
    Some((now - since).num_seconds().max(0))
}

pub fn effective_kinds(config: &Config) -> Vec<String> {
    if config.comment_kinds.is_empty() {
        comments::DEFAULT_KINDS
            .iter()
            .map(|s| s.to_string())
            .collect()
    } else {
        config.comment_kinds.clone()
    }
}

/// Marker the pre-commit hook greps for. Changing this string silently breaks
/// the hook, so it is a constant with a test pinning its value.
pub const DEFERRED_MARKER: &str = "comments deferred";

/// Sync TODO comments from git (or a full worktree scan) as a plan.
///
/// Builds a read-only plan, renders it for a dry run, or commits it (which
/// writes one `sync` summary row) otherwise.
#[allow(clippy::too_many_arguments)]
pub fn sync(
    store: &Store,
    project_id: i64,
    root: &Path,
    config: &Config,
    from: &str,
    from_explicit: bool,
    dry_run: bool,
    paths: Option<&[String]>,
    full: bool,
) -> Result<String> {
    let plan = crate::plan::sync(
        store,
        project_id,
        root,
        config,
        from,
        from_explicit,
        dry_run,
        paths,
        full,
    )?;
    if dry_run {
        Ok(crate::plan::render(&plan))
    } else {
        let outcome = crate::plan::commit(store, &plan)?;
        let mut out = crate::plan::summary(&plan, &outcome);
        if let crate::plan::CommitOutcome::Sync { truncated, .. } = &outcome {
            if *truncated > 0 {
                // `--full` completes in one pass, so the next step is a scoped
                // run; a diff sync points at `--full` instead.
                let hint = if full {
                    let dir = paths
                        .and_then(|p| p.first())
                        .map(String::as_str)
                        .unwrap_or("<dir>");
                    format!("run sync --full --paths {dir}")
                } else {
                    "run sync --full".to_string()
                };
                out.push_str(&format!("\nwarn: {truncated} {DEFERRED_MARKER}; {hint}"));
            }
        }
        Ok(out)
    }
}

/// Archive `done` tasks older than `config.auto_archive_days`, rendering the
/// plan (a `dry-run` prefix when `dry_run`). Commits unless `dry_run`.
pub fn auto_archive(
    store: &Store,
    project_id: i64,
    config: &Config,
    dry_run: bool,
) -> Result<String> {
    match config.auto_archive_days {
        Some(days) => {
            let plan = crate::plan::auto_archive(store, project_id, days, dry_run)?;
            if dry_run {
                return Ok(crate::plan::render(&plan));
            }
            let outcome = crate::plan::commit(store, &plan)?;
            Ok(crate::plan::summary(&plan, &outcome))
        }
        None => Ok(if dry_run {
            "dry-run\nauto_archive: 0 task(s)".to_string()
        } else {
            "auto_archive: 0 task(s)".to_string()
        }),
    }
}

/// Where the exported Markdown lives.
pub fn export_path(root: &Path, config: &Config) -> PathBuf {
    match &config.export_path {
        Some(path) => {
            let path = PathBuf::from(path);
            // A relative `export_path` resolves against the project root, not
            // the process cwd (which made the destination depend on where
            // `export` happened to be run from).
            if path.is_absolute() {
                path
            } else {
                root.join(path)
            }
        }
        None => root.join("docs/todo.md"),
    }
}

fn flatten(tasks: Vec<crate::store::Task>, out: &mut Vec<crate::store::Task>) {
    for mut task in tasks {
        let children = std::mem::take(&mut task.children);
        out.push(task);
        flatten(children, out);
    }
}

// ---------------------------------------------------------------------- //
// saved views (spec 3.6)
// ---------------------------------------------------------------------- //
#[derive(Default)]
pub(crate) struct ViewQuery {
    statuses: Vec<String>,
    tags: Vec<String>,
    priorities: Vec<String>,
    owners: Vec<String>,
    paths: Vec<String>,
    words: Vec<String>,
    excludes: Vec<String>,
    flags: Vec<String>,
    ready: Option<bool>,
    blocked: Option<bool>,
}

/// Parse a saved-view query.
///
/// The documented keys are `status`, `tag`, `priority`, `ready` and `blocked`.
/// `is:`, `path:`, `@owner`, `-exclude` and a bare word are also accepted (they
/// predate the documented set, so old views keep working). A **colon key that
/// is not recognised** (`stat:todo`) is a `VALIDATION` error, so a typo fails
/// instead of silently matching nothing.
pub(crate) fn parse_strict(query: &str) -> Result<ViewQuery> {
    let mut parsed = ViewQuery::default();
    for token in query.split_whitespace() {
        if let Some(v) = token.strip_prefix("status:") {
            parsed.statuses.extend(
                v.split(',')
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_lowercase()),
            );
        } else if let Some(v) = token.strip_prefix("tag:") {
            parsed.tags.extend(
                v.split(',')
                    .filter(|s| !s.is_empty())
                    .map(|s| s.trim_start_matches('#').to_lowercase()),
            );
        } else if let Some(v) = token.strip_prefix("priority:") {
            parsed.priorities.extend(
                v.split(',')
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_lowercase()),
            );
        } else if let Some(v) = token.strip_prefix("ready:") {
            parsed.ready = Some(parse_view_bool(v)?);
        } else if let Some(v) = token.strip_prefix("blocked:") {
            parsed.blocked = Some(parse_view_bool(v)?);
        } else if let Some(v) = token.strip_prefix('@') {
            parsed.owners.push(v.to_lowercase());
        } else if let Some(v) = token.strip_prefix("path:") {
            parsed.paths.push(v.to_string());
        } else if let Some(v) = token.strip_prefix("is:") {
            parsed.flags.push(v.to_lowercase());
        } else if let Some(v) = token.strip_prefix('-') {
            if !v.is_empty() {
                parsed.excludes.push(v.to_lowercase());
            }
        } else if let Some((key, _)) = token.split_once(':') {
            return Err(crate::coded::coded(
                "VALIDATION",
                format!("unknown view key {key:?} (use status/tag/priority/ready/blocked)"),
            ));
        } else {
            parsed.words.push(token.to_lowercase());
        }
    }
    Ok(parsed)
}

/// `ready:true` / `blocked:false` etc.; anything else is a `VALIDATION` error.
fn parse_view_bool(value: &str) -> Result<bool> {
    match value.to_lowercase().as_str() {
        "true" | "yes" | "1" => Ok(true),
        "false" | "no" | "0" => Ok(false),
        other => Err(crate::coded::coded(
            "VALIDATION",
            format!("expected a boolean for a view key, got {other:?}"),
        )),
    }
}

/// Run a saved-view query string and return the matching tasks.
pub fn run_view(store: &Store, project_id: i64, query: &str) -> Result<Vec<Task>> {
    let parsed = parse_strict(query)?;
    let tree = store.list_tasks(project_id, None, None, true, None, false)?;
    let mut all = Vec::new();
    flatten(tree, &mut all);
    all.sort_by(|a, b| a.id_sort.cmp(&b.id_sort));

    let actor = crate::store::current_actor().to_lowercase();
    let now = crate::models::now_iso();
    let today = chrono::Utc::now()
        .date_naive()
        .format("%Y-%m-%d")
        .to_string();

    let mut out = Vec::new();
    for task in all {
        if matches_query(store, project_id, &task, &parsed, &actor, &today, &now)? {
            out.push(task);
        }
    }
    Ok(out)
}

fn matches_query(
    store: &Store,
    project_id: i64,
    task: &Task,
    query: &ViewQuery,
    actor: &str,
    today: &str,
    now: &str,
) -> Result<bool> {
    if !query.statuses.is_empty() && !query.statuses.iter().any(|s| s == &task.status) {
        return Ok(false);
    }
    if !query.priorities.is_empty() && !query.priorities.iter().any(|p| p == &task.priority) {
        return Ok(false);
    }
    if let Some(blocked) = query.blocked {
        if store.is_blocked(project_id, &task.id, now)? != blocked {
            return Ok(false);
        }
    }
    if let Some(ready) = query.ready {
        let is_ready = task.status == "todo"
            && !store.is_blocked(project_id, &task.id, now)?
            && task.defer_until.is_none();
        if is_ready != ready {
            return Ok(false);
        }
    }
    if !query.tags.is_empty() && !task.tags.iter().any(|t| query.tags.contains(t)) {
        return Ok(false);
    }
    if !query.owners.is_empty() {
        let assignee = task.assignee.clone().unwrap_or_default().to_lowercase();
        if !query.owners.iter().any(|o| o == &assignee) {
            return Ok(false);
        }
    }
    if !query.paths.is_empty() {
        let files = store.task_source_files(project_id, &task.id)?;
        if !query
            .paths
            .iter()
            .any(|p| files.iter().any(|f| f.starts_with(p)))
        {
            return Ok(false);
        }
    }
    let title = task.title.to_lowercase();
    if !query.words.iter().all(|w| title.contains(w)) {
        return Ok(false);
    }
    if query.excludes.iter().any(|w| title.contains(w)) {
        return Ok(false);
    }
    for flag in &query.flags {
        match flag.as_str() {
            "overdue" => {
                let overdue = task.due.as_deref().map(|d| d < today).unwrap_or(false);
                if !overdue {
                    return Ok(false);
                }
            }
            "due" => {
                let soon = (chrono::Utc::now().date_naive() + chrono::Duration::days(7))
                    .format("%Y-%m-%d")
                    .to_string();
                match task.due.as_deref() {
                    Some(due) if due <= soon.as_str() => {}
                    _ => return Ok(false),
                }
            }
            "stale" => {
                if !store.task_has_missing_source(project_id, &task.id)? {
                    return Ok(false);
                }
            }
            "mine" => {
                let assignee = task.assignee.clone().unwrap_or_default().to_lowercase();
                if assignee != *actor {
                    return Ok(false);
                }
            }
            "new" => {
                let week_ago = (chrono::Utc::now() - chrono::Duration::days(7))
                    .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
                if task.created_at < week_ago {
                    return Ok(false);
                }
            }
            _ => {}
        }
    }
    Ok(true)
}
