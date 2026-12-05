//! Dry-run plans (M6).
//!
//! Every mutating operation is expressed as a `Plan`: a read-only snapshot of
//! what *would* change, built once (including the timestamp it used), rendered
//! purely, and only then committed. `Plan` is a per-tool enum so that adding a
//! variant forces `render`/`commit` to handle it (the `match` is exhaustive).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Result};
use chrono::{Duration, SecondsFormat, Utc};

use crate::comments;
use crate::config::Config;
use crate::git;
use crate::models::{Priority, Status};
use crate::store::{comment_hash, CommentPlan, DuePolicy, MergeMaterials, PriorityPolicy, Store, TaskUpdate};

/// One affected task, for the dry-run listing.
#[derive(Debug, Clone)]
pub struct Target {
    pub id: String,
    pub title: String,
    pub completed_at: Option<String>,
}

/// Plan for `auto_archive`.
#[derive(Debug)]
pub struct AutoArchive {
    pub project_id: i64,
    pub dry_run: bool,
    /// Timestamp captured once when the plan was built.
    pub now: String,
    pub cutoff: String,
    pub targets: Vec<Target>,
}

/// What a source comment resolved to when planned.
#[derive(Debug, Clone)]
pub enum CommentAction {
    New,
    Duplicate(String),
    AlreadyTracked,
}

/// A source comment considered by `sync_comments`.
#[derive(Debug, Clone)]
pub struct PlannedComment {
    pub action: CommentAction,
    pub path: String,
    pub line: i64,
    pub kind: String,
    pub hash: String,
    pub text: String,
}

/// Plan for `sync_comments`.
#[derive(Debug)]
pub struct Sync {
    pub project_id: i64,
    pub dry_run: bool,
    pub root: PathBuf,
    pub from: String,
    pub paths: Option<Vec<String>>,
    pub full: bool,
    pub renames: Vec<(String, String)>,
    pub comments: Vec<PlannedComment>,
    /// Sources that just went missing (`missing_since` to set on commit).
    pub missing: Vec<(String, String)>,
    /// Sources that reappeared (`missing_since` to clear on commit).
    pub cleared: Vec<(String, String)>,
    pub stale: Vec<Target>,
    /// New comments skipped because of `config.sync_max_new`.
    pub truncated: usize,
    /// Full-scan seen set (used by `commit` only for `full`).
    pub seen: Vec<(String, String)>,
    pub stale_days: u32,
}

/// A dry-run plan for one tool.
#[derive(Debug)]
pub enum Plan {
    AutoArchive(AutoArchive),
    Sync(Sync),
    Delete(Delete),
    Purge(Purge),
    Restore(Restore),
    Update(Update),
    Import(Import),
    Merge(Merge),
}

/// What a committed plan actually changed.
#[derive(Debug, Default)]
pub enum CommitOutcome {
    #[default]
    None,
    AutoArchive {
        archived: usize,
    },
    Sync {
        added: usize,
        skipped_duplicate: usize,
        skipped_tracked: usize,
        removed: usize,
        stale: usize,
        truncated: usize,
    },
    Delete {
        deleted: usize,
        already: usize,
    },
    Purge {
        purged: usize,
    },
    Restore {
        restored: usize,
    },
    Update {
        changed: usize,
    },
    Import {
        added: usize,
        skipped_duplicate: usize,
        skipped_tracked: usize,
        truncated: usize,
    },
    Merge {
        moved_sources: usize,
    },
}

impl Plan {
    pub fn dry_run(&self) -> bool {
        match self {
            Plan::AutoArchive(plan) => plan.dry_run,
            Plan::Sync(plan) => plan.dry_run,
            Plan::Delete(plan) => plan.dry_run,
            Plan::Purge(plan) => plan.dry_run,
            Plan::Restore(plan) => plan.dry_run,
            Plan::Update(plan) => plan.dry_run,
            Plan::Import(plan) => plan.dry_run,
            Plan::Merge(plan) => plan.dry_run,
        }
    }
}

/// Number of targets a plan proposes to touch.
pub fn target_count(plan: &Plan) -> usize {
    match plan {
        Plan::AutoArchive(plan) => plan.targets.len(),
        Plan::Sync(plan) => plan.comments.len(),
        Plan::Delete(plan) => plan.total,
        Plan::Purge(plan) => plan.total,
        Plan::Restore(plan) => plan.total,
        Plan::Update(_) => 1,
        Plan::Import(plan) => plan.comments.len(),
        Plan::Merge(plan) => plan.materials.merge_ids.len(),
    }
}

// ---------------------------------------------------------------------- //
// auto_archive
// ---------------------------------------------------------------------- //
/// Build the `auto_archive` plan (read-only).
pub fn auto_archive(store: &Store, project_id: i64, days: u32, dry_run: bool) -> Result<Plan> {
    // Capture "now" a single time; the cutoff derives from it so a dry-run and a
    // real run computed moments apart still agree.
    let now_dt = Utc::now();
    let now = now_dt.to_rfc3339_opts(SecondsFormat::Secs, true);
    let cutoff = (now_dt - Duration::days(days as i64)).to_rfc3339_opts(SecondsFormat::Secs, true);
    let targets = store
        .auto_archive_ids(project_id, &cutoff)?
        .into_iter()
        .map(|(id, title, completed_at)| Target {
            id,
            title,
            completed_at,
        })
        .collect();
    Ok(Plan::AutoArchive(AutoArchive {
        project_id,
        dry_run,
        now,
        cutoff,
        targets,
    }))
}

