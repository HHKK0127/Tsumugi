// SPDX-License-Identifier: MIT OR Apache-2.0
//! Apply a [`crate::plan::Plan`] to the store.
//!
//! This lives apart from `plan.rs` on purpose: the planning module stays pure
//! (no writes, no activity logging, no direct clock reads). `commit` is the one
//! place that touches the database, and it is a no-op for a dry-run plan.

use anyhow::Result;

use crate::coded::coded;
use crate::plan::{blocked_message, is_starting, CommentAction, CommitOutcome, Plan};
use crate::store::{Store, TaskUpdate};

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
                // Refresh `last_seen` for every source the walk saw (capped or
                // not); the plan's `missing` list is applied just below.
                store.refresh_seen_sources(plan.project_id, &plan.seen, plan.paths.as_deref())?;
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
                deleted += store.soft_delete_task_with_closure(
                    plan.project_id,
                    &target.id,
                    plan.with_subtasks,
                    &plan.closure,
                )?;
            }
            Ok(CommitOutcome::Delete {
                deleted,
                already: plan.already_deleted.len(),
            })
        }
        Plan::Purge(plan) => {
            let mut purged = 0usize;
            for target in &plan.targets {
                purged += store.purge_task_with_closure(
                    plan.project_id,
                    &target.id,
                    true,
                    &plan.closure,
                )?;
            }
            Ok(CommitOutcome::Purge { purged })
        }
        Plan::Restore(plan) => {
            let mut restored = 0usize;
            for target in &plan.targets {
                restored += store.restore_task_with_closure(
                    plan.project_id,
                    &target.id,
                    plan.with_subtasks,
                    &plan.closure,
                )?;
            }
            Ok(CommitOutcome::Restore { restored })
        }
        Plan::Update(plan) => {
            let request = &plan.request;
            // A request that changes no field and has no blocker/relation/
            // supersede/note side effect must not bump the version (a bare
            // `update_task {task_id}` used to). `note` counts as a side effect,
            // so a note-only update still runs the transaction (and its bump).
            let side_effects = !request.blockers_add.is_empty()
                || !request.blockers_remove.is_empty()
                || !request.relates_add.is_empty()
                || !request.relates_remove.is_empty()
                || request.supersedes.is_some()
                || request.set_tags.is_some()
                || plan.note.is_some();
            if plan.changes.is_empty() && plan.transitions.is_empty() && !side_effects {
                return Ok(CommitOutcome::Update { changed: 0 });
            }
            // Re-check the start guard at commit time (the plan's check is advisory).
            if is_starting(request) && !request.force {
                if let Some(message) = blocked_message(store, plan.project_id, &plan.task_id)? {
                    return Err(coded("NOT_READY", message));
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
                relates_add: request.relates_add.clone(),
                relates_remove: request.relates_remove.clone(),
                supersedes: request.supersedes.clone(),
                defer_until: request.defer_until.clone(),
                parent_id: request.parent_id.clone(),
                note: plan.note.clone(),
            };
            match store.update_task_with_closure(
                plan.project_id,
                &plan.task_id,
                update,
                request.expected_version,
                &plan.closure,
            )? {
                crate::store::UpdateOutcome::Updated(_) => Ok(CommitOutcome::Update {
                    changed: plan.changes.len(),
                }),
                crate::store::UpdateOutcome::NotFound => Err(coded(
                    "NOT_FOUND",
                    format!("task #{} not found", plan.task_id),
                )),
                crate::store::UpdateOutcome::Conflict { current_version } => {
                    let expected = request.expected_version.unwrap_or_default();
                    Err(coded(
                        "VERSION_CONFLICT",
                        format!(
                            "#{} changed: expected version {expected}, found {current_version}",
                            plan.task_id
                        ),
                    ))
                }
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
        // A preview is always a dry run, so the early return above handles it.
        // Kept as an explicit no-op rather than `unreachable!` so a future
        // caller that ignores `dry_run()` still cannot write.
        Plan::Preview(_) => Ok(CommitOutcome::None),
        Plan::Merge(plan) => {
            let moved_sources = store.merge_apply(&plan.materials)?;
            Ok(CommitOutcome::Merge { moved_sources })
        }
    }
}
