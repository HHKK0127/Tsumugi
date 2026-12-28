// SPDX-License-Identifier: MIT OR Apache-2.0
//! M4 `doctor`: read-only diagnostics, with an opt-in, minimal `--fix`.
//!
//! Diagnostics are a plain vector (not a `Plan`): the checks only read, with a
//! single idempotent exception — `check_export_parent` creates the export
//! parent directory when missing (the tool's own output location), so a fresh
//! project does not emit a permanent warning. Running all checks is the point,
//! so a `Plan` (which predicts one change) would be the wrong shape. `--fix`
//! performs only the four safe repairs.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;
use chrono::{Duration, SecondsFormat, Utc};
use rusqlite::{params, Connection, OpenFlags};

use crate::config::Config;
use crate::errors::{self, Logger};
use crate::migrations::{id_sort_key, SCHEMA_VERSION};

/// Severity of a diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Error,
    Warn,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Error => "error",
            Level::Warn => "warn",
        }
    }
}

/// One finding.
#[derive(Debug, Clone)]
pub struct Diagnostic {
    pub level: Level,
    pub code: &'static str,
    pub message: String,
    pub hint: Option<String>,
}

impl Diagnostic {
    fn error(code: &'static str, message: impl Into<String>) -> Self {
        Diagnostic {
            level: Level::Error,
            code,
            message: message.into(),
            hint: None,
        }
    }
    fn warn(code: &'static str, message: impl Into<String>) -> Self {
        Diagnostic {
            level: Level::Warn,
            code,
            message: message.into(),
            hint: None,
        }
    }
    fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }
}

/// Run every check. `fix` additionally applies the four safe repairs.
pub fn run(
    db_path: &Path,
    root: &Path,
    config: &Config,
    logger: &Logger,
    ledger_path: &Path,
    fix: bool,
) -> Result<Vec<Diagnostic>> {
    // Read-only unless we are going to write; `integrity_check` always uses a
    // separate read-only connection.
    let conn = if fix {
        Connection::open(db_path)?
    } else {
        Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?
    };
    conn.pragma_update(None, "foreign_keys", "ON")?;
    let project_id = project_id_for(&conn, root);

    let mut diagnostics = Vec::new();

    check_integrity(db_path, &mut diagnostics);
    check_foreign_keys(&conn, &mut diagnostics);
    check_db_newer(&conn, &mut diagnostics);
    check_merged_into(&conn, project_id, &mut diagnostics);
    check_blocker_cycle(&conn, project_id, &mut diagnostics);
    check_id_sort(&conn, project_id, &mut diagnostics);
    check_archived_reason(&conn, project_id, &mut diagnostics);
    check_sources(&conn, project_id, root, config, &mut diagnostics);
    check_project_is_home(root, &mut diagnostics);
    check_export_parent(root, config, &mut diagnostics);
    check_stale(&conn, project_id, &mut diagnostics);
    check_relations(&conn, &mut diagnostics);
    check_blocked_drift(&conn, project_id, &mut diagnostics);
    check_errors(logger, ledger_path, &mut diagnostics);

    if fix {
        let applied = apply_fixes(
            db_path,
            project_id,
            root,
            config,
            logger,
            ledger_path,
            &diagnostics,
        )?;
        if applied > 0 {
            log_fix(&conn, project_id, applied)?;
        }
    }

    Ok(diagnostics)
}

/// The project id for `root`, or 0 when the project is unknown.
fn project_id_for(conn: &Connection, root: &Path) -> i64 {
    conn.query_row(
        "SELECT id FROM projects WHERE root = ?1",
        params![root.to_string_lossy()],
        |r| r.get(0),
    )
    .unwrap_or(0)
}

/// True when at least one diagnostic is an error.
pub fn has_error(diagnostics: &[Diagnostic]) -> bool {
    diagnostics.iter().any(|d| d.level == Level::Error)
}

/// `level code message` per line, then `n error, m warn`.
pub fn render(diagnostics: &[Diagnostic]) -> String {
    let errors = diagnostics
        .iter()
        .filter(|d| d.level == Level::Error)
        .count();
    let warns = diagnostics.len() - errors;
    let mut lines: Vec<String> = if diagnostics.is_empty() {
        vec!["ok OK no problems found".to_string()]
    } else {
        diagnostics
            .iter()
            .map(|d| format!("{} {} {}", d.level.as_str(), d.code, d.message))
            .collect()
    };
    lines.push(format!("{errors} error, {warns} warn"));
    lines.join("\n")
}