// ---------------------------------------------------------------------- //
// sync_comments
// ---------------------------------------------------------------------- //
fn plan_action(store: &Store, project_id: i64, file: &str, text: &str) -> Result<CommentAction> {
    Ok(match store.plan_comment(project_id, file, text)? {
        CommentPlan::New => CommentAction::New,
        CommentPlan::Duplicate(id) => CommentAction::Duplicate(id),
        CommentPlan::AlreadyTracked => CommentAction::AlreadyTracked,
    })
}

/// Build the `sync_comments` plan. Runs `git diff` (read-only) and classifies
/// comments; sets nothing. `git diff` failures propagate (`Err`) rather than
/// yielding an empty plan.
#[allow(clippy::too_many_arguments)]
pub fn sync(
    store: &Store,
    project_id: i64,
    root: &Path,
    config: &Config,
    from: &str,
    dry_run: bool,
    paths: Option<&[String]>,
    full: bool,
) -> Result<Plan> {
    let kinds = crate::ops::effective_kinds(config);
    let mut renames: Vec<(String, String)> = Vec::new();
    let mut comments: Vec<PlannedComment> = Vec::new();
    let mut missing: Vec<(String, String)> = Vec::new();
    let mut seen: Vec<(String, String)> = Vec::new();
    let mut truncated = 0usize;
    let mut new_budget = config.sync_max_new;

    let path_ok = |file: &str| {
        paths
            .map(|prefixes| {
                prefixes
                    .iter()
                    .any(|p| file.starts_with(p.trim_end_matches('/')))
            })
            .unwrap_or(true)
    };

    if full {
        let found = comments::scan(
            &[".".to_string()],
            &kinds,
            &config.ignore_dirs,
            root,
            100_000,
        )?;
        for comment in &found {
            let hash = comment_hash(&comment.path, &comment.text);
            seen.push((comment.path.clone(), hash.clone()));
            let action = plan_action(store, project_id, &comment.path, &comment.text)?;
            if matches!(action, CommentAction::New) && new_budget == 0 {
                truncated += 1;
                continue;
            }
            if matches!(action, CommentAction::New) {
                new_budget -= 1;
            }
            comments.push(PlannedComment {
                action,
                path: comment.path.clone(),
                line: comment.line as i64,
                kind: comment.kind.clone(),
                hash,
                text: comment.text.clone(),
            });
        }
    } else {
        let diff = git::run_git_diff(root, from)?;
        let pattern = comments::build_pattern(&kinds)?;
        let parsed = git::parse_unified_diff(&diff, &pattern, &kinds, root);
        renames = parsed.renames.clone();
        for comment in parsed.added.iter().filter(|c| path_ok(&c.file)) {
            let action = plan_action(store, project_id, &comment.file, &comment.text)?;
            if matches!(action, CommentAction::New) && new_budget == 0 {
                truncated += 1;
                continue;
            }
            if matches!(action, CommentAction::New) {
                new_budget -= 1;
            }
            let hash = comment_hash(&comment.file, &comment.text);
            comments.push(PlannedComment {
                action,
                path: comment.file.clone(),
                line: comment.line,
                kind: comment.kind.clone(),
                hash,
                text: comment.text.clone(),
            });
        }
        // `removed` is never capped.
        for comment in parsed.removed.iter().filter(|c| path_ok(&c.file)) {
            let hash = comment_hash(&comment.file, &comment.text);
            if store.source_exists(project_id, &comment.file, &hash)? {
                missing.push((comment.file.clone(), hash));
            }
        }
    }

    let stale = store.stale_plan(project_id, root, &kinds, config.stale_days)?;
    let mut cleared = stale.cleared;
    // A re-seen comment (AlreadyTracked) is also a revival.
    for comment in &comments {
        if matches!(comment.action, CommentAction::AlreadyTracked) {
            cleared.push((comment.path.clone(), comment.hash.clone()));
        }
    }
    cleared.sort();
    cleared.dedup();

    Ok(Plan::Sync(Sync {
        project_id,
        dry_run,
        root: root.to_path_buf(),
        from: from.to_string(),
        paths: paths.map(|v| v.to_vec()),
        full,
        renames,
        comments,
        missing,
        cleared,
        stale: stale
            .stale
            .into_iter()
            .map(|(id, title)| Target {
                id,
                title,
                completed_at: None,
            })
            .collect(),
        truncated,
        seen,
        stale_days: config.stale_days,
    }))
}

// ---------------------------------------------------------------------- //
// delete / purge
// ---------------------------------------------------------------------- //
/// Plan for `delete_task` (soft delete).
#[derive(Debug)]
pub struct Delete {
    pub project_id: i64,
    pub dry_run: bool,
    pub with_subtasks: bool,
    pub targets: Vec<Target>,
    /// Ids that were already deleted (idempotent success).
    pub already_deleted: Vec<String>,
    /// Descendants that would also be soft-deleted.
    pub descendants: Vec<Target>,
    /// Rows commit will actually soft-delete (targets + live descendants).
    pub total: usize,
}

/// Plan for `purge` (hard delete).
#[derive(Debug)]
pub struct Purge {
    pub project_id: i64,
    pub dry_run: bool,
    pub force: bool,
    pub targets: Vec<Target>,
    pub counts: crate::store::PurgeCounts,
    /// Other tasks that would be unblocked.
    pub unblocks: Vec<Target>,
    /// Rows commit will actually delete (targets + all descendants).
    pub total: usize,
}

