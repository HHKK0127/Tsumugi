// SPDX-License-Identifier: MIT OR Apache-2.0
//! Store `mutate` operations (split out of `store.rs`; API unchanged).

use super::*;

impl Store {
    // ---------------------------------------------------------------- //
    // creation
    // ---------------------------------------------------------------- //
    #[allow(clippy::too_many_arguments)]
    pub fn add_task(
        &self,
        project_id: i64,
        title: &str,
        description: Option<&str>,
        status: Option<&str>,
        priority: Option<&str>,
        due: Option<&str>,
        assignee: Option<&str>,
        tags: &[String],
        parent_id: Option<&str>,
        note: Option<&str>,
        source: Option<(&str, i64, &str, &str)>,
    ) -> Result<Task> {
        self.add_task_with_blockers(
            project_id,
            title,
            description,
            status,
            priority,
            due,
            assignee,
            tags,
            parent_id,
            note,
            source,
            &[],
        )
    }

    /// Like `add_task`, but declares initial `blocks` in the same transaction.
    ///
    /// The new task's id is only known after the insert, so a `blocks` entry
    /// that names the task being created is rejected (`cannot block the task
    /// being created`) rather than silently self-blocking.
    #[allow(clippy::too_many_arguments)]
    pub fn add_task_with_blockers(
        &self,
        project_id: i64,
        title: &str,
        description: Option<&str>,
        status: Option<&str>,
        priority: Option<&str>,
        due: Option<&str>,
        assignee: Option<&str>,
        tags: &[String],
        parent_id: Option<&str>,
        note: Option<&str>,
        source: Option<(&str, i64, &str, &str)>,
        blocks: &[String],
    ) -> Result<Task> {
        let title = title.trim();
        if title.is_empty() {
            return Err(anyhow!("title must not be empty"));
        }
        let parsed_status = match status {
            Some(value) => Status::parse(value).map_err(|e| anyhow!(e))?,
            None => Status::Todo,
        };
        let parsed_priority = match priority {
            Some(value) => Priority::parse(value).map_err(|e| anyhow!(e))?,
            None => Priority::Medium,
        };

        let mut guard = self.lock();
        let tx = guard.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(parent) = parent_id {
            ensure_parent_for_new(&tx, project_id, parent)?;
        }

        let task_id = match parent_id {
            Some(parent) => next_child_id(&tx, project_id, parent)?,
            None => next_top_id(&tx, project_id)?,
        };
        let ts = now_iso();
        let position = next_position(&tx, project_id, parent_id)?;
        let completed_at = parsed_status.is_done().then(|| ts.clone());

        tx.execute(
            "INSERT INTO tasks(project_id, id, id_sort, parent_id, title, description, status, priority,
                               due, assignee, position, created_at, updated_at, completed_at,
                               blocked_manual)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            params![
                project_id,
                task_id,
                crate::migrations::id_sort_key(&task_id),
                parent_id,
                title,
                description,
                parsed_status.as_str(),
                parsed_priority.as_str(),
                due,
                assignee,
                position,
                ts,
                ts,
                completed_at,
                i64::from(parsed_status == Status::Blocked),
            ],
        )?;
        write_tags(&tx, project_id, &task_id, tags)?;
        insert_alias(&tx, project_id, &task_id, title)?;
        if let Some(body) = note {
            tx.execute(
                "INSERT INTO notes(project_id, task_id, body, created_at) VALUES(?1, ?2, ?3, ?4)",
                params![project_id, task_id, body, ts],
            )?;
        }
        if let Some((path, line, kind, raw_text)) = source {
            let hash = comment_hash(path, raw_text);
            tx.execute(
                "INSERT OR IGNORE INTO task_sources
                     (project_id, task_id, file, line, kind, hash, last_seen)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![project_id, task_id, path, line, kind, hash, ts],
            )?;
        }
        for blocker in blocks {
            let blocker = clean_ref(blocker);
            if blocker == task_id {
                return Err(coded("VALIDATION", "cannot block the task being created"));
            }
            add_blocker(&tx, project_id, &task_id, &blocker)?;
            log_relation(&tx, project_id, &task_id, "blockers_add", &blocker)?;
        }
        // A new task may already be blocked by a blocker or by an ancestor's
        // manual block; evaluate it once (it has no descendants yet).
        let outcome = recompute_seeds(
            &tx,
            project_id,
            std::slice::from_ref(&task_id),
            self.logging_on(),
            &ts,
        )?;
        self.note_recompute(&outcome);
        self.log(
            &tx,
            project_id,
            Some(&task_id),
            "add",
            None,
            None,
            Some(title),
        )?;
        touch_project(&tx, project_id, &ts)?;
        tx.commit()?;
        drop(guard);