/// The diagnostics as ordered output records (for the M5 json/jsonl modes).
pub fn records(diagnostics: &[Diagnostic]) -> Vec<crate::output::Record> {
    diagnostics
        .iter()
        .map(|d| {
            crate::output::record(vec![
                ("level", serde_json::Value::from(d.level.as_str())),
                ("code", serde_json::Value::from(d.code)),
                ("message", serde_json::Value::from(d.message.clone())),
                (
                    "hint",
                    d.hint
                        .clone()
                        .map(serde_json::Value::from)
                        .unwrap_or(serde_json::Value::Null),
                ),
            ])
        })
        .collect()
}

// ---------------------------------------------------------------------- //
// checks
// ---------------------------------------------------------------------- //

fn check_integrity(db_path: &Path, out: &mut Vec<Diagnostic>) {
    match Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
        Ok(conn) => match conn.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0)) {
            Ok(result) if result == "ok" => {}
            Ok(result) => out.push(Diagnostic::error("INTEGRITY", result)),
            Err(err) => out.push(Diagnostic::error("INTEGRITY", err.to_string())),
        },
        Err(err) => out.push(Diagnostic::error("INTEGRITY", err.to_string())),
    }
}

fn check_foreign_keys(conn: &Connection, out: &mut Vec<Diagnostic>) {
    let result: rusqlite::Result<i64> =
        conn.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        });
    match result {
        Ok(0) => {}
        Ok(n) => out.push(
            Diagnostic::error("FK_BROKEN", format!("{n} foreign key violation(s)"))
                .with_hint("inspect with: PRAGMA foreign_key_check"),
        ),
        Err(err) => out.push(Diagnostic::error("FK_BROKEN", err.to_string())),
    }
}

fn check_db_newer(conn: &Connection, out: &mut Vec<Diagnostic>) {
    if let Ok(version) = crate::migrations::user_version(conn) {
        if version > SCHEMA_VERSION {
            out.push(
                Diagnostic::error(
                    "DB_NEWER",
                    format!("database is v{version}, binary supports v{SCHEMA_VERSION}"),
                )
                .with_hint("upgrade the tsumugi binary"),
            );
        }
    }
}