/// Build the `delete_task` (soft delete) plan.
pub fn delete(
    store: &Store,
    project_id: i64,
    ids: &[String],
    with_subtasks: bool,
    dry_run: bool,
) -> Result<Plan> {
    let mut targets = Vec::new();
    let mut already_deleted = Vec::new();
    let mut descendants: Vec<Target> = Vec::new();
    for id in ids {
        if let Some((title, deleted_at)) = store.task_brief(project_id, id)? {
            if deleted_at.is_some() {
                already_deleted.push(id.clone());
            } else {
                if with_subtasks {
                    descendants.extend(
                        store
                            .descendants_of(project_id, id)?
                            .into_iter()
                            .filter(|d| d.deleted_at.is_none())
                            .map(|d| Target {
                                id: d.id,
                                title: d.title,
                                completed_at: None,
                            }),
                    );
                }
                targets.push(Target {
                    id: id.clone(),
                    title,
                    completed_at: None,
                });
            }
        }
    }
    // Exactly the rows `soft_delete_task` will touch: live targets + live
    // descendants (deduplicated).
    let mut all: Vec<String> = targets.iter().map(|t| t.id.clone()).collect();
    all.extend(descendants.iter().map(|d| d.id.clone()));
    all.sort();
    all.dedup();
    let total = store.count_live(project_id, &all)?;
    Ok(Plan::Delete(Delete {
        project_id,
        dry_run,
        with_subtasks,
        targets,
        already_deleted,
        descendants,
        total,
    }))
}

/// Build the `purge` (hard delete) plan.
///
/// Validation order is fixed: `deleted_at` presence → `force` → counts.
pub fn purge(
    store: &Store,
    project_id: i64,
    ids: &[String],
    force: bool,
    dry_run: bool,
) -> Result<Plan> {
    let mut targets = Vec::new();
    for id in ids {
        if let Some((title, deleted_at)) = store.task_brief(project_id, id)? {
            if deleted_at.is_none() && !force {
                bail!("error: #{id} is not deleted; delete it first, or pass force=true");
            }
            targets.push(Target {
                id: id.clone(),
                title,
                completed_at: None,
            });
        }
    }
    let target_ids: Vec<String> = targets.iter().map(|t| t.id.clone()).collect();
    let counts = store.purge_counts(project_id, &target_ids)?;
    let unblocks = store
        .task_unblocks(project_id, &target_ids)?
        .into_iter()
        .map(|(id, title)| Target {
            id,
            title,
            completed_at: None,
        })
        .collect();
    let total = targets.len() + counts.subtasks;
    Ok(Plan::Purge(Purge {
        project_id,
        dry_run,
        force,
        targets,
        counts,
        unblocks,
        total,
    }))
}

// ---------------------------------------------------------------------- //
// restore / update
// ---------------------------------------------------------------------- //
/// One task to restore, with the state it is coming from.
#[derive(Debug)]
pub struct RestoreTarget {
    pub id: String,
    pub title: String,
    pub from: String,
    pub archived_reason: Option<String>,
}

/// Plan for `restore_task`.
#[derive(Debug)]
pub struct Restore {
    pub project_id: i64,
    pub dry_run: bool,
    pub with_subtasks: bool,
    pub targets: Vec<RestoreTarget>,
    pub descendants: Vec<Target>,
    /// Ids that were neither deleted nor archived (no-op success).
    pub already_active: Vec<String>,
    /// Rows commit will actually restore (targets + restorable descendants).
    pub total: usize,
}

/// One changed field, for the dry-run diff.
#[derive(Debug, Clone)]
pub struct FieldChange {
    pub field: String,
    pub old: Option<String>,
    pub new: Option<String>,
}

/// Requested field changes for `update_task`.
#[derive(Debug, Default, Clone)]
pub struct UpdateRequest {
    pub title: Option<String>,
    pub description: Option<String>,
    pub status: Option<String>,
    pub priority: Option<String>,
    pub due: Option<String>,
    pub assignee: Option<String>,
    pub add_tags: Vec<String>,
    pub remove_tags: Vec<String>,
    pub set_tags: Option<Vec<String>>,
    pub blockers_add: Vec<String>,
    pub blockers_remove: Vec<String>,
    pub expected_version: Option<i64>,
    /// Allow starting a blocked task (same guard as `start_task`).
    pub force: bool,
}

/// Plan for `update_task`.
#[derive(Debug)]
pub struct Update {
    pub project_id: i64,
    pub dry_run: bool,
    pub task_id: String,
    pub request: UpdateRequest,
    /// Only the fields that actually change.
    pub changes: Vec<FieldChange>,
}