        self.get_task(project_id, &task_id)?
            .ok_or_else(|| anyhow!("task vanished after insert"))
    }

    // ---------------------------------------------------------------- //
    // mutations
    // ---------------------------------------------------------------- //
    /// Apply *update* to a task.
    ///
    /// When `expected_version` is `Some`, the write only succeeds if the task's
    /// current version matches; otherwise [`UpdateOutcome::Conflict`] is
    /// returned so the caller can re-read and retry.
    pub fn update_task(
        &self,
        project_id: i64,
        task_id: &str,
        update: TaskUpdate,
        expected_version: Option<i64>,
    ) -> Result<UpdateOutcome> {
        self.update_task_inner(project_id, task_id, update, expected_version, None)
    }

    /// Plan-driven update: apply the closure resolved at plan time.
    pub(crate) fn update_task_with_closure(
        &self,
        project_id: i64,
        task_id: &str,
        update: TaskUpdate,
        expected_version: Option<i64>,
        closure: &crate::closure::Closure,
    ) -> Result<UpdateOutcome> {
        self.update_task_inner(project_id, task_id, update, expected_version, Some(closure))
    }

    pub(super) fn update_task_inner(
        &self,
        project_id: i64,
        task_id: &str,
        update: TaskUpdate,
        expected_version: Option<i64>,
        closure: Option<&crate::closure::Closure>,
    ) -> Result<UpdateOutcome> {
        let mut guard = self.lock();
        let tx = guard.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let current_version: Option<i64> = tx
            .query_row(
                "SELECT version FROM tasks WHERE project_id = ?1 AND id = ?2",
                params![project_id, task_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(current_version) = current_version else {
            return Ok(UpdateOutcome::NotFound);
        };
        if let Some(expected) = expected_version {
            if expected != current_version {
                return Ok(UpdateOutcome::Conflict { current_version });
            }
        }

        let ts = now_iso();
        let mut sets: Vec<String> = vec!["updated_at = ?1".into(), "version = version + 1".into()];
        let mut args: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(ts.clone())];

        if let Some(title) = &update.title {
            let title = title.trim();
            if title.is_empty() {
                return Err(anyhow!("title must not be empty"));
            }
            sets.push(format!("title = ?{}", args.len() + 1));
            args.push(Box::new(title.to_string()));
        }
        if let Some(description) = &update.description {
            sets.push(format!("description = ?{}", args.len() + 1));
            args.push(Box::new(opt_text(description)));
        }
        if let Some(priority) = &update.priority {
            let parsed = Priority::parse(priority).map_err(|e| anyhow!(e))?;
            sets.push(format!("priority = ?{}", args.len() + 1));
            args.push(Box::new(parsed.as_str().to_string()));
        }
        if let Some(due) = &update.due {
            sets.push(format!("due = ?{}", args.len() + 1));
            args.push(Box::new(opt_text(due)));
        }
        if let Some(assignee) = &update.assignee {
            sets.push(format!("assignee = ?{}", args.len() + 1));
            args.push(Box::new(opt_text(assignee)));
        }
        if let Some(position) = update.position {
            sets.push(format!("position = ?{}", args.len() + 1));
            args.push(Box::new(position));
        }
        if let Some(defer) = &update.defer_until {
            match defer {
                Some(value) => {
                    let value = crate::models::parse_defer_until(value)
                        .map_err(|e| coded("INVALID_TIMESTAMP", e))?;
                    sets.push(format!("defer_until = ?{}", args.len() + 1));
                    args.push(Box::new(value));
                }
                None => sets.push("defer_until = NULL".into()),
            }
        }
        if let Some(parent) = &update.parent_id {
            match parent {
                Some(value) => {
                    let value = clean_ref(value);
                    ensure_parentable(&tx, project_id, task_id, &value)?;
                    sets.push(format!("parent_id = ?{}", args.len() + 1));
                    args.push(Box::new(value));
                }
                None => sets.push("parent_id = NULL".into()),
            }
        }
        if let Some(status) = &update.status {
            let parsed = Status::parse(status).map_err(|e| anyhow!(e))?;
            sets.push(format!("status = ?{}", args.len() + 1));
            args.push(Box::new(parsed.as_str().to_string()));
            // Record the transition so `show` can report `in_progress_since`.
            self.log(
                &tx,
                project_id,
                Some(task_id),
                "status",
                None,
                None,
                Some(parsed.as_str()),
            )?;
            match parsed {
                Status::Blocked => sets.push("blocked_manual = 1".into()),
                Status::Todo => sets.push("blocked_manual = 0".into()),
                _ => {}
            }
            if parsed.is_done() {
                sets.push(format!(
                    "completed_at = COALESCE(completed_at, ?{})",
                    args.len() + 1
                ));
                args.push(Box::new(ts.clone()));
            } else {
                sets.push("completed_at = NULL".into());
            }
        }

        let set_clause = sets.join(", ");
        let project_idx = args.len() + 1;
        let id_idx = args.len() + 2;
        let version_idx = args.len() + 3;
        args.push(Box::new(project_id));
        args.push(Box::new(task_id.to_string()));
        args.push(Box::new(current_version));
        let param_refs: Vec<&dyn rusqlite::ToSql> = args.iter().map(|b| b.as_ref()).collect();
        tx.execute(
            &format!(
                "UPDATE tasks SET {set_clause} \
                  WHERE project_id = ?{project_idx} AND id = ?{id_idx} AND version = ?{version_idx}"
            ),
            param_refs.as_slice(),
        )?;

        if let Some(set_tags) = &update.set_tags {
            tx.execute(
                "DELETE FROM tags WHERE project_id = ?1 AND task_id = ?2",
                params![project_id, task_id],
            )?;
            write_tags(&tx, project_id, task_id, set_tags)?;
        }
        write_tags(&tx, project_id, task_id, &update.add_tags)?;
        for tag in &update.remove_tags {
            tx.execute(
                "DELETE FROM tags WHERE project_id = ?1 AND task_id = ?2 AND tag = ?3",
                params![project_id, task_id, normalise_tag(tag)],
            )?;
        }
        for blocker in &update.blockers_add {
            let blocker = clean_ref(blocker);
            add_blocker(&tx, project_id, task_id, &blocker)?;
            log_relation(&tx, project_id, task_id, "blockers_add", &blocker)?;
        }
        for blocker in &update.blockers_remove {
            let blocker = clean_ref(blocker);
            tx.execute(
                "DELETE FROM task_blockers
                  WHERE project_id = ?1 AND task_id = ?2 AND blocker_id = ?3",
                params![project_id, task_id, blocker],
            )?;
            log_relation(&tx, project_id, task_id, "blockers_remove", &blocker)?;
        }
        for related in &update.relates_add {
            let related = clean_ref(related);
            add_relation(&tx, project_id, task_id, &related)?;
            log_relation(&tx, project_id, task_id, "relates_add", &related)?;
        }
        for related in &update.relates_remove {
            let related = clean_ref(related);
            remove_relation(&tx, project_id, task_id, &related)?;
            log_relation(&tx, project_id, task_id, "relates_remove", &related)?;
        }
        if let Some(target) = &update.supersedes {
            let target = clean_ref(target);
            let (_warned, inherited) = supersede_task(&tx, project_id, task_id, &target)?;
            log_relation(
                &tx,
                project_id,
                task_id,
                "supersedes",
                &format!("#{target} inherited={inherited}"),
            )?;
        }
        // The note is written in this same transaction: a failure here rolls
        // back the UPDATE too, so "version bumped, note missing" cannot happen.
        if let Some(body) = &update.note {
            let body = body.trim();
            if body.is_empty() {
                return Err(anyhow!("note body must not be empty"));
            }
            tx.execute(
                "INSERT INTO notes(project_id, task_id, body, created_at) VALUES(?1, ?2, ?3, ?4)",
                params![project_id, task_id, body, ts],
            )?;
            self.log(
                &tx,
                project_id,
                Some(task_id),
                "note",
                None,
                None,
                Some(&format!("len={}", body.chars().count())),
            )?;
        }
        // Recompute blocked/todo for the closure of everything this update
        // could affect: the task itself (status or blocker edges) and, when
        // superseding, the archived target (whose dependents the closure finds
        // by walking blocker edges in reverse).
        let mut seeds: Vec<String> = Vec::new();
        if update.status.is_some()
            || !update.blockers_add.is_empty()
            || !update.blockers_remove.is_empty()
            || update.supersedes.is_some()
        {
            seeds.push(task_id.to_string());
        }
        if let Some(target) = &update.supersedes {
            seeds.push(clean_ref(target));
        }
        if !seeds.is_empty() {
            let closure = match closure {
                Some(closure) => closure.clone(),
                None => crate::closure::reverse_closure(&tx, project_id, &seeds)?,
            };
            let outcome =
                recompute_blocked_states(&tx, project_id, &closure, self.logging_on(), &ts)?;
            self.note_recompute(&outcome);
        }
        let mut changed: Vec<&str> = Vec::new();
        if update.title.is_some() {
            changed.push("title");
        }
        if update.description.is_some() {
            changed.push("description");
        }
        if update.priority.is_some() {
            changed.push("priority");
        }
        if update.due.is_some() {
            changed.push("due");
        }
        if update.assignee.is_some() {
            changed.push("assignee");
        }
        if !update.add_tags.is_empty()
            || !update.remove_tags.is_empty()
            || update.set_tags.is_some()
        {
            changed.push("tags");
        }
        if !update.blockers_add.is_empty() || !update.blockers_remove.is_empty() {
            changed.push("blockers");
        }
        if !update.relates_add.is_empty() || !update.relates_remove.is_empty() {
            changed.push("relates");
        }
        if update.supersedes.is_some() {
            changed.push("supersedes");
        }
        // The status change has its own `status` row (logged where the status
        // is applied), so it is not repeated here; skip an empty update row.
        if !changed.is_empty() {
            self.log(
                &tx,
                project_id,
                Some(task_id),
                "update",
                None,
                None,
                Some(&changed.join(",")),
            )?;
        }
        touch_project(&tx, project_id, &ts)?;
        tx.commit()?;
        drop(guard);

        Ok(UpdateOutcome::Updated(
            self.get_task(project_id, task_id)?
                .ok_or_else(|| anyhow!("task vanished after update"))?,
        ))
    }

    /// Mark a task in progress, refusing when it has open blockers (spec 3.5).
    ///
    /// The blocker check and the status update run in the same `IMMEDIATE`
    /// transaction so a concurrent completion cannot slip between them.
    pub fn start_task(
        &self,
        project_id: i64,
        task_id: &str,
        force: bool,
        reason: Option<&str>,
    ) -> Result<StartOutcome> {
        self.start_task_versioned(project_id, task_id, force, reason, None)
    }

    /// [`Store::start_task`] with an optional optimistic lock.
    ///
    /// When `expected_version` is set and the stored `version` differs, nothing
    /// is written and [`StartOutcome::VersionConflict`] is returned. The read
    /// and the write share one `IMMEDIATE` transaction, so the check cannot be
    /// raced by another writer.
    pub fn start_task_versioned(
        &self,
        project_id: i64,
        task_id: &str,
        force: bool,
        reason: Option<&str>,
        expected_version: Option<i64>,
    ) -> Result<StartOutcome> {
        let mut guard = self.lock();
        let tx = guard.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ts = now_iso();
        match start_verdict(
            &tx,
            project_id,
            task_id,
            force,
            reason,
            expected_version,
            &ts,
        )? {
            StartCheck::Ready { why, .. } => {
                if force {
                    let reason = reason
                        .map(str::trim)
                        .filter(|r| !r.is_empty())
                        .ok_or_else(|| anyhow!("force reason vanished after check"))?;
                    // Snapshot the reasons being overridden, then force. A
                    // second force is allowed: it overwrites the reason and
                    // re-snapshots.
                    let why_json = serde_json::to_string(&why)?;
                    tx.execute(
                        "UPDATE tasks SET status = ?1, completed_at = NULL, updated_at = ?2,
                            version = version + 1, forced_at = ?2, forced_reason = ?3, forced_why = ?4
                          WHERE project_id = ?5 AND id = ?6",
                        params![
                            Status::InProgress.as_str(),
                            ts,
                            reason,
                            why_json,
                            project_id,
                            task_id
                        ],
                    )?;
                } else {
                    tx.execute(
                        "UPDATE tasks SET status = ?1, completed_at = NULL, updated_at = ?2,
                            version = version + 1
                          WHERE project_id = ?3 AND id = ?4",
                        params![Status::InProgress.as_str(), ts, project_id, task_id],
                    )?;
                }
            }
            StartCheck::NotFound => return Ok(StartOutcome::NotFound),
            StartCheck::AlreadyInProgress => return Ok(StartOutcome::AlreadyInProgress),
            StartCheck::NotReady { why } => return Ok(StartOutcome::NotReady { why }),
            StartCheck::ForceReasonRequired => return Ok(StartOutcome::ForceReasonRequired),
            StartCheck::ForceOnTerminal { status } => {
                return Ok(StartOutcome::ForceOnTerminal { status })
            }
            StartCheck::VersionConflict { expected, actual } => {
                return Ok(StartOutcome::VersionConflict { expected, actual })
            }
        }
        // Record the transition so `show` can report `in_progress_since`
        // (otherwise a started task leaves no trace of when it started).
        self.log(
            &tx,
            project_id,
            Some(task_id),
            "status",
            None,
            None,
            Some(Status::InProgress.as_str()),
        )?;
        touch_project(&tx, project_id, &ts)?;
        tx.commit()?;
        drop(guard);
        Ok(StartOutcome::Started(
            self.get_task(project_id, task_id)?
                .ok_or_else(|| anyhow!("task vanished after start"))?,
        ))
    }

    /// Read-only verdict for a `start_task` request.
    ///
    /// This is the dry-run path: it never writes, and it is the same check the
    /// write path performs, so the two cannot disagree.
    pub fn check_start(
        &self,
        project_id: i64,
        task_id: &str,
        force: bool,
        reason: Option<&str>,
        expected_version: Option<i64>,
    ) -> Result<StartCheck> {
        let conn = self.lock();
        let ts = now_iso();
        start_verdict(
            &conn,
            project_id,
            task_id,
            force,
            reason,
            expected_version,
            &ts,
        )
    }

    /// Complete *task_id*; return the number of tasks affected.
    ///
    /// `reason` is recorded in the activity log when supplied (see spec 3.9).
    pub fn complete_task(
        &self,
        project_id: i64,
        task_id: &str,
        with_subtasks: bool,
        reason: Option<&str>,
    ) -> Result<usize> {
        self.complete_tasks(project_id, &[task_id.to_string()], with_subtasks, reason)
    }

    /// [`Store::complete_task`] with an optional optimistic lock.
    ///
    /// The existence check, the version check, and the write share one
    /// `IMMEDIATE` transaction. `expected_version = None` still requires the
    /// task to exist (so the CLI can report `NOT_FOUND` instead of "0 tasks").
    pub fn complete_task_versioned(
        &self,
        project_id: i64,
        task_id: &str,
        with_subtasks: bool,
        reason: Option<&str>,
        expected_version: Option<i64>,
    ) -> Result<CompleteOutcome> {
        self.complete_tasks_inner(
            project_id,
            &[task_id.to_string()],
            with_subtasks,
            reason,
            Some((task_id, expected_version)),
        )
    }

    /// Read-only verdict for [`Store::complete_task_versioned`] (the dry run).
    ///
    /// `Completed { affected: 0 }` means "the request would succeed"; the
    /// caller reads the current version separately when it needs to show it.
    pub fn check_complete(
        &self,
        project_id: i64,
        task_id: &str,
        expected_version: Option<i64>,
    ) -> Result<CompleteOutcome> {
        let conn = self.lock();
        let actual: Option<i64> = conn
            .query_row(
                "SELECT version FROM tasks WHERE project_id = ?1 AND id = ?2",
                params![project_id, task_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(actual) = actual else {
            return Ok(CompleteOutcome::NotFound {
                task_id: task_id.to_string(),
            });
        };
        if let Some(expected) = expected_version {
            if expected != actual {
                return Ok(CompleteOutcome::VersionConflict {
                    task_id: task_id.to_string(),
                    expected,
                    actual,
                });
            }
        }
        Ok(CompleteOutcome::Completed { affected: 0 })
    }

    /// Complete every id in a single transaction (all-or-nothing).
    ///
    /// The MCP `complete_task` tool passes all requested ids here, so a failure
    /// partway leaves the database and the activity log untouched. `reason` is
    /// recorded once per top-level id (see spec 3.9).
    pub fn complete_tasks(
        &self,
        project_id: i64,
        task_ids: &[String],
        with_subtasks: bool,
        reason: Option<&str>,
    ) -> Result<usize> {
        match self.complete_tasks_inner(project_id, task_ids, with_subtasks, reason, None)? {
            CompleteOutcome::Completed { affected } => Ok(affected),
            // `checked = None` never produces these variants.
            CompleteOutcome::NotFound { task_id } => {
                bail!("task {task_id:?} not found")
            }
            CompleteOutcome::VersionConflict { task_id, .. } => {
                bail!("task {task_id:?} changed concurrently")
            }
        }
    }

    /// Shared body of [`Store::complete_tasks`] and
    /// [`Store::complete_task_versioned`].
    ///
    /// `checked = Some((id, expected_version))` adds an existence/version gate
    /// on *id* inside the transaction; `None` keeps the legacy behaviour.
    pub(super) fn complete_tasks_inner(
        &self,
        project_id: i64,
        task_ids: &[String],
        with_subtasks: bool,
        reason: Option<&str>,
        checked: Option<(&str, Option<i64>)>,
    ) -> Result<CompleteOutcome> {
        let mut guard = self.lock();
        let tx = guard.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ts = now_iso();
        if let Some((task_id, expected_version)) = checked {
            let actual: Option<i64> = tx
                .query_row(
                    "SELECT version FROM tasks WHERE project_id = ?1 AND id = ?2",
                    params![project_id, task_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(actual) = actual else {
                return Ok(CompleteOutcome::NotFound {
                    task_id: task_id.to_string(),
                });
            };
            if let Some(expected) = expected_version {
                if expected != actual {
                    return Ok(CompleteOutcome::VersionConflict {
                        task_id: task_id.to_string(),
                        expected,
                        actual,
                    });
                }
            }
        }
        let mut affected = 0usize;
        let mut seeds: Vec<String> = Vec::new();
        for task_id in task_ids {
            let mut ids = vec![task_id.clone()];
            if with_subtasks {
                ids.extend(descendant_ids(&tx, project_id, task_id)?);
            }
            for id in &ids {
                affected += tx.execute(
                    "UPDATE tasks SET status = ?1, completed_at = ?2, updated_at = ?2,
                                      version = version + 1,
                                      forced_why = NULL
                      WHERE project_id = ?3 AND id = ?4 AND status NOT IN ('done','archived')",
                    params![Status::Done.as_str(), ts, project_id, id],
                )?;
            }
            let reason = reason.filter(|value| !value.trim().is_empty());
            self.log(
                &tx,
                project_id,
                Some(task_id),
                "complete",
                None,
                None,
                reason,
            )?;
            seeds.extend(ids);
        }
        // The closure walks blocker edges in reverse, so every task that was
        // (transitively) blocked by the completed ones is re-evaluated.
        let outcome = recompute_seeds(&tx, project_id, &seeds, self.logging_on(), &ts)?;
        self.note_recompute(&outcome);
        touch_project(&tx, project_id, &ts)?;
        tx.commit()?;
        Ok(CompleteOutcome::Completed { affected })
    }

    /// Move *task_id* (and optionally its descendants) to an arbitrary status.
    ///
    /// `completed_at` is stamped for `done`/`archived` and cleared otherwise,
    /// which is what makes archive/unarchive round-trip cleanly.
    pub fn set_status(
        &self,
        project_id: i64,
        task_id: &str,
        status: Status,
        with_subtasks: bool,
    ) -> Result<usize> {
        self.set_status_many(project_id, &[task_id.to_string()], status, with_subtasks)
    }

    /// Move every id (and optionally its descendants) to `status` in a single
    /// transaction (all-or-nothing), for the multi-id MCP tools.
    pub fn set_status_many(
        &self,
        project_id: i64,
        task_ids: &[String],
        status: Status,
        with_subtasks: bool,
    ) -> Result<usize> {
        match self.set_status_inner(project_id, task_ids, status, with_subtasks, None, None)? {
            CompleteOutcome::Completed { affected } => Ok(affected),
            // `checked = None` never produces the other variants.
            CompleteOutcome::NotFound { task_id } => bail!("task {task_id:?} not found"),
            CompleteOutcome::VersionConflict { task_id, .. } => {
                bail!("task {task_id:?} changed concurrently")
            }
        }
    }

    /// [`Store::set_status`] with an optimistic lock and an activity `reason`
    /// (the CLI `archive_task` / `unarchive_task`).
    ///
    /// The existence check, the version check, and the write share one
    /// `IMMEDIATE` transaction, so a concurrent write cannot slip between them.
    pub fn set_status_versioned(
        &self,
        project_id: i64,
        task_id: &str,
        status: Status,
        with_subtasks: bool,
        reason: Option<&str>,
        expected_version: Option<i64>,
    ) -> Result<CompleteOutcome> {
        self.set_status_inner(
            project_id,
            &[task_id.to_string()],
            status,
            with_subtasks,
            Some((task_id, expected_version)),
            reason,
        )
    }

    /// Shared body of [`Store::set_status_many`] and
    /// [`Store::set_status_versioned`].
    ///
    /// `checked = Some((id, expected_version))` adds an existence/version gate
    /// on *id* inside the transaction; `None` keeps the legacy behaviour.
    pub(super) fn set_status_inner(
        &self,
        project_id: i64,
        task_ids: &[String],
        status: Status,
        with_subtasks: bool,
        checked: Option<(&str, Option<i64>)>,
        reason: Option<&str>,
    ) -> Result<CompleteOutcome> {
        let mut guard = self.lock();
        let tx = guard.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ts = now_iso();
        if let Some((task_id, expected_version)) = checked {
            let actual: Option<i64> = tx
                .query_row(
                    "SELECT version FROM tasks WHERE project_id = ?1 AND id = ?2",
                    params![project_id, task_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(actual) = actual else {
                return Ok(CompleteOutcome::NotFound {
                    task_id: task_id.to_string(),
                });
            };
            if let Some(expected) = expected_version {
                if expected != actual {
                    return Ok(CompleteOutcome::VersionConflict {
                        task_id: task_id.to_string(),
                        expected,
                        actual,
                    });
                }
            }
        }
        let mut affected = 0usize;
        let mut seeds: Vec<String> = Vec::new();
        for task_id in task_ids {
            let mut ids = vec![task_id.clone()];
            if with_subtasks {
                ids.extend(descendant_ids(&tx, project_id, task_id)?);
            }
            for id in &ids {
                affected += tx.execute(
                    "UPDATE tasks
                        SET status = ?1,
                            updated_at = ?2,
                            version = version + 1,
                            blocked_manual = CASE
                                WHEN ?1 = 'blocked' THEN 1
                                WHEN ?1 = 'todo' THEN 0
                                ELSE blocked_manual
                            END,
                            archived_reason = CASE
                                WHEN ?1 = 'archived' THEN COALESCE(archived_reason, 'manual')
                                ELSE NULL
                            END,
                            superseded_by = CASE
                                WHEN ?1 = 'archived' THEN superseded_by
                                ELSE NULL
                            END,
                            completed_at = CASE
                                WHEN ?1 IN ('done','archived') THEN COALESCE(completed_at, ?2)
                                ELSE NULL
                            END,
                            forced_why = CASE WHEN ?1 IN ('done','archived') THEN NULL ELSE forced_why END
                      WHERE project_id = ?3 AND id = ?4",
                    params![status.as_str(), ts, project_id, id],
                )?;
            }
            self.log(
                &tx,
                project_id,
                Some(task_id),
                "status",
                None,
                None,
                reason
                    .filter(|value| !value.trim().is_empty())
                    .or(Some(status.as_str())),
            )?;
            seeds.extend(ids);
        }
        let outcome = recompute_seeds(&tx, project_id, &seeds, self.logging_on(), &ts)?;
        self.note_recompute(&outcome);
        touch_project(&tx, project_id, &ts)?;
        tx.commit()?;
        Ok(CompleteOutcome::Completed { affected })
    }

    /// Soft-delete *task_id* (and optionally its descendants). Returns the
    /// number of tasks marked deleted.
    pub fn soft_delete_task(
        &self,
        project_id: i64,
        task_id: &str,
        with_subtasks: bool,
    ) -> Result<usize> {
        self.soft_delete_task_inner(project_id, task_id, with_subtasks, None)
    }

    /// Plan-driven soft delete: apply the closure resolved at plan time.
    pub(crate) fn soft_delete_task_with_closure(
        &self,
        project_id: i64,
        task_id: &str,
        with_subtasks: bool,
        closure: &crate::closure::Closure,
    ) -> Result<usize> {
        self.soft_delete_task_inner(project_id, task_id, with_subtasks, Some(closure))
    }

    pub(super) fn soft_delete_task_inner(
        &self,
        project_id: i64,
        task_id: &str,
        with_subtasks: bool,
        closure: Option<&crate::closure::Closure>,
    ) -> Result<usize> {
        let mut guard = self.lock();
        let tx = guard.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut ids = vec![task_id.to_string()];
        if with_subtasks {
            ids.extend(descendant_ids(&tx, project_id, task_id)?);
        }
        let ts = now_iso();
        let affected = set_deleted_at(&tx, project_id, &ids, Some(&ts))?;
        // Deleting a blocker resolves it for its dependents (reverse closure).
        let closure = match closure {
            Some(closure) => closure.clone(),
            None => crate::closure::reverse_closure(&tx, project_id, &ids)?,
        };
        let outcome = recompute_blocked_states(&tx, project_id, &closure, self.logging_on(), &ts)?;
        self.note_recompute(&outcome);
        self.log(&tx, project_id, Some(task_id), "delete", None, None, None)?;
        touch_project(&tx, project_id, &ts)?;
        tx.commit()?;
        Ok(affected)
    }

    /// Undo a soft delete and/or archive on *task_id* (and optionally its
    /// descendants). Restored tasks become `todo` with no `archived_reason`.
    pub fn restore_task(
        &self,
        project_id: i64,
        task_id: &str,
        with_subtasks: bool,
    ) -> Result<usize> {
        self.restore_task_inner(project_id, task_id, with_subtasks, None)
    }

    /// Plan-driven restore: apply the closure resolved at plan time.
    pub(crate) fn restore_task_with_closure(
        &self,
        project_id: i64,
        task_id: &str,
        with_subtasks: bool,
        closure: &crate::closure::Closure,
    ) -> Result<usize> {
        self.restore_task_inner(project_id, task_id, with_subtasks, Some(closure))
    }

    pub(super) fn restore_task_inner(
        &self,
        project_id: i64,
        task_id: &str,
        with_subtasks: bool,
        closure: Option<&crate::closure::Closure>,
    ) -> Result<usize> {
        let mut guard = self.lock();
        let tx = guard.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut ids = vec![task_id.to_string()];
        if with_subtasks {
            ids.extend(descendant_ids(&tx, project_id, task_id)?);
        }
        let ts = now_iso();
        // Resolve before the update: a deleted seed is still included.
        let closure = match closure {
            Some(closure) => closure.clone(),
            None => crate::closure::reverse_closure(&tx, project_id, &ids)?,
        };
        let mut affected = 0usize;
        for id in &ids {
            affected += tx.execute(
                "UPDATE tasks
                    SET deleted_at = NULL,
                        archived_reason = NULL,
                        blocked_manual = 0,
                        status = CASE WHEN status = 'archived' THEN 'todo' ELSE status END,
                        updated_at = ?1,
                        version = version + 1
                  WHERE project_id = ?2 AND id = ?3
                    AND (deleted_at IS NOT NULL OR status = 'archived')",
                params![ts, project_id, id],
            )?;
        }
        // Restored tasks can be blockers again; the reverse closure covers
        // everything that was waiting on them.
        let outcome = recompute_blocked_states(&tx, project_id, &closure, self.logging_on(), &ts)?;
        self.note_recompute(&outcome);
        self.log(&tx, project_id, Some(task_id), "restore", None, None, None)?;
        touch_project(&tx, project_id, &ts)?;
        tx.commit()?;
        Ok(affected)
    }

    /// Permanently remove *task_id* (and optionally its descendants).
    pub fn purge_task(&self, project_id: i64, task_id: &str, with_subtasks: bool) -> Result<usize> {
        self.purge_task_inner(project_id, task_id, with_subtasks, None)
    }

    /// Plan-driven purge: apply the closure resolved at plan time.
    pub(crate) fn purge_task_with_closure(
        &self,
        project_id: i64,
        task_id: &str,
        with_subtasks: bool,
        closure: &crate::closure::Closure,
    ) -> Result<usize> {
        self.purge_task_inner(project_id, task_id, with_subtasks, Some(closure))
    }

    pub(super) fn purge_task_inner(
        &self,
        project_id: i64,
        task_id: &str,
        with_subtasks: bool,
        closure: Option<&crate::closure::Closure>,
    ) -> Result<usize> {
        let mut guard = self.lock();
        let tx = guard.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut ids = vec![task_id.to_string()];
        if with_subtasks {
            ids.extend(descendant_ids(&tx, project_id, task_id)?);
        }
        let ts = now_iso();
        // Purging removes blocker rows via CASCADE, so resolve the closure while
        // the edges still exist (plan time when driven by a plan).
        let closure = match closure {
            Some(closure) => closure.clone(),
            None => crate::closure::reverse_closure(&tx, project_id, &ids)?,
        };
        let deleted = if with_subtasks {
            let mut deleted = 0usize;
            // Delete descendants before ancestors so ON DELETE CASCADE does not
            // remove a row just before we try to count it.
            for id in ids.iter().rev() {
                deleted += tx.execute(
                    "DELETE FROM tasks WHERE project_id = ?1 AND id = ?2",
                    params![project_id, id],
                )?;
            }
            deleted
        } else {
            // Children survive (re-parented), so their ancestor chain changes.
            tx.execute(
                "UPDATE tasks SET parent_id = NULL WHERE project_id = ?1 AND parent_id = ?2",
                params![project_id, task_id],
            )?;
            tx.execute(
                "DELETE FROM tasks WHERE project_id = ?1 AND id = ?2",
                params![project_id, task_id],
            )?
        };
        let outcome = recompute_blocked_states(&tx, project_id, &closure, self.logging_on(), &ts)?;
        self.note_recompute(&outcome);
        self.log(&tx, project_id, Some(task_id), "purge", None, None, None)?;
        touch_project(&tx, project_id, &ts)?;
        tx.commit()?;
        Ok(deleted)
    }

    pub fn add_note(
        &self,
        project_id: i64,
        task_id: &str,
        body: &str,
    ) -> Result<Option<(i64, Note)>> {
        let mut guard = self.lock();
        let tx = guard.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let exists: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM tasks WHERE project_id = ?1 AND id = ?2",
                params![project_id, task_id],
                |r| r.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Ok(None);
        }
        let ts = now_iso();
        tx.execute(
            "INSERT INTO notes(project_id, task_id, body, created_at) VALUES(?1, ?2, ?3, ?4)",
            params![project_id, task_id, body, ts],
        )?;
        let note_id = tx.last_insert_rowid();
        tx.execute(
            "UPDATE tasks SET updated_at = ?1, version = version + 1
              WHERE project_id = ?2 AND id = ?3",
            params![ts, project_id, task_id],
        )?;
        self.log(
            &tx,
            project_id,
            Some(task_id),
            "note",
            None,
            None,
            Some(&format!("len={}", body.chars().count())),
        )?;
        touch_project(&tx, project_id, &ts)?;
        tx.commit()?;
        Ok(Some((
            note_id,
            Note {
                body: body.to_string(),
                created_at: ts,
            },
        )))
    }

    pub fn add_tag(&self, project_id: i64, task_id: &str, tag: &str) -> Result<()> {
        write_tags(&self.lock(), project_id, task_id, &[tag.to_string()])
    }

    /// The status of a task, or `None` if it does not exist.
    pub fn task_status(&self, project_id: i64, id: &str) -> Result<Option<String>> {
        let conn = self.lock();
        Ok(conn
            .query_row(
                "SELECT status FROM tasks WHERE project_id = ?1 AND id = ?2",
                params![project_id, id],
                |r| r.get(0),
            )
            .optional()?)
    }
}

pub(super) fn write_tags(
    conn: &Connection,
    project_id: i64,
    task_id: &str,
    tags: &[String],
) -> Result<()> {
    for tag in tags {
        let normalised = normalise_tag(tag);
        if normalised.is_empty() {
            continue;
        }
        conn.execute(
            "INSERT OR IGNORE INTO tags(project_id, task_id, tag) VALUES(?1, ?2, ?3)",
            params![project_id, task_id, normalised],
        )?;
    }
    Ok(())
}

/// Normalise a tag the way it is stored: trimmed, no leading `#`, lowercase.
///
/// Shared by the writers and `list --tag`, so a filter matches stored tags.
pub fn normalise_tag(tag: &str) -> String {
    tag.trim().trim_start_matches('#').to_lowercase()
}

pub(super) fn next_top_id(conn: &Connection, project_id: i64) -> Result<String> {
    // Include soft-deleted rows so ids are never reused.
    let mut stmt =
        conn.prepare("SELECT id FROM tasks WHERE project_id = ?1 AND parent_id IS NULL")?;
    let ids = stmt
        .query_map([project_id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let max = ids
        .iter()
        .filter_map(|id| id.parse::<i64>().ok())
        .max()
        .unwrap_or(0);
    Ok((max + 1).to_string())
}

pub(super) fn next_child_id(conn: &Connection, project_id: i64, parent_id: &str) -> Result<String> {
    let mut stmt = conn.prepare("SELECT id FROM tasks WHERE project_id = ?1 AND parent_id = ?2")?;
    let existing = stmt
        .query_map(params![project_id, parent_id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<std::collections::HashSet<_>>>()?;
    let mut index = existing.len() + 1;
    loop {
        let candidate = format!("{parent_id}.{index}");
        if !existing.contains(&candidate) {
            return Ok(candidate);
        }
        index += 1;
    }
}

pub(super) fn next_position(
    conn: &Connection,
    project_id: i64,
    parent_id: Option<&str>,
) -> Result<i64> {
    let max: Option<i64> = if parent_id.is_none() {
        conn.query_row(
            "SELECT MAX(position) FROM tasks WHERE project_id = ?1 AND parent_id IS NULL",
            [project_id],
            |r| r.get(0),
        )?
    } else {
        conn.query_row(
            "SELECT MAX(position) FROM tasks WHERE project_id = ?1 AND parent_id = ?2",
            params![project_id, parent_id],
            |r| r.get(0),
        )?
    };
    Ok(max.unwrap_or(-1) + 1)
}

/// Set (or clear) `deleted_at` on a set of tasks. Returns rows changed.
pub(super) fn set_deleted_at(
    conn: &Connection,
    project_id: i64,
    ids: &[String],
    value: Option<&str>,
) -> Result<usize> {
    if ids.is_empty() {
        return Ok(0);
    }
    // ?1 = new deleted_at (NULL to restore), ?2 = updated_at, ?3 = project_id,
    // ?4.. = task ids.
    let placeholders = (1..=ids.len())
        .map(|i| format!("?{}", i + 3))
        .collect::<Vec<_>>()
        .join(",");
    let ts = now_iso();
    let deleted_value: Option<String> = value.map(|v| v.to_string());
    let mut args: Vec<&dyn rusqlite::ToSql> = vec![&deleted_value, &ts, &project_id];
    for id in ids {
        args.push(id);
    }
    let guard = match value {
        Some(_) => "deleted_at IS NULL",
        None => "deleted_at IS NOT NULL",
    };
    // Deleting a task drops its defer (a deferred tombstone is meaningless);
    // restoring leaves it cleared. This keeps DEFER_ON_DELETED to legacy rows.
    let clear_defer = if value.is_some() {
        ", defer_until = NULL"
    } else {
        ""
    };
    let sql = format!(
        "UPDATE tasks SET deleted_at = ?1, updated_at = ?2, version = version + 1{clear_defer}
          WHERE project_id = ?3 AND {guard} AND id IN ({placeholders})"
    );
    let affected = conn.execute(&sql, args.as_slice())?;
    Ok(affected)
}

pub(super) fn touch_project(conn: &Connection, project_id: i64, ts: &str) -> Result<()> {
    conn.execute(
        "UPDATE projects SET updated_at = ?1 WHERE id = ?2",
        params![ts, project_id],
    )?;
    Ok(())
}