fn check_merged_into(conn: &Connection, project_id: i64, out: &mut Vec<Diagnostic>) {
    let self_refs: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM tasks WHERE project_id = ?1 AND merged_into = id",
            params![project_id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if self_refs > 0 {
        out.push(Diagnostic::error(
            "MERGED_INTO_SELF",
            format!("{self_refs} task(s) merged into themselves"),
        ));
    }
    let invalid: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM tasks t
              WHERE t.project_id = ?1 AND t.merged_into IS NOT NULL AND t.merged_into != t.id
                AND NOT EXISTS (
                    SELECT 1 FROM tasks k
                     WHERE k.project_id = t.project_id AND k.id = t.merged_into
                       AND k.status != 'merged')",
            params![project_id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if invalid > 0 {
        out.push(
            Diagnostic::error(
                "MERGED_INTO_INVALID",
                format!("{invalid} merged task(s) point at a missing or merged target"),
            )
            .with_hint("unmerge then re-merge the affected tasks"),
        );
    }
}

fn check_blocker_cycle(conn: &Connection, project_id: i64, out: &mut Vec<Diagnostic>) {
    let edges: Vec<(String, String)> = {
        let Ok(mut stmt) =
            conn.prepare("SELECT task_id, blocker_id FROM task_blockers WHERE project_id = ?1")
        else {
            return;
        };
        let Ok(rows) = stmt.query_map(params![project_id], |r| Ok((r.get(0)?, r.get(1)?))) else {
            return;
        };
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .unwrap_or_default()
    };
    let mut graph: HashMap<String, Vec<String>> = HashMap::new();
    for (task, blocker) in edges {
        graph.entry(task).or_default().push(blocker);
    }
    if let Some(cycle) = find_cycle(&graph) {
        out.push(
            Diagnostic::error(
                "BLOCKER_CYCLE",
                format!("blocker cycle: {}", cycle.join(" -> ")),
            )
            .with_hint("remove one blocker with: update_task blockers_remove"),
        );
    }
}

fn find_cycle(graph: &HashMap<String, Vec<String>>) -> Option<Vec<String>> {
    #[derive(Clone, Copy, PartialEq)]
    enum State {
        New,
        Active,
        Done,
    }
    let mut state: HashMap<&str, State> = HashMap::new();
    let mut stack: Vec<String> = Vec::new();
    fn dfs<'a>(
        node: &'a str,
        graph: &'a HashMap<String, Vec<String>>,
        state: &mut HashMap<&'a str, State>,
        stack: &mut Vec<String>,
    ) -> Option<Vec<String>> {
        state.insert(node, State::Active);
        stack.push(node.to_string());
        if let Some(neighbours) = graph.get(node) {
            for next in neighbours {
                match state.get(next.as_str()).copied().unwrap_or(State::New) {
                    State::Active => {
                        let mut cycle: Vec<String> = stack.clone();
                        cycle.push(next.clone());
                        return Some(cycle);
                    }
                    State::New => {
                        if let Some(found) = dfs(next, graph, state, stack) {
                            return Some(found);
                        }
                    }
                    State::Done => {}
                }
            }
        }
        stack.pop();
        state.insert(node, State::Done);
        None
    }
    let nodes: Vec<&str> = graph.keys().map(String::as_str).collect();
    for node in nodes {
        if state.get(node).copied().unwrap_or(State::New) == State::New {
            if let Some(cycle) = dfs(node, graph, &mut state, &mut stack) {
                return Some(cycle);
            }
        }
    }
    None
}

fn check_id_sort(conn: &Connection, project_id: i64, out: &mut Vec<Diagnostic>) {
    let n: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM tasks WHERE project_id = ?1 AND (id_sort IS NULL OR id_sort = '')",
            params![project_id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if n > 0 {
        out.push(Diagnostic::error(
            "ID_SORT_EMPTY",
            format!("{n} task(s) with empty id_sort"),
        ));
    }
    // A child's `id_sort` must extend its parent's (`<parent>.<...>`).
    let mismatch: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM tasks c
               JOIN tasks p ON p.project_id = c.project_id AND p.id = c.parent_id
              WHERE c.project_id = ?1 AND c.parent_id IS NOT NULL
                AND c.id_sort NOT LIKE p.id_sort || '.%'",
            params![project_id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if mismatch > 0 {
        out.push(
            Diagnostic::warn(
                "ID_SORT_MISMATCH",
                format!("{mismatch} task(s) whose id_sort does not extend the parent's"),
            )
            .with_hint("recompute ordering with: update_task (re-parent) or a repair pass"),
        );
    }
}

/// `archived_reason` is only meaningful while a task is archived; a live
/// (non-archived) task carrying one is stale (e.g. left behind by an older
/// `unarchive`). `--fix` clears it.
fn check_archived_reason(conn: &Connection, project_id: i64, out: &mut Vec<Diagnostic>) {
    let n: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM tasks
              WHERE project_id = ?1 AND archived_reason IS NOT NULL
                AND status NOT IN ('archived','merged')",
            params![project_id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if n > 0 {
        out.push(
            Diagnostic::error(
                "ARCHIVED_REASON_WITHOUT_ARCHIVE",
                format!("{n} task(s) carry an archived_reason but are not archived or merged"),
            )
            .with_hint("run `doctor --fix` to clear the stale archived_reason"),
        );
    }
}

fn check_sources(
    conn: &Connection,
    project_id: i64,
    root: &Path,
    config: &Config,
    out: &mut Vec<Diagnostic>,
) {
    let rows: Vec<(String, String, Option<String>)> = {
        let Ok(mut stmt) = conn.prepare(
            "SELECT file, hash, missing_since FROM task_sources WHERE project_id = ?1 ORDER BY file",
        ) else {
            return;
        };
        let Ok(rows) = stmt.query_map(params![project_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        }) else {
            return;
        };
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .unwrap_or_default()
    };
    let cutoff = days_before(Utc::now(), config.stale_days as i64);
    let mut case_seen: HashSet<String> = HashSet::new();
    for (file, _hash, missing_since) in rows {
        let path = root.join(&file);
        if !path.exists() {
            out.push(
                Diagnostic::warn("SOURCE_MISSING", format!("source file missing: {file}"))
                    .with_hint("restore the file or run: sync --full --apply"),
            );
            if let Some(other) = case_rename(&path) {
                if case_seen.insert(file.clone()) {
                    out.push(Diagnostic::warn(
                        "CASE_RENAME_SUSPECT",
                        format!("{file} may have been renamed to {other} (case only)"),
                    ));
                }
            }
            continue;
        }
        if missing_since
            .as_deref()
            .map(|m| m < cutoff.as_str())
            .unwrap_or(false)
        {
            out.push(Diagnostic::warn(
                "MISSING_SINCE_OLD",
                format!(
                    "{file} has been missing since {}",
                    missing_since.unwrap_or_default()
                ),
            ));
        }
        if fs::read(&path).is_err() {
            out.push(Diagnostic::warn(
                "UNREADABLE_FILE",
                format!("cannot read {file}"),
            ));
        }
    }
}

fn check_project_is_home(root: &Path, out: &mut Vec<Diagnostic>) {
    let home = crate::config::home_dir();
    let root_c = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let home_c = home.canonicalize().unwrap_or(home);
    if root_c == home_c {
        out.push(Diagnostic::warn(
            "PROJECT_IS_HOME",
            format!("project resolves to $HOME ({})", root_c.display()),
        ));
    }
}

/// The export target's parent is the tool's own output directory. Create it
/// when missing (idempotent), so a fresh project does not emit a permanent
/// warning; warn only when it cannot be created (e.g. permissions).
fn check_export_parent(root: &Path, config: &Config, out: &mut Vec<Diagnostic>) {
    let export = crate::ops::export_path(root, config);
    let Some(parent) = export.parent() else {
        return;
    };
    if parent.exists() {
        return;
    }
    if let Err(error) = fs::create_dir_all(parent) {
        out.push(Diagnostic::warn(
            "EXPORT_PARENT_MISSING",
            format!(
                "export directory cannot be created: {} ({error})",
                parent.display()
            ),
        ));
    }
}

fn check_stale(conn: &Connection, project_id: i64, out: &mut Vec<Diagnostic>) {
    let cutoff = days_before(Utc::now(), 30);
    let merged: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM tasks
              WHERE project_id = ?1 AND status = 'merged' AND updated_at < ?2",
            params![project_id, cutoff],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if merged > 0 {
        out.push(Diagnostic::warn(
            "STALE_MERGED",
            format!("{merged} task(s) merged more than 30 days ago"),
        ));
    }
    let deleted: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM tasks
              WHERE project_id = ?1 AND deleted_at IS NOT NULL AND deleted_at < ?2",
            params![project_id, cutoff],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if deleted > 0 {
        out.push(
            Diagnostic::warn(
                "STALE_DELETED",
                format!("{deleted} task(s) deleted more than 30 days ago"),
            )
            .with_hint("purge them when you are sure"),
        );
    }
}

fn check_relations(conn: &Connection, out: &mut Vec<Diagnostic>) {
    let asym: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM task_relations r
              WHERE NOT EXISTS (
                SELECT 1 FROM task_relations s
                 WHERE s.project_id = r.related_project_id
                   AND s.task_id = r.related_id
                   AND s.related_project_id = r.project_id
                   AND s.related_id = r.task_id)",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if asym > 0 {
        out.push(Diagnostic::warn(
            "RELATION_ASYMMETRIC",
            format!("{asym} relates row(s) without their reverse"),
        ));
    }
}

/// `BLOCKED_STATE_DRIFT`: a `blocked`/`todo` status that disagrees with the
/// effective-blocker graph. Both directions are reported; `--fix` recomputes.
fn check_blocked_drift(conn: &Connection, project_id: i64, out: &mut Vec<Diagnostic>) {
    if project_id == 0 {
        return;
    }
    let ids = live_task_ids(conn, project_id);
    let drift = match crate::store::blocked_status_plan(conn, project_id, &ids) {
        Ok(drift) => drift,
        Err(_) => return,
    };
    if drift.is_empty() {
        return;
    }
    let sample = drift
        .iter()
        .take(3)
        .map(|(id, old, new)| format!("#{id} {old}->{new}"))
        .collect::<Vec<_>>()
        .join(", ");
    out.push(
        Diagnostic::warn(
            "BLOCKED_STATE_DRIFT",
            format!(
                "{} task(s) with a stale blocked/todo state ({sample})",
                drift.len()
            ),
        )
        .with_hint("run `doctor --fix` to recompute"),
    );
}

/// Every live (not deleted) task id in the project.
fn live_task_ids(conn: &Connection, project_id: i64) -> Vec<String> {
    let Ok(mut stmt) =
        conn.prepare("SELECT id FROM tasks WHERE project_id = ?1 AND deleted_at IS NULL")
    else {
        return Vec::new();
    };
    stmt.query_map(params![project_id], |r| r.get::<_, String>(0))
        .map(|rows| rows.filter_map(|r| r.ok()).collect())
        .unwrap_or_default()
}

fn check_errors(logger: &Logger, ledger_path: &Path, out: &mut Vec<Diagnostic>) {
    // Log readability.
    let recent = match logger.read(Some("24h"), None, usize::MAX) {
        Ok(records) => records,
        Err(_) => {
            out.push(Diagnostic::warn(
                "ERROR_LOG_UNREADABLE",
                "cannot read the error log",
            ));
            Vec::new()
        }
    };

    // A panic in the last day is an error.
    if recent.iter().any(|r| r.code == "PANIC") {
        out.push(Diagnostic::error(
            "PANIC_SEEN",
            "a panic was recorded in the last 24h",
        ));
    }

    // Same code three or more times in a day. Stale plan-token retries are
    // expected optimistic-lock behaviour, so they do not count as a burst.
    let mut by_code: HashMap<&str, usize> = HashMap::new();
    for record in &recent {
        if record.code == "PLAN_TOKEN_MISMATCH" {
            continue;
        }
        *by_code.entry(record.code.as_str()).or_default() += 1;
    }
    for (code, count) in by_code {
        if count >= 3 {
            out.push(Diagnostic::warn(
                "ERROR_BURST",
                format!("{count}x {code} in the last 24h"),
            ));
        }
    }

    let (ledger, broken) = errors::load_ledger(ledger_path);
    if broken {
        out.push(Diagnostic::warn(
            "SIG_LEDGER_BROKEN",
            "signature ledger is unreadable",
        ));
    }
    let open = ledger
        .signatures
        .values()
        .filter(|s| !matches!(s.status.as_str(), "fixed" | "wontfix" | "stale"))
        .count();
    if open > 0 {
        out.push(
            Diagnostic::warn("OPEN_ERRORS", format!("{open} open signature(s)"))
                .with_hint("run: triage"),
        );
    }

    // A fixed signature that came back within a week.
    let week_ago = days_before(Utc::now(), 7);
    let all = logger.read(None, None, usize::MAX).unwrap_or_default();
    let mut regressions: HashSet<String> = HashSet::new();
    for record in &all {
        if record.at.as_str() < week_ago.as_str() {
            continue;
        }
        let sig = errors::signature(record);
        if let Some(entry) = ledger.signatures.get(&sig) {
            if entry.status == "fixed" {
                regressions.insert(sig);
            }
        }
    }
    for sig in regressions {
        out.push(Diagnostic::warn(
            "REGRESSION",
            format!("fixed signature {sig} reappeared within 7 days"),
        ));
    }
}

// ---------------------------------------------------------------------- //
// fixes
// ---------------------------------------------------------------------- //

fn apply_fixes(
    db_path: &Path,
    project_id: i64,
    root: &Path,
    config: &Config,
    logger: &Logger,
    ledger_path: &Path,
    diagnostics: &[Diagnostic],
) -> Result<usize> {
    let codes: HashSet<&str> = diagnostics.iter().map(|d| d.code).collect();
    let mut conn = Connection::open(db_path)?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    let tx = conn.transaction()?;
    let mut applied = 0usize;

    if codes.contains("ID_SORT_EMPTY") {
        let rows: Vec<(i64, String)> = {
            let mut stmt = tx.prepare(
                "SELECT project_id, id FROM tasks WHERE project_id = ?1 AND (id_sort IS NULL OR id_sort = '')",
            )?;
            let rows = stmt
                .query_map(params![project_id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        for (pid, id) in rows {
            applied += tx.execute(
                "UPDATE tasks SET id_sort = ?1 WHERE project_id = ?2 AND id = ?3",
                params![id_sort_key(&id), pid, id],
            )?;
        }
    }

    if codes.contains("MERGED_INTO_SELF") {
        applied += tx.execute(
            "UPDATE tasks SET merged_into = NULL WHERE project_id = ?1 AND merged_into = id",
            params![project_id],
        )?;
    }

    if codes.contains("ARCHIVED_REASON_WITHOUT_ARCHIVE") {
        applied += tx.execute(
            "UPDATE tasks SET archived_reason = NULL
              WHERE project_id = ?1 AND archived_reason IS NOT NULL
                AND status NOT IN ('archived','merged')",
            params![project_id],
        )?;
    }

    if codes.contains("MISSING_SINCE_OLD") {
        applied += recompute_missing(&tx, project_id, root, config)?;
    }

    if codes.contains("BLOCKED_STATE_DRIFT") {
        // Recomputing every live task is complete (and safe): the closure of
        // "everything" is everything.
        let closure = crate::closure::Closure {
            ids: live_task_ids(&tx, project_id),
            truncated: false,
        };
        let outcome = crate::store::recompute_blocked_states(
            &tx,
            project_id,
            &closure,
            true,
            &crate::models::now_iso(),
        )?;
        applied += outcome.changed;
    }
    tx.commit()?;

    if codes.contains("SIG_LEDGER_BROKEN") {
        // Rebuild from the log (also regenerates the file).
        let _ = errors::triage(logger, ledger_path, &errors::TriageOptions::default());
        applied += 1;
    }

    Ok(applied)
}

/// Recompute `missing_since` from the worktree (the `sync --full` source state,
/// without creating tasks).
fn recompute_missing(
    tx: &rusqlite::Transaction<'_>,
    project_id: i64,
    root: &Path,
    config: &Config,
) -> Result<usize> {
    let kinds = crate::ops::effective_kinds(config);
    let scan = crate::comments::scan_report(
        &[".".to_string()],
        &kinds,
        &config.ignore_dirs,
        root,
        usize::MAX,
    )?;
    let seen: HashSet<(String, String)> = scan
        .comments
        .iter()
        .map(|c| (c.path.clone(), crate::store::comment_hash(&c.path, &c.text)))
        .collect();
    let now = crate::models::now_iso();
    let mut applied = 0usize;
    let rows: Vec<(String, String)> = {
        let mut stmt = tx.prepare("SELECT file, hash FROM task_sources WHERE project_id = ?1")?;
        let rows = stmt
            .query_map(params![project_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    for (file, hash) in rows {
        if seen.contains(&(file.clone(), hash.clone())) {
            applied += tx.execute(
                "UPDATE task_sources SET missing_since = NULL
                  WHERE project_id = ?1 AND file = ?2 AND hash = ?3 AND missing_since IS NOT NULL",
                params![project_id, file, hash],
            )?;
        } else {
            applied += tx.execute(
                "UPDATE task_sources SET missing_since = COALESCE(missing_since, ?1)
                  WHERE project_id = ?1 AND file = ?2 AND hash = ?3 AND missing_since IS NULL",
                params![now, project_id, file, hash],
            )?;
        }
    }
    Ok(applied)
}

fn log_fix(conn: &Connection, project_id: i64, applied: usize) -> Result<()> {
    conn.execute(
        "INSERT INTO activity_log(project_id, task_id, actor, action, field, old_value, new_value, at)
         VALUES(?1, NULL, ?2, 'doctor_fix', NULL, NULL, ?3, ?4)",
        params![
            project_id,
            crate::store::current_actor(),
            format!("applied={applied}"),
            crate::models::now_iso()
        ],
    )?;
    Ok(())
}

// ---------------------------------------------------------------------- //
// helpers
// ---------------------------------------------------------------------- //

fn days_before(reference: chrono::DateTime<Utc>, days: i64) -> String {
    (reference - Duration::days(days)).to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// A sibling entry that differs from `path` only in case.
fn case_rename(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_string_lossy().to_lowercase();
    let parent = path.parent()?;
    for entry in fs::read_dir(parent).ok()?.flatten() {
        let candidate = entry.file_name().to_string_lossy().to_string();
        if candidate.to_lowercase() == name && candidate != path.file_name()?.to_string_lossy() {
            return Some(candidate);
        }
    }
    None
}

/// The export path's parent, for reuse by callers that need it.
pub fn export_parent(root: &Path, config: &Config) -> Option<PathBuf> {
    crate::ops::export_path(root, config)
        .parent()
        .map(Path::to_path_buf)
}