/// Build the `restore_task` plan.
pub fn restore(
    store: &Store,
    project_id: i64,
    ids: &[String],
    with_subtasks: bool,
    dry_run: bool,
) -> Result<Plan> {
    let mut targets = Vec::new();
    let mut descendants = Vec::new();
    let mut already_active = Vec::new();
    for id in ids {
        if let Some((title, status, deleted_at, archived_reason)) = store.task_state(project_id, id)?
        {
            let is_deleted = deleted_at.is_some();
            let is_archived = status == "archived";
            if !is_deleted && !is_archived {
                already_active.push(id.clone());
                continue;
            }
            if with_subtasks {
                descendants.extend(
                    store
                        .descendants_of(project_id, id)?
                        .into_iter()
                        .filter(|d| d.deleted_at.is_some() || d.status == "archived")
                        .map(|d| Target {
                            id: d.id,
                            title: d.title,
                            completed_at: None,
                        }),
                );
            }
            let from = match (is_deleted, is_archived) {
                (true, true) => "deleted+archived",
                (true, false) => "deleted",
                (false, true) => "archived",
                (false, false) => "active",
            };
            targets.push(RestoreTarget {
                id: id.clone(),
                title,
                from: from.to_string(),
                archived_reason,
            });
        }
    }
    // Exactly the rows `restore_task` will touch: restorable targets +
    // restorable descendants (deduplicated).
    let mut all: Vec<String> = targets.iter().map(|t| t.id.clone()).collect();
    all.extend(descendants.iter().map(|d| d.id.clone()));
    all.sort();
    all.dedup();
    let total = store.count_restorable(project_id, &all)?;
    Ok(Plan::Restore(Restore {
        project_id,
        dry_run,
        with_subtasks,
        targets,
        descendants,
        already_active,
        total,
    }))
}

/// Build the `update_task` plan. Validation happens here (status/priority enums,
/// expected version), so a dry run fails for the same reasons a real run would.
pub fn update(
    store: &Store,
    project_id: i64,
    task_id: &str,
    request: UpdateRequest,
    dry_run: bool,
) -> Result<Plan> {
    let current = store
        .get_task(project_id, task_id)?
        .ok_or_else(|| anyhow!("error: task #{task_id} not found"))?;
    if let Some(expected) = request.expected_version {
        if expected != current.version {
            bail!(
                "conflict: task #{task_id} was modified concurrently. Re-read it and retry with expected_version={}",
                current.version
            );
        }
    }
    if let Some(status) = &request.status {
        Status::parse(status).map_err(|e| anyhow!("error: {e}"))?;
    }
    if let Some(priority) = &request.priority {
        Priority::parse(priority).map_err(|e| anyhow!("error: {e}"))?;
    }
    if is_starting(&request) && !request.force {
        if let Some(message) = blocked_message(store, project_id, task_id)? {
            bail!("{message}");
        }
    }

    let mut changes = Vec::new();
    {
        let mut diff = |field: &str, old: &Option<String>, new: &Option<String>| {
            if new.is_some() && new != old {
                changes.push(FieldChange {
                    field: field.to_string(),
                    old: old.clone(),
                    new: new.clone(),
                });
            }
        };
        diff("title", &Some(current.title.clone()), &request.title);
        diff("description", &current.description, &request.description);
        diff("status", &Some(current.status.clone()), &request.status);
        diff("priority", &Some(current.priority.clone()), &request.priority);
        diff("due", &current.due, &request.due);
        diff("assignee", &current.assignee, &request.assignee);
    }

    // Drop scalar fields whose requested value already matches the stored one,
    // so the commit's UPDATE only mentions genuinely changed columns.
    let mut effective = request;
    if effective.title.as_deref() == Some(current.title.as_str()) {
        effective.title = None;
    }
    if effective.description == current.description {
        effective.description = None;
    }
    if effective.status.as_deref() == Some(current.status.as_str()) {
        effective.status = None;
    }
    if effective.priority.as_deref() == Some(current.priority.as_str()) {
        effective.priority = None;
    }
    if effective.due == current.due {
        effective.due = None;
    }
    if effective.assignee == current.assignee {
        effective.assignee = None;
    }

    Ok(Plan::Update(Update {
        project_id,
        dry_run,
        task_id: task_id.to_string(),
        request: effective,
        changes,
    }))
}

// ---------------------------------------------------------------------- //
// import_comments
// ---------------------------------------------------------------------- //
/// Plan for `import_comments`.
#[derive(Debug)]
pub struct Import {
    pub project_id: i64,
    pub dry_run: bool,
    pub force: bool,
    pub comments: Vec<PlannedComment>,
    pub truncated: usize,
}

/// Build the `import_comments` plan (read-only scan + classification).
pub fn import(
    store: &Store,
    project_id: i64,
    root: &Path,
    config: &Config,
    paths: Option<&[String]>,
    force: bool,
    dry_run: bool,
) -> Result<Plan> {
    let kinds = crate::ops::effective_kinds(config);
    let targets = paths
        .map(|p| p.to_vec())
        .unwrap_or_else(|| vec![".".to_string()]);
    let found = comments::scan(&targets, &kinds, &config.ignore_dirs, root, 100_000)?;
    let mut comments = Vec::new();
    let mut truncated = 0usize;
    let mut new_budget = config.sync_max_new;
    for comment in &found {
        let action = plan_action(store, project_id, &comment.path, &comment.text)?;
        if matches!(action, CommentAction::New) {
            if new_budget == 0 {
                truncated += 1;
                continue;
            }
            new_budget -= 1;
        }
        let hash = comment_hash(&comment.path, &comment.text);
        comments.push(PlannedComment {
            action,
            path: comment.path.clone(),
            line: comment.line as i64,
            kind: comment.kind.clone(),
            hash,
            text: comment.text.clone(),
        });
    }
    Ok(Plan::Import(Import {
        project_id,
        dry_run,
        force,
        comments,
        truncated,
    }))
}

// ---------------------------------------------------------------------- //
// merge_tasks
// ---------------------------------------------------------------------- //
/// Plan for `merge_tasks`.
#[derive(Debug)]
pub struct Merge {
    pub dry_run: bool,
    pub materials: MergeMaterials,
}

/// Build the `merge_tasks` plan (read-only capture of all materials).
#[allow(clippy::too_many_arguments)]
pub fn merge(
    store: &Store,
    project_id: i64,
    keep_id: &str,
    merge_ids: &[String],
    due_policy: DuePolicy,
    priority_policy: PriorityPolicy,
    dry_run: bool,
) -> Result<Plan> {
    let materials =
        store.merge_materials(project_id, keep_id, merge_ids, due_policy, priority_policy)?;
    Ok(Plan::Merge(Merge { dry_run, materials }))
}

// ---------------------------------------------------------------------- //
// render / summary / commit
// ---------------------------------------------------------------------- ///// Render a plan as text. Pure: no I/O beyond its own fields.
pub fn render(plan: &Plan) -> String {
    match plan {
        Plan::AutoArchive(plan) => {
            let mut out = String::new();
            if plan.dry_run {
                out.push_str("dry-run\n");
            }
            out.push_str(&format!("auto_archive: {} task(s)\n", plan.targets.len()));
            for target in &plan.targets {
                out.push_str(&format!("- #{} {}", target.id, target.title));
                if let Some(completed) = &target.completed_at {
                    out.push_str(&format!(" (done: {completed})"));
                }
                out.push('\n');
            }
            out.trim_end().to_string()
        }
        Plan::Sync(plan) => {
            let mut out = String::new();
            if plan.dry_run {
                out.push_str("dry-run\n");
            }
            let counts = sync_counts(plan);
            out.push_str(&format!(
                "sync: added={} skipped_duplicate={} skipped_tracked={} removed={} stale={} truncated={}\n",
                counts.added,
                counts.skipped_duplicate,
                counts.skipped_tracked,
                counts.removed,
                counts.stale,
                counts.truncated
            ));
            for (old, new_path) in &plan.renames {
                out.push_str(&format!("- rename: {old} -> {new_path}\n"));
            }
            for comment in plan.comments.iter().take(RENDER_LIMIT) {
                match &comment.action {
                    CommentAction::New => out.push_str(&format!(
                        "- new {}:{} {} {}\n",
                        comment.path, comment.line, comment.kind, comment.text
                    )),
                    CommentAction::Duplicate(id) => {
                        out.push_str(&format!("- duplicate of #{id} {}:{}\n", comment.path, comment.line))
                    }
                    CommentAction::AlreadyTracked => {
                        out.push_str(&format!("- tracked {}:{}\n", comment.path, comment.line))
                    }
                }
            }
            if plan.comments.len() > RENDER_LIMIT {
                out.push_str(&format!("... and {} more\n", plan.comments.len() - RENDER_LIMIT));
            }
            for (file, _hash) in &plan.missing {
                out.push_str(&format!("- removed {file}\n"));
            }
            for target in &plan.stale {
                out.push_str(&format!("- stale #{} {}\n", target.id, target.title));
            }
            out.trim_end().to_string()
        }
        Plan::Delete(plan) => {
            let mut out = String::new();
            if plan.dry_run {
                out.push_str("dry-run\n");
            }
            out.push_str(&format!(
                "delete_task: {} to delete, {} already deleted; restore_task to undo\n",
                plan.total,
                plan.already_deleted.len()
            ));
            for target in &plan.targets {
                out.push_str(&format!("- #{} {}\n", target.id, target.title));
            }
            for descendant in &plan.descendants {
                out.push_str(&format!(
                    "- descendant: #{} {}\n",
                    descendant.id, descendant.title
                ));
            }
            for id in &plan.already_deleted {
                out.push_str(&format!("- already deleted: #{id}\n"));
            }
            out.trim_end().to_string()
        }
        Plan::Purge(plan) => {
            let mut out = String::new();
            if plan.dry_run {
                out.push_str("dry-run\n");
            }
            out.push_str(&format!(
                "purge: {} task(s) (irreversible)\n",
                plan.total
            ));
            for target in &plan.targets {
                out.push_str(&format!("- #{} {}\n", target.id, target.title));
            }
            let counts = plan.counts;
            out.push_str(&format!(
                "cascade: task_sources={} task_aliases={} task_blockers={} notes={} subtasks={}\n",
                counts.sources, counts.aliases, counts.blockers, counts.notes, counts.subtasks
            ));
            out.push_str(&format!(
                "aliases lost: {} (duplicate guard forgets these titles)\n",
                counts.aliases
            ));
            if !plan.unblocks.is_empty() {
                let ids = plan
                    .unblocks
                    .iter()
                    .map(|t| format!("#{}", t.id))
                    .collect::<Vec<_>>()
                    .join(" ");
                out.push_str(&format!(
                    "unblocks {} task(s): {ids}\n",
                    plan.unblocks.len()
                ));
            }
            out.trim_end().to_string()
        }
        Plan::Restore(plan) => {
            let mut out = String::new();
            if plan.dry_run {
                out.push_str("dry-run\n");
            }
            out.push_str(&format!(
                "restore_task: {} to restore, {} already active\n",
                plan.total,
                plan.already_active.len()
            ));
            for target in &plan.targets {
                out.push_str(&format!(
                    "- #{} {}: {} -> todo\n",
                    target.id, target.title, target.from
                ));
                if let Some(reason) = &target.archived_reason {
                    out.push_str(&format!("  archived_reason: {reason} -> (clear)\n"));
                }
            }
            for descendant in &plan.descendants {
                out.push_str(&format!(
                    "- descendant: #{} {}\n",
                    descendant.id, descendant.title
                ));
            }
            for id in &plan.already_active {
                out.push_str(&format!("- already active: #{id}\n"));
            }
            out.trim_end().to_string()
        }
        Plan::Update(plan) => {
            let mut out = String::new();
            if plan.dry_run {
                out.push_str("dry-run\n");
            }
            out.push_str(&format!(
                "update_task #{}: {} change(s)\n",
                plan.task_id,
                plan.changes.len()
            ));
            if plan.changes.is_empty() {
                out.push_str("- (no changes)\n");
            }
            for change in &plan.changes {
                out.push_str(&format!(
                    "- {}: {} -> {}\n",
                    change.field,
                    change.old.clone().unwrap_or_default(),
                    change.new.clone().unwrap_or_default()
                ));
            }
            let request = &plan.request;
            if !request.add_tags.is_empty() {
                out.push_str(&format!("- tags add: {}\n", request.add_tags.join(",")));
            }
            if !request.remove_tags.is_empty() {
                out.push_str(&format!("- tags remove: {}\n", request.remove_tags.join(",")));
            }
            if !request.blockers_add.is_empty() {
                out.push_str(&format!("- blockers add: {}\n", hash_ids(&request.blockers_add)));
            }
            if !request.blockers_remove.is_empty() {
                out.push_str(&format!(
                    "- blockers remove: {}\n",
                    hash_ids(&request.blockers_remove)
                ));
            }
            out.trim_end().to_string()
        }
        Plan::Import(plan) => {
            let mut out = String::new();
            if plan.dry_run {
                out.push_str("dry-run\n");
            }
            let (mut new, mut duplicate, mut tracked) = (0usize, 0usize, 0usize);
            for comment in &plan.comments {
                match comment.action {
                    CommentAction::New => new += 1,
                    CommentAction::Duplicate(_) => duplicate += 1,
                    CommentAction::AlreadyTracked => tracked += 1,
                }
            }
            out.push_str(&format!(
                "import_comments: new={new} duplicate={duplicate} already_tracked={tracked} truncated={}\n",
                plan.truncated
            ));
            for comment in plan.comments.iter().take(RENDER_LIMIT) {
                match &comment.action {
                    CommentAction::New => out.push_str(&format!(
                        "- new {}:{} {} {}\n",
                        comment.path, comment.line, comment.kind, comment.text
                    )),
                    CommentAction::Duplicate(id) => out.push_str(&format!(
                        "- duplicate of #{id} {}:{}\n",
                        comment.path, comment.line
                    )),
                    CommentAction::AlreadyTracked => {
                        out.push_str(&format!("- tracked {}:{}\n", comment.path, comment.line))
                    }
                }
            }
            if plan.comments.len() > RENDER_LIMIT {
                out.push_str(&format!("... and {} more\n", plan.comments.len() - RENDER_LIMIT));
            }
            out.trim_end().to_string()
        }
        Plan::Merge(plan) => {
            let materials = &plan.materials;
            let mut out = String::new();
            if plan.dry_run {
                out.push_str("dry-run\n");
            }
            out.push_str(&format!(
                "merge_tasks: {} task(s) -> #{} {}\n",
                materials.merge_ids.len(),
                materials.keep_id,
                materials.keep_title
            ));
            out.push_str(&format!("- sources: {}\n", materials.sources.len()));
            out.push_str(&format!("- notes: {}\n", materials.notes_count));
            out.push_str(&format!("- children: {} (reparent)\n", materials.children.len()));
            if !materials.tags_add.is_empty() {
                out.push_str(&format!(
                    "- tags {}\n",
                    materials
                        .tags_add
                        .iter()
                        .map(|t| format!("+{t}"))
                        .collect::<Vec<_>>()
                        .join(" ")
                ));
            }
            if let Some(due) = &materials.due_result {
                match &materials.due_from {
                    Some(from) => out.push_str(&format!("- due: {due} (from #{from})\n")),
                    None => out.push_str(&format!("- due: {due}\n")),
                }
            }
            out.push_str(&format!("- priority: {}\n", materials.priority_result));
            for (id, status) in &materials.from_status {
                out.push_str(&format!("- from: #{id} status={status}\n"));
            }
            for (child, title, _sort) in &materials.children {
                out.push_str(&format!("- child: #{child} {title}\n"));
            }
            for (file, line, _kind, _hash) in materials.sources.iter().take(RENDER_LIMIT) {
                match line {
                    Some(number) => out.push_str(&format!("- source {file}:{number}\n")),
                    None => out.push_str(&format!("- source {file}\n")),
                }
            }
            if materials.sources.len() > RENDER_LIMIT {
                out.push_str(&format!(
                    "... and {} more\n",
                    materials.sources.len() - RENDER_LIMIT
                ));
            }
            for id in &materials.merge_ids {
                out.push_str(&format!("- unmerge #{id} to undo\n"));
            }
            out.trim_end().to_string()
        }
    }
}

fn hash_ids(ids: &[String]) -> String {
    ids.iter()
        .map(|id| format!("#{id}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_starting(request: &UpdateRequest) -> bool {
    request
        .status
        .as_deref()
        .and_then(|s| Status::parse(s).ok())
        == Some(Status::InProgress)
}

fn blocked_message(store: &Store, project_id: i64, task_id: &str) -> Result<Option<String>> {
    let blockers = store.unresolved_blockers(project_id, task_id)?;
    if blockers.is_empty() {
        Ok(None)
    } else {
        Ok(Some(format!(
            "blocked by {} (use force=true to override)",
            hash_ids(&blockers)
        )))
    }
}

/// Comment listing is capped in the dry-run output.
const RENDER_LIMIT: usize = 50;

/// Unified counts, shared by dry-run rendering and the commit summary.
#[derive(Debug, Default)]
pub struct SyncCounts {
    pub added: usize,
    pub skipped_duplicate: usize,
    pub skipped_tracked: usize,
    pub removed: usize,
    pub stale: usize,
    pub truncated: usize,
}

fn sync_counts(plan: &Sync) -> SyncCounts {
    let mut counts = SyncCounts::default();
    for comment in &plan.comments {
        match comment.action {
            CommentAction::New => counts.added += 1,
            CommentAction::Duplicate(_) => counts.skipped_duplicate += 1,
            CommentAction::AlreadyTracked => counts.skipped_tracked += 1,
        }
    }
    counts.removed = plan.missing.len();
    counts.stale = plan.stale.len();
    counts.truncated = plan.truncated;
    counts
}

/// Render the summary of a committed plan (real counts).
pub fn summary(plan: &Plan, outcome: &CommitOutcome) -> String {
    match (plan, outcome) {
        (Plan::AutoArchive(_), CommitOutcome::AutoArchive { archived }) => {
            format!("auto_archive: {archived} task(s)")
        }
        (
            Plan::Sync(_),
            CommitOutcome::Sync {
                added,
                skipped_duplicate,
                skipped_tracked,
                removed,
                stale,
                truncated,
            },
        ) => format!(
            "sync: added={added} skipped_duplicate={skipped_duplicate} skipped_tracked={skipped_tracked} removed={removed} stale={stale} truncated={truncated}"
        ),
        (Plan::Delete(_), CommitOutcome::Delete { deleted, already }) => {
            format!("delete_task: {deleted} task(s) ({already} already deleted)")
        }
        (Plan::Purge(_), CommitOutcome::Purge { purged }) => format!("purge: {purged} task(s)"),
        (Plan::Restore(_), CommitOutcome::Restore { restored }) => {
            format!("restore_task: {restored} task(s)")
        }
        (Plan::Update(plan), CommitOutcome::Update { changed }) => {
            format!("update_task #{}: {changed} field(s) changed", plan.task_id)
        }
        (
            Plan::Import(_),
            CommitOutcome::Import {
                added,
                skipped_duplicate,
                skipped_tracked,
                truncated,
            },
        ) => format!(
            "import_comments: added={added} skipped_duplicate={skipped_duplicate} skipped_tracked={skipped_tracked} truncated={truncated}"
        ),
        (Plan::Merge(plan), CommitOutcome::Merge { moved_sources }) => format!(
            "merge_tasks: merged {} into #{} (sources moved={moved_sources})",
            plan.materials.merge_ids.len(),
            plan.materials.keep_id
        ),
        _ => String::new(),
    }
}

/// Apply a plan. A dry-run plan commits nothing. Returns the real counts.
pub fn commit(store: &Store, plan: &Plan) -> Result<CommitOutcome> {
    if plan.dry_run() {
        return Ok(CommitOutcome::None);
    }
    match plan {
        Plan::AutoArchive(plan) => {
            let ids: Vec<String> = plan.targets.iter().map(|t| t.id.clone()).collect();
            let archived = store.archive_tasks(plan.project_id, &ids)?;
            Ok(CommitOutcome::AutoArchive { archived })
        }
        Plan::Sync(plan) => {
            if plan.full {
                let seen: HashSet<(String, String)> = plan.seen.iter().cloned().collect();
                store.reconcile_sources(plan.project_id, &seen, true, plan.paths.as_deref())?;
            } else {
                for (old, new) in &plan.renames {
                    store.rename_source_file(plan.project_id, old, new)?;
                }
            }

            let (mut added, mut skipped_duplicate, mut skipped_tracked) = (0usize, 0usize, 0usize);
            for comment in &plan.comments {
                match &comment.action {
                    CommentAction::New => {
                        store.add_comment_task(
                            plan.project_id,
                            &comment.path,
                            comment.line,
                            &comment.kind,
                            &comment.text,
                        )?;
                        added += 1;
                    }
                    CommentAction::AlreadyTracked => {
                        if !plan.full {
                            store.refresh_source(
                                plan.project_id,
                                &comment.path,
                                &comment.hash,
                                comment.line,
                            )?;
                        }
                        skipped_tracked += 1;
                    }
                    CommentAction::Duplicate(_) => skipped_duplicate += 1,
                }
            }
            for (file, hash) in &plan.missing {
                store.mark_source_missing(plan.project_id, file, hash)?;
            }
            // Clearing revived sources happens here, once (inside `apply_stale`).
            let stale_ids: Vec<String> = plan.stale.iter().map(|t| t.id.clone()).collect();
            let stale = store.apply_stale(plan.project_id, &stale_ids, &plan.cleared)?;

            let has_change = added > 0
                || skipped_tracked > 0
                || !plan.missing.is_empty()
                || stale > 0
                || !plan.renames.is_empty();
            if has_change {
                store.log_event(
                    plan.project_id,
                    None,
                    "sync",
                    Some(&format!(
                        "added={added} removed={} skipped_duplicate={skipped_duplicate} skipped_tracked={skipped_tracked} stale={stale} from={} paths={}",
                        plan.missing.len(),
                        plan.from,
                        plan.paths.as_ref().map(|v| v.join(",")).unwrap_or_default()
                    )),
                )?;
            }

            Ok(CommitOutcome::Sync {
                added,
                skipped_duplicate,
                skipped_tracked,
                removed: plan.missing.len(),
                stale,
                truncated: plan.truncated,
            })
        }
        Plan::Delete(plan) => {
            let mut deleted = 0usize;
            for target in &plan.targets {
                deleted += store.soft_delete_task(plan.project_id, &target.id, plan.with_subtasks)?;
            }
            Ok(CommitOutcome::Delete {
                deleted,
                already: plan.already_deleted.len(),
            })
        }
        Plan::Purge(plan) => {
            let mut purged = 0usize;
            for target in &plan.targets {
                purged += store.purge_task(plan.project_id, &target.id, true)?;
            }
            Ok(CommitOutcome::Purge { purged })
        }
        Plan::Restore(plan) => {
            let mut restored = 0usize;
            for target in &plan.targets {
                restored += store.restore_task(plan.project_id, &target.id, plan.with_subtasks)?;
            }
            Ok(CommitOutcome::Restore { restored })
        }
        Plan::Update(plan) => {
            let request = &plan.request;
            // Re-check the start guard at commit time (the plan's check is advisory).
            if is_starting(request) && !request.force {
                if let Some(message) = blocked_message(store, plan.project_id, &plan.task_id)? {
                    bail!("{message}");
                }
            }
            let update = TaskUpdate {
                title: request.title.clone(),
                description: request.description.clone(),
                status: request.status.clone(),
                priority: request.priority.clone(),
                due: request.due.clone(),
                assignee: request.assignee.clone(),
                add_tags: request.add_tags.clone(),
                remove_tags: request.remove_tags.clone(),
                set_tags: request.set_tags.clone(),
                position: None,
                blockers_add: request.blockers_add.clone(),
                blockers_remove: request.blockers_remove.clone(),
            };
            match store.update_task(plan.project_id, &plan.task_id, update, request.expected_version)? {
                crate::store::UpdateOutcome::Updated(_) => {
                    Ok(CommitOutcome::Update { changed: plan.changes.len() })
                }
                crate::store::UpdateOutcome::NotFound => {
                    bail!("error: task #{} not found", plan.task_id)
                }
                crate::store::UpdateOutcome::Conflict { current_version } => bail!(
                    "conflict: task #{} was modified concurrently (current_version={current_version})",
                    plan.task_id
                ),
            }
        }
        Plan::Import(plan) => {
            let (mut added, mut skipped_duplicate, mut skipped_tracked) = (0usize, 0usize, 0usize);
            for comment in &plan.comments {
                match &comment.action {
                    CommentAction::New => {
                        store.add_comment_task(
                            plan.project_id,
                            &comment.path,
                            comment.line,
                            &comment.kind,
                            &comment.text,
                        )?;
                        added += 1;
                    }
                    CommentAction::Duplicate(_) => {
                        if plan.force {
                            store.add_comment_task(
                                plan.project_id,
                                &comment.path,
                                comment.line,
                                &comment.kind,
                                &comment.text,
                            )?;
                            added += 1;
                        } else {
                            skipped_duplicate += 1;
                        }
                    }
                    CommentAction::AlreadyTracked => skipped_tracked += 1,
                }
            }
            if added > 0 {
                store.log_event(
                    plan.project_id,
                    None,
                    "import",
                    Some(&format!("added={added}")),
                )?;
            }
            Ok(CommitOutcome::Import {
                added,
                skipped_duplicate,
                skipped_tracked,
                truncated: plan.truncated,
            })
        }
        Plan::Merge(plan) => {
            let moved_sources = store.merge_apply(&plan.materials)?;
            Ok(CommitOutcome::Merge { moved_sources })
        }
    }
}

/// Resolve the `apply` / `dry_run` pair, keeping `apply` the backwards-compatible
/// default and rejecting a contradiction (`error: conflicting apply/dry_run`).
#[allow(clippy::nonminimal_bool)]
pub fn resolve_dry_run(apply: bool, dry_run: Option<bool>) -> Result<bool, String> {
    match dry_run {
        None => Ok(!apply),
        Some(value) if value == !apply => Ok(value),
        Some(_) => Err("error: conflicting apply/dry_run".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dry_run_defaults_to_not_apply() {
        assert!(resolve_dry_run(false, None).unwrap());
        assert!(!resolve_dry_run(true, None).unwrap());
    }

    #[test]
    fn dry_run_rejects_conflict() {
        assert!(resolve_dry_run(true, Some(true)).is_err());
        assert!(resolve_dry_run(false, Some(false)).is_err());
        assert!(!resolve_dry_run(true, Some(false)).unwrap());
    }

    #[test]
    fn render_prefixes_dry_run() {
        let plan = Plan::AutoArchive(AutoArchive {
            project_id: 1,
            dry_run: true,
            now: "t".into(),
            cutoff: "t".into(),
            targets: vec![Target {
                id: "1".into(),
                title: "x".into(),
                completed_at: Some("2026-11-20T00:00:00Z".into()),
            }],
        });
        let text = render(&plan);
        assert!(text.starts_with("dry-run"));
        assert!(text.contains("- #1 x (done: 2026-11-20T00:00:00Z)"), "{text}");
    }
}
