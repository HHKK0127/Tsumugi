// SPDX-License-Identifier: MIT OR Apache-2.0
//! Entry point: migrate legacy data, then either run the MCP server or a CLI
//! subcommand (`sync`, `auto_archive`, `export`, `export-path`).

use std::path::{Path, PathBuf};

use clap::{Args, Parser, Subcommand};
use tsumugi::config::{self, Config};
use tsumugi::db;
use tsumugi::ops;
use tsumugi::project::{self, Reason};
use tsumugi::server::TodoServer;
use tsumugi::store::Store;

/// Tsumugi — a SQLite-backed TODO tracker exposed as a Model Context Protocol server.
#[derive(Debug, Parser)]
#[command(name = "tsumugi", version, about)]
struct Cli {
    /// Default project root for this process (overrides auto-detection).
    #[arg(long)]
    root: Option<String>,

    /// Path to the SQLite database file.
    #[arg(long)]
    db: Option<PathBuf>,

    /// Skip the pre-migration snapshot (not recommended).
    #[arg(long)]
    no_backup: bool,

    /// Proceed even if a server is running (data may be served stale).
    #[arg(long)]
    force: bool,

    #[command(subcommand)]
    command: Option<Command>,
}

// `UpdateTask` carries many optional fields, so the variants differ in size;
// this enum is parsed once at startup, not a hot path.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Subcommand)]
enum Command {
    /// Run the MCP server over stdio (default).
    ///
    /// `TSUMUGI_TOOLS=ready,list_tasks` limits the exposed tools to that
    /// comma-separated allow-list; `read`, `readwrite` and `full` are presets
    /// (an unknown name fails startup).
    Serve,
    /// Import/refresh TODO comments from git.
    #[command(name = "sync")]
    Sync {
        /// Write changes (default is a dry run).
        #[arg(long)]
        apply: bool,
        /// Use the staged diff instead of the previous commit.
        #[arg(long)]
        staged: bool,
        /// Scan the whole worktree instead of a diff.
        #[arg(long)]
        full: bool,
        /// Limit to these path prefixes.
        #[arg(long = "path")]
        path: Vec<String>,
    },
    /// Archive done tasks older than `auto_archive_days`.
    #[command(name = "auto_archive")]
    AutoArchive {
        #[arg(long)]
        apply: bool,
    },
    /// Write the Markdown export (format 2).
    #[command(name = "export")]
    Export {
        /// Check only; exit non-zero when out of date.
        #[arg(long)]
        check: bool,
        /// Shrink id columns to the current width (reserved for format 2).
        #[arg(long)]
        reflow: bool,
        /// How much of each task's notes to write: `full` (default), `first`
        /// (the head note, keeping any `ai-todo:#N` marker), or `none`.
        #[arg(long)]
        notes: Option<String>,
    },
    /// Print where the export is written.
    #[command(name = "export-path")]
    ExportPath,
    /// Import a format 1/2 Markdown file into an empty project (or --replace).
    #[command(name = "import_markdown")]
    ImportMarkdown {
        /// Path to the Markdown file to import.
        path: PathBuf,
        /// Accept that Markdown cannot restore notes/activity/blockers/merge
        /// history. Required when the file contains note lines (`> `).
        #[arg(long)]
        allow_lossy: bool,
        /// Replace an existing non-empty project.
        #[arg(long)]
        replace: bool,
        /// Report the import (task count) without writing.
        #[arg(long)]
        dry_run: bool,
        /// Refuse to write unless this matches the `plan_token` printed by the
        /// `--dry-run` you reviewed (otherwise PLAN_TOKEN_MISMATCH, exit 2).
        #[arg(long = "plan-token")]
        plan_token: Option<String>,
        /// Confirm applying --replace without a plan token (no effect without --replace).
        #[arg(long)]
        yes: bool,
    },
    /// List old done/archived tasks with long notes eligible for compaction.
    #[command(name = "compact")]
    Compact {
        /// Only tasks whose updated_at is older than this many days.
        #[arg(long)]
        older_than: u32,
        /// Minimum total note characters to report (default 200).
        #[arg(long, default_value_t = 200)]
        min_chars: usize,
        /// Output JSON records instead of Markdown.
        #[arg(long)]
        json: bool,
        /// Maximum candidates to return (default 10; 0 = all).
        #[arg(long, default_value_t = 10)]
        limit: usize,
        /// Number of candidates to skip (for paging).
        #[arg(long, default_value_t = 0)]
        offset: usize,
    },
    /// Replace a task's notes with a summary (original archived in activity_log).
    #[command(name = "compact_apply")]
    CompactApply {
        /// Task id.
        id: String,
        /// Non-empty summary to keep as the only note.
        #[arg(long)]
        summary: String,
        /// Report what would change without writing.
        #[arg(long)]
        dry_run: bool,
        /// Refuse to write unless this matches the plan_token from --dry-run.
        #[arg(long = "plan-token")]
        plan_token: Option<String>,
    },
    /// Restore the original notes of a compacted task.
    #[command(name = "uncompact")]
    Uncompact {
        /// Task id.
        id: String,
        /// Report what would change without writing.
        #[arg(long)]
        dry_run: bool,
        /// Refuse to write unless this matches the plan_token from --dry-run.
        #[arg(long = "plan-token")]
        plan_token: Option<String>,
    },
    /// List candidate duplicate task pairs (archived included by default).
    #[command(name = "duplicates")]
    Duplicates {
        /// Only compare live (non-archived) tasks. Default: archived is
        /// included; `--live-only` compares open tasks only.
        #[arg(long)]
        live_only: bool,
        /// Maximum pairs to print (default: all).
        #[arg(long)]
        limit: Option<usize>,
        /// Minimum combined `score` to report (default 0.50). Lower it to
        /// rescue body-rewritten duplicates that the title*body score suppresses.
        #[arg(long)]
        min_score: Option<f64>,
    },
    /// List open tasks as a JSON snapshot (read-only; for plugins/polling).
    #[command(name = "list")]
    List {
        /// Include every status (done/archived too).
        #[arg(long)]
        all: bool,
        /// Comma-separated statuses (default: todo,in_progress).
        #[arg(long)]
        status: Option<String>,
        /// Truncate titles to this many characters (default 120; 0 = unlimited).
        #[arg(long)]
        max_title: Option<usize>,
        /// Output format: "json" (default), "plain"
        /// (`#id<TAB>status<TAB>title<TAB>id`) or "table".
        #[arg(long)]
        format: Option<String>,
        /// Print {"unchanged":true} when the snapshot matches this etag.
        #[arg(long)]
        etag: Option<String>,
        /// Add source_ref (the `ai-todo:#<id>` marker) from each first note.
        #[arg(long)]
        with_source_ref: bool,
        /// Only tasks that are ready (todo, no open blocker, not deferred).
        /// Intersects the status filter; combine with `--all` for every status.
        #[arg(long)]
        ready: bool,
        /// Only tasks with this tag (exact match). Repeatable; tags AND together.
        #[arg(long = "tag")]
        tags: Vec<String>,
        /// Run a saved view (by name) instead of the filters. Cannot be
        /// combined with --status / --tag / --ready / --all.
        ///
        /// A view query is `key:value` pairs joined by spaces (AND). Keys:
        /// `status` / `tag` / `priority` / `ready` / `blocked`. The older
        /// `is:` / `path:` / `@owner` / `-exclude` / bare word also work.
        #[arg(long)]
        view: Option<String>,
    },
    /// Show one task in full as JSON (read-only; for the update_task pre-step).
    #[command(name = "show")]
    Show {
        /// Task id (a leading `t#` or `#` is allowed).
        id: String,
        /// Accepted for symmetry; the output is always JSON.
        #[arg(long)]
        json: bool,
    },
    /// Map an ai-todo id to its tsumugi id (via the `ai-todo:#<id>` first note).
    #[command(name = "resolve")]
    Resolve {
        /// ai-todo id (`239`, `#239` or `ai-todo:#239`).
        id: String,
    },
    /// Print the next ready task (todo, no open blocker, not deferred).
    #[command(name = "next")]
    Next {
        /// Print the full task record as JSON instead of a plain line.
        #[arg(long)]
        json: bool,
    },
    /// Start a task with an optimistic lock (the sidebar's write path).
    #[command(name = "start_task")]
    StartTask {
        /// Task id (a leading `t#` or `#` is allowed).
        id: String,
        /// The version you read; a mismatch exits 2 without writing.
        #[arg(long)]
        expected_version: i64,
        /// Start even if the task is not ready; requires `--reason`.
        #[arg(long)]
        force: bool,
        /// Why the start is forced (required with `--force`).
        #[arg(long)]
        reason: Option<String>,
        /// Report the verdict without writing.
        #[arg(long)]
        dry_run: bool,
        /// Refuse to write unless this matches the `plan_token` printed by the
        /// `--dry-run` you reviewed (otherwise PLAN_TOKEN_MISMATCH, exit 2).
        #[arg(long = "plan-token")]
        plan_token: Option<String>,
        /// Print one JSON object (also on failure) and exit 2.
        #[arg(long)]
        json: bool,
    },
    /// Complete a task with an optional optimistic lock (the sidebar's write path).
    #[command(name = "complete_task")]
    CompleteTask {
        /// Task id (a leading `t#` or `#` is allowed).
        id: String,
        /// The version you read; a mismatch exits 2 without writing.
        #[arg(long)]
        expected_version: Option<i64>,
        /// Why the work is complete (recorded in the activity log).
        #[arg(long)]
        reason: Option<String>,
        /// Record `commit: <sha>` in a completion note (repeatable). The sha
        /// must be 7-40 lowercase hex; tsumugi never runs git.
        #[arg(long = "commit")]
        commits: Vec<String>,
        /// Report the verdict without writing.
        #[arg(long)]
        dry_run: bool,
        /// Refuse to write unless this matches the `plan_token` printed by the
        /// `--dry-run` you reviewed (otherwise PLAN_TOKEN_MISMATCH, exit 2).
        #[arg(long = "plan-token")]
        plan_token: Option<String>,
        /// Print one JSON object (also on failure) and exit 2.
        #[arg(long)]
        json: bool,
    },
    /// Add a task (the CLI twin of the `add_task` MCP tool).
    #[command(name = "add_task")]
    AddTask {
        /// Short, action-oriented summary of the task.
        title: String,
        /// One of low, medium, high, urgent.
        #[arg(long)]
        priority: Option<String>,
        /// Assignee.
        #[arg(long)]
        assignee: Option<String>,
        /// Tag (repeatable; with or without a leading '#').
        #[arg(long = "tag")]
        tags: Vec<String>,
        /// Print one JSON object with id / display_id / version.
        #[arg(long)]
        json: bool,
        /// Report what would be added without writing. A preview only: the id
        /// and version it would allocate are not printed (add is not planned).
        #[arg(long)]
        dry_run: bool,
        /// Refuse to write unless this matches the `plan_token` printed by the
        /// `--dry-run` you reviewed (otherwise PLAN_TOKEN_MISMATCH, exit 2).
        #[arg(long = "plan-token")]
        plan_token: Option<String>,
    },
    /// Add a subtask under a parent (the CLI twin of the `add_subtask` MCP tool).
    #[command(name = "add_subtask")]
    AddSubtask {
        /// Parent task id.
        parent_id: String,
        /// Short, action-oriented summary of the subtask.
        title: String,
        /// One of low, medium, high, urgent.
        #[arg(long)]
        priority: Option<String>,
        /// Tag (repeatable; with or without a leading '#').
        #[arg(long = "tag")]
        tags: Vec<String>,
        /// Initial status (todo, in_progress, blocked, done, archived).
        #[arg(long)]
        status: Option<String>,
        /// Due date (free text).
        #[arg(long)]
        due: Option<String>,
        /// Assignee.
        #[arg(long)]
        assignee: Option<String>,
        /// Description.
        #[arg(long)]
        description: Option<String>,
        /// First note to attach.
        #[arg(long)]
        note: Option<String>,
        /// Task this subtask is blocked by (repeatable).
        #[arg(long = "blocks")]
        blocks: Vec<String>,
        /// Bypass the duplicate-title guard.
        #[arg(long)]
        force: bool,
        /// Print one JSON object with id / display_id / version.
        #[arg(long)]
        json: bool,
        /// Report what would be added without writing.
        #[arg(long)]
        dry_run: bool,
        /// Refuse to write unless this matches the `plan_token` printed by the
        /// `--dry-run` you reviewed (otherwise PLAN_TOKEN_MISMATCH, exit 2).
        #[arg(long = "plan-token")]
        plan_token: Option<String>,
    },
    /// Update fields on a task (the CLI twin of the `update_task` MCP tool).
    #[command(name = "update_task")]
    UpdateTask {
        /// Task id (a leading `t#` or `#` is allowed).
        id: String,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        description: Option<String>,
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        priority: Option<String>,
        #[arg(long)]
        due: Option<String>,
        #[arg(long)]
        assignee: Option<String>,
        /// Tag to add (repeatable).
        #[arg(long = "add-tag")]
        add_tags: Vec<String>,
        /// Tag to remove (repeatable).
        #[arg(long = "remove-tag")]
        remove_tags: Vec<String>,
        /// Replace the whole tag set (repeatable).
        #[arg(long = "set-tag")]
        set_tags: Vec<String>,
        /// Blocker to add (repeatable).
        #[arg(long = "blockers-add")]
        blockers_add: Vec<String>,
        /// Blocker to remove (repeatable).
        #[arg(long = "blockers-remove")]
        blockers_remove: Vec<String>,
        /// Informational link to add (repeatable).
        #[arg(long = "relates-add")]
        relates_add: Vec<String>,
        /// Informational link to remove (repeatable).
        #[arg(long = "relates-remove")]
        relates_remove: Vec<String>,
        /// Archive this task as superseded by `id`.
        #[arg(long)]
        supersedes: Option<String>,
        /// Re-parent under this task (same project, no cycle). Omit to leave
        /// the parent unchanged.
        #[arg(long = "parent-id")]
        parent_id: Option<String>,
        /// Detach the parent (`parent_id = NULL`).
        #[arg(long = "no-parent")]
        no_parent: bool,
        /// Defer until this UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`).
        #[arg(long = "defer-until")]
        defer_until: Option<String>,
        /// Clear the defer.
        #[arg(long = "no-defer")]
        no_defer: bool,
        /// Append a note.
        #[arg(long)]
        note: Option<String>,
        /// Optimistic-locking guard.
        #[arg(long = "expected-version")]
        expected_version: Option<i64>,
        /// Allow starting a blocked task.
        #[arg(long)]
        force: bool,
        /// Print one JSON object with id / version / summary.
        #[arg(long)]
        json: bool,
        /// Report what would change without writing.
        #[arg(long)]
        dry_run: bool,
        /// Refuse to write unless this matches the `plan_token` printed by the
        /// `--dry-run` you reviewed (otherwise PLAN_TOKEN_MISMATCH, exit 2).
        #[arg(long = "plan-token")]
        plan_token: Option<String>,
    },
    /// Add a note to a task (the CLI twin of the `add_note` MCP tool).
    #[command(name = "add_note")]
    AddNote {
        /// Task id (a leading `t#` or `#` is allowed; zero padding is ignored).
        id: String,
        /// The note body.
        body: String,
        /// Print one JSON object with id / display_id / version.
        #[arg(long)]
        json: bool,
        /// Report what would be added without writing. A preview only: the id
        /// and version it would allocate are not printed (add is not planned).
        #[arg(long)]
        dry_run: bool,
        /// Refuse to write unless this matches the `plan_token` printed by the
        /// `--dry-run` you reviewed (otherwise PLAN_TOKEN_MISMATCH, exit 2).
        #[arg(long = "plan-token")]
        plan_token: Option<String>,
    },
    /// Archive a task with an optimistic lock (the sidebar's long-press).
    #[command(name = "archive_task")]
    ArchiveTask {
        /// Task id (a leading `t#` or `#` is allowed; zero padding is ignored).
        id: String,
        /// The version you read; a mismatch exits 2 without writing.
        #[arg(long)]
        expected_version: i64,
        /// Recorded in the activity log.
        #[arg(long)]
        reason: Option<String>,
        /// Report the verdict without writing.
        #[arg(long)]
        dry_run: bool,
        /// Refuse to write unless this matches the `plan_token` printed by the
        /// `--dry-run` you reviewed (otherwise PLAN_TOKEN_MISMATCH, exit 2).
        #[arg(long = "plan-token")]
        plan_token: Option<String>,
        /// Print one JSON object (also on failure) and exit 2.
        #[arg(long)]
        json: bool,
    },
    /// Move an archived task back to the 'todo' status.
    #[command(name = "unarchive_task")]
    UnarchiveTask {
        /// Task id (a leading `t#` or `#` is allowed; zero padding is ignored).
        id: String,
        /// The version you read; a mismatch exits 2 without writing.
        #[arg(long)]
        expected_version: Option<i64>,
        /// Report the verdict without writing.
        #[arg(long)]
        dry_run: bool,
        /// Refuse to write unless this matches the `plan_token` printed by the
        /// `--dry-run` you reviewed (otherwise PLAN_TOKEN_MISMATCH, exit 2).
        #[arg(long = "plan-token")]
        plan_token: Option<String>,
        /// Print one JSON object (also on failure) and exit 2.
        #[arg(long)]
        json: bool,
    },
    /// Bring the database up to the current schema (with a snapshot first).
    #[command(name = "migrate")]
    Migrate,
    /// Take a manual backup (or list existing backups).
    #[command(name = "backup")]
    Backup {
        #[arg(long)]
        list: bool,
    },
    /// Restore the database from a backup file.
    #[command(name = "restore")]
    Restore {
        file: PathBuf,
        #[arg(long)]
        force: bool,
        /// Show what would be restored (task counts) without writing anything.
        #[arg(long)]
        dry_run: bool,
    },
    /// Read (or clear) the persistent error log.
    #[command(name = "errors")]
    Errors {
        /// Only show records newer than this (`30m`, `24h`, `7d`, or RFC3339).
        #[arg(long)]
        since: Option<String>,
        /// Only show records with this error code.
        #[arg(long)]
        code: Option<String>,
        /// Maximum number of records.
        #[arg(long, default_value_t = 50)]
        limit: usize,
        /// Skip this many records.
        #[arg(long, default_value_t = 0)]
        offset: usize,
        /// Single JSON object.
        #[arg(long)]
        json: bool,
        /// One JSON object per line, ending with a summary.
        #[arg(long)]
        jsonl: bool,
        /// Tab-separated fixed columns.
        #[arg(long)]
        porcelain: bool,
        /// Select/order columns (comma separated).
        #[arg(long, value_delimiter = ',')]
        fields: Vec<String>,
        /// Truncate the log (appends resume afterwards).
        #[arg(long)]
        clear: bool,
    },
    /// Triage the error log by signature.
    #[command(name = "triage")]
    Triage(TriageArgs),
    /// Re-run a recorded failing call (dry-run unless --apply).
    #[command(name = "replay")]
    Replay {
        sig: String,
        #[arg(long)]
        apply: bool,
    },
    /// Diagnose the database, project, and error log.
    #[command(name = "doctor")]
    Doctor {
        /// Apply the safe repairs (id_sort, self-merge, ledger, missing_since).
        #[arg(long)]
        fix: bool,
        /// Also run the (slower) invariant checks. Exits non-zero only for
        /// error-level findings; warnings are reported but exit 0.
        #[arg(long)]
        deep: bool,
        /// Single JSON object.
        #[arg(long)]
        json: bool,
        /// One JSON object per line, ending with a summary.
        #[arg(long)]
        jsonl: bool,
        /// Tab-separated fixed columns.
        #[arg(long)]
        porcelain: bool,
        /// Select/order columns (comma separated).
        #[arg(long, value_delimiter = ',')]
        fields: Vec<String>,
        /// Maximum number of diagnostics.
        #[arg(long)]
        limit: Option<usize>,
        /// Skip this many diagnostics.
        #[arg(long, default_value_t = 0)]
        offset: usize,
    },
    /// Recompute every task's blocked/todo state (recovery; not for routine use).
    #[command(name = "recompute")]
    Recompute {
        /// Recompute all live tasks (the only supported mode).
        #[arg(long)]
        all: bool,
    },
    /// Developer sandbox: run the fixed scenarios against an isolated copy.
    #[cfg(feature = "dev")]
    #[command(name = "sandbox")]
    Sandbox(SandboxArgs),
}

/// `sandbox` arguments (feature `dev`).
#[cfg(feature = "dev")]
#[derive(Debug, Args)]
struct SandboxArgs {
    #[command(subcommand)]
    action: SandboxAction,
}

#[cfg(feature = "dev")]
#[derive(Debug, Subcommand)]
enum SandboxAction {
    /// Run scenarios in a fresh sandbox.
    Run {
        /// Use this database as the source (default: the configured one, else empty).
        #[arg(long)]
        from: Option<PathBuf>,
        /// `short` (default), `all`, or a single scenario name.
        #[arg(long, default_value = "short")]
        scenarios: String,
        /// Keep the sandbox directory even on success.
        #[arg(long)]
        keep: bool,
        /// Run under this directory instead of a fresh temp one.
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Wall-clock budget per scenario, in seconds.
        #[arg(long, default_value_t = 120)]
        timeout_secs: u64,
        /// Extra environment for the child processes (repeatable, `KEY=VALUE`).
        #[arg(long = "env")]
        env: Vec<String>,
    },
    /// Re-run the scenario recorded in a kept sandbox directory.
    Replay {
        dir: PathBuf,
        #[arg(long)]
        from: Option<PathBuf>,
    },
}

#[derive(Debug, Args)]
struct TriageArgs {
    /// Only consider signatures active since this time.
    #[arg(long)]
    since: Option<String>,
    /// Only this error code.
    #[arg(long)]
    code: Option<String>,
    /// Only this tool.
    #[arg(long)]
    tool: Option<String>,
    /// Single JSON object.
    #[arg(long)]
    json: bool,
    /// One JSON object per line, ending with a summary.
    #[arg(long)]
    jsonl: bool,
    /// Tab-separated fixed columns.
    #[arg(long)]
    porcelain: bool,
    /// Select/order columns (comma separated).
    #[arg(long, value_delimiter = ',')]
    fields: Vec<String>,
    /// Maximum number of signatures.
    #[arg(long, default_value_t = 30)]
    limit: usize,
    /// Skip this many signatures.
    #[arg(long, default_value_t = 0)]
    offset: usize,
    #[command(subcommand)]
    action: Option<TriageAction>,
}

#[derive(Debug, Subcommand)]
enum TriageAction {
    /// Show every occurrence of a signature.
    Show {
        sig: String,
        #[arg(long)]
        json: bool,
    },
    /// Mark a signature fixed.
    Resolve {
        sig: String,
        #[arg(long)]
        note: String,
        #[arg(long)]
        test: Option<PathBuf>,
    },
    /// Mark a signature as not worth fixing.
    Wontfix {
        sig: String,
        #[arg(long)]
        note: String,
    },
    /// Export a self-contained Markdown report.
    Export { sig: String },
}

/// Write to stdout, exiting 0 quietly when the reader has closed the pipe.
///
/// `println!` panics on `BrokenPipe` (Rust ignores `SIGPIPE` by default), so a
/// documented example like `tsumugi list --format plain | head -1` would crash.
/// The capture approach avoids a `libc` dependency: on `BrokenPipe` we exit 0,
/// and any other write error is reported on stderr and exits 1.
fn out_write(args: std::fmt::Arguments, newline: bool) {
    use std::io::Write;
    let stdout = std::io::stdout();
    let mut lock = stdout.lock();
    let result = if newline {
        writeln!(lock, "{args}")
    } else {
        write!(lock, "{args}")
    };
    if let Err(err) = result {
        if err.kind() == std::io::ErrorKind::BrokenPipe {
            std::process::exit(0);
        }
        let _ = writeln!(std::io::stderr(), "error: {err}");
        std::process::exit(1);
    }
}

/// `outln!`, but a closed pipe is a clean exit instead of a panic.
macro_rules! outln {
    ($($arg:tt)*) => {
        out_write(format_args!($($arg)*), true)
    };
}

/// `out!`, but a closed pipe is a clean exit instead of a panic.
macro_rules! out {
    ($($arg:tt)*) => {
        out_write(format_args!($($arg)*), false)
    };
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    // The sandbox manages its own isolated database and must not touch the real
    // one: skip legacy migration, the write lock, and `migrate` entirely.
    #[cfg(feature = "dev")]
    if matches!(&cli.command, Some(Command::Sandbox(_))) {
        if let Some(Command::Sandbox(args)) = cli.command {
            return run_sandbox(args);
        }
    }

    let explicit_db =
        cli.db.is_some() || config::env_first(&["TSUMUGI_DB", "OPENCODE_TODO_DB"]).is_some();
    if let Some(message) = tsumugi::legacy::migrate_legacy_default(explicit_db)? {
        eprintln!("{message}");
    }

    let db_path = cli.db.clone().unwrap_or_else(config::db_path);
    match &cli.command {
        Some(Command::Backup { .. })
        | Some(Command::Restore { .. })
        | Some(Command::Errors { .. })
        | Some(Command::Triage(_)) => {}
        Some(Command::Migrate) => {
            let _guard = tsumugi::migrate::lock_for_write(&db_path, cli.force)?;
            run_migration(&db_path, cli.no_backup)?;
        }
        _ => run_migration(&db_path, cli.no_backup)?,
    }

    match cli.command {
        None | Some(Command::Serve) => serve(cli.root, cli.db),
        Some(command) => run_command(command, cli.root.as_deref(), cli.db),
    }
}

/// Run `ensure_current`, exiting 2 on a rolled-back or failed migration.
fn run_migration(db_path: &Path, no_backup: bool) -> anyhow::Result<()> {
    match tsumugi::migrate::ensure_current(db_path, no_backup)? {
        tsumugi::migrate::MigrateOutcome::Restored { from, version } => {
            eprintln!("restored from {} (version {version})", from.display());
            std::process::exit(2);
        }
        tsumugi::migrate::MigrateOutcome::Failed { message } => {
            eprintln!("error: {message}");
            std::process::exit(2);
        }
        _ => {}
    }
    Ok(())
}

fn serve(root: Option<String>, db_path: Option<PathBuf>) -> anyhow::Result<()> {
    let db = db_path.clone().unwrap_or_else(config::db_path);
    // Record panics and trim the error log once at startup.
    let logger = tsumugi::errors::Logger::from_env();
    let _ = logger.retain();
    tsumugi::errors::install_panic_hook(logger);
    // Hold a shared server lock so a concurrent migrate/restore is refused.
    let _server_lock = tsumugi::migrate::hold_server_lock(&db)?;
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async {
        let server = TodoServer::new(root, db_path)?;
        let service = rmcp::ServiceExt::serve(server, rmcp::transport::stdio()).await?;
        service.waiting().await?;
        Ok::<(), anyhow::Error>(())
    })
}

/// Open the store and resolve the active project.
fn open(
    root_override: Option<&str>,
    db_path: Option<PathBuf>,
) -> anyhow::Result<(Store, Config, PathBuf, i64)> {
    let path = db_path.unwrap_or_else(config::db_path);
    let store = Store::new(db::connect(&path)?);
    let config = Config::load();
    let cwd = std::env::current_dir()?;
    let home = config::home_dir();
    let (root, reason) = project::resolve_project_root(root_override, &cwd, &home, &config);
    let project_id = store.ensure_project(&root.to_string_lossy(), None)?;
    if reason == Reason::Cwd {
        eprintln!("note: no project marker found; using {}", root.display());
    }
    Ok((store, config, root, project_id))
}

fn run_command(
    command: Command,
    root_override: Option<&str>,
    db_path: Option<PathBuf>,
) -> anyhow::Result<()> {
    match command {
        Command::Sync {
            apply,
            staged,
            full,
            path,
        } => {
            let (store, config, root, project_id) = open(root_override, db_path)?;
            let from = if staged { "staged" } else { "HEAD" };
            let paths = if path.is_empty() {
                None
            } else {
                Some(path.as_slice())
            };
            let dry_run =
                tsumugi::plan::resolve_dry_run(apply, None).map_err(|e| anyhow::anyhow!(e))?;
            let rendered = ops::sync(
                &store, project_id, &root, &config, from, staged, dry_run, paths, full,
            )?;
            outln!("{rendered}");
        }
        Command::AutoArchive { apply } => {
            let (store, config, _root, project_id) = open(root_override, db_path)?;
            let dry_run =
                tsumugi::plan::resolve_dry_run(apply, None).map_err(|e| anyhow::anyhow!(e))?;
            let rendered = ops::auto_archive(&store, project_id, &config, dry_run)?;
            outln!("{rendered}");
        }
        Command::Export {
            check,
            reflow,
            notes,
        } => {
            let (store, config, root, project_id) = open(root_override, db_path)?;
            let notes = match tsumugi::export::NotesMode::parse(notes.as_deref()) {
                Ok(mode) => mode,
                Err(message) => {
                    eprintln!("error: VALIDATION: {message}");
                    std::process::exit(2);
                }
            };
            let outcome = tsumugi::export::export_markdown_with(
                &store, project_id, &root, &config, check, reflow, notes,
            )?;
            if check {
                if outcome.changed {
                    eprintln!("out of date: {}", outcome.path.display());
                    std::process::exit(1);
                }
            } else {
                let note = if outcome.migrated {
                    " (migrated: format 1 -> 2)"
                } else {
                    ""
                };
                outln!(
                    "{} {}{}",
                    if outcome.changed {
                        "wrote"
                    } else {
                        "unchanged"
                    },
                    outcome.path.display(),
                    note
                );
            }
        }
        Command::ExportPath => {
            let (_store, config, root, _project_id) = open(root_override, db_path)?;
            outln!("{}", ops::export_path(Path::new(&root), &config).display());
        }
        Command::ImportMarkdown {
            path,
            allow_lossy,
            replace,
            dry_run,
            plan_token: expected_token,
            yes,
        } => {
            let (store, _config, _root, project_id) = open(root_override, db_path)?;
            if replace && !dry_run && expected_token.is_none() && !yes {
                eprintln!(
                    "error: VALIDATION: {}",
                    tsumugi::export::REPLACE_CONFIRM_MESSAGE
                );
                std::process::exit(2);
            }
            let validation_error = |err: &anyhow::Error| -> String {
                let mut text = err.to_string();
                while let Some(rest) = text.strip_prefix("error: ") {
                    text = rest.to_string();
                }
                text
            };
            if dry_run || expected_token.is_some() {
                let preview = match tsumugi::export::preview_import(
                    &store,
                    project_id,
                    &path,
                    allow_lossy,
                    replace,
                ) {
                    Ok(preview) => preview,
                    Err(err) => {
                        eprintln!("error: VALIDATION: {}", validation_error(&err));
                        std::process::exit(2);
                    }
                };
                let lines = preview.summary_lines(&path.display().to_string());
                let tasks = store.list_tasks(project_id, None, None, true, None, true)?;
                let versions: Vec<i64> = tasks.iter().map(|task| task.version).collect();
                let body = format!(
                    "import_markdown\u{1f}{}\u{1f}{allow_lossy}\u{1f}{replace}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}",
                    path.display(),
                    preview.count,
                    preview.has_notes,
                    preview.existing,
                    lines.join("\n")
                );
                let token = plan_token(project_id, &versions, &body);
                if dry_run {
                    for line in &lines {
                        outln!("{line}");
                    }
                    outln!("plan_token: {token}");
                    return Ok(());
                }
                verify_plan_token(&expected_token, &token);
            }
            match tsumugi::export::import_markdown(&store, project_id, &path, allow_lossy, replace)
            {
                Ok(message) => outln!("{message}"),
                Err(err) => {
                    eprintln!("error: VALIDATION: {}", validation_error(&err));
                    std::process::exit(2);
                }
            }
        }
        Command::Compact {
            older_than,
            min_chars,
            json,
            limit,
            offset,
        } => {
            let (store, _config, _root, project_id) = open(root_override, db_path)?;
            let cutoff = (chrono::Utc::now() - chrono::Duration::days(older_than as i64))
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
            let page = match store.compact_page(project_id, &cutoff, min_chars, limit, offset) {
                Ok(page) => page,
                Err(err) => fail_coded(err),
            };
            if json {
                let records: Vec<tsumugi::output::Record> = page
                    .records
                    .iter()
                    .map(|c| {
                        use serde_json::Value;
                        tsumugi::output::record(vec![
                            ("id", Value::from(c.id.clone())),
                            ("title", Value::from(c.title.clone())),
                            ("status", Value::from(c.status.clone())),
                            ("updated_at", Value::from(c.updated_at.clone())),
                            ("note_count", Value::from(c.note_count)),
                            ("chars", Value::from(c.chars)),
                            ("body", Value::from(c.body.clone())),
                        ])
                    })
                    .collect();
                outln!(
                    "{}",
                    tsumugi::output::render(
                        tsumugi::output::Mode::Json,
                        &records,
                        page.total,
                        page.truncated,
                        &[],
                    )
                );
            } else if page.total == 0 {
                outln!("No compaction candidates.");
            } else {
                outln!(
                    "# compaction candidates: total={}, offset={}, shown={}, truncated={} (older than {} day(s), min {} chars)",
                    page.total,
                    offset,
                    page.records.len(),
                    page.truncated,
                    older_than,
                    min_chars
                );
                for c in &page.records {
                    outln!(
                        "\n## #{} [{}] {} (updated {}, {} note(s), {} chars)",
                        c.id,
                        c.status,
                        c.title,
                        c.updated_at,
                        c.note_count,
                        c.chars
                    );
                    outln!("{}", c.body);
                }
                if page.truncated {
                    outln!("\n_more candidates exist; pass --offset to page._");
                }
            }
        }
        Command::CompactApply {
            id,
            summary,
            dry_run,
            plan_token: expected_token,
        } => {
            let (store, _config, _root, project_id) = open(root_override, db_path)?;
            let id = tsumugi::id::clean(&id);
            if dry_run || expected_token.is_some() {
                let plan = match store.compact_plan(project_id, &id, &summary) {
                    Ok(plan) => plan,
                    Err(err) => fail_coded(err),
                };
                let lines = vec![format!(
                    "dry-run: would compact #{}: {} note(s) ({} chars) -> summary ({} chars)",
                    plan.id, plan.notes, plan.old_chars, plan.summary_chars
                )];
                let versions: Vec<i64> = store
                    .task_states(project_id, std::slice::from_ref(&id))
                    .map_err(|e| anyhow::anyhow!(e))?
                    .iter()
                    .map(|state| state.version)
                    .collect();
                let body = format!(
                    "compact_apply\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}",
                    plan.id,
                    tsumugi::hash::sha256_hex(plan.summary.as_bytes()),
                    plan.notes,
                    plan.old_chars,
                    lines.join("\n")
                );
                let token = plan_token(project_id, &versions, &body);
                if dry_run {
                    for line in &lines {
                        outln!("{line}");
                    }
                    outln!("plan_token: {token}");
                    return Ok(());
                }
                verify_plan_token(&expected_token, &token);
            }
            match store.compact_apply(project_id, &id, &summary) {
                Ok(outcome) => outln!(
                    "compacted #{}: {} note(s) ({} chars) -> summary ({} chars)",
                    outcome.id,
                    outcome.notes,
                    outcome.old_chars,
                    outcome.summary_chars
                ),
                Err(err) => fail_coded(err),
            }
        }
        Command::Uncompact {
            id,
            dry_run,
            plan_token: expected_token,
        } => {
            let (store, _config, _root, project_id) = open(root_override, db_path)?;
            let id = tsumugi::id::clean(&id);
            if dry_run || expected_token.is_some() {
                let plan = match store.uncompact_plan(project_id, &id) {
                    Ok(plan) => plan,
                    Err(err) => fail_coded(err),
                };
                let lines = vec![format!(
                    "dry-run: would uncompact #{}: restore {} note(s) ({} chars)",
                    plan.id, plan.notes, plan.chars
                )];
                let versions: Vec<i64> = store
                    .task_states(project_id, std::slice::from_ref(&id))
                    .map_err(|e| anyhow::anyhow!(e))?
                    .iter()
                    .map(|state| state.version)
                    .collect();
                let body = format!(
                    "uncompact\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}",
                    plan.id,
                    plan.notes,
                    plan.chars,
                    lines.join("\n")
                );
                let token = plan_token(project_id, &versions, &body);
                if dry_run {
                    for line in &lines {
                        outln!("{line}");
                    }
                    outln!("plan_token: {token}");
                    return Ok(());
                }
                verify_plan_token(&expected_token, &token);
            }
            match store.uncompact(project_id, &id) {
                Ok(outcome) => outln!(
                    "uncompacted #{}: restored {} note(s) ({} chars)",
                    outcome.id,
                    outcome.notes,
                    outcome.chars
                ),
                Err(err) => fail_coded(err),
            }
        }
        Command::Duplicates {
            live_only,
            limit,
            min_score,
        } => {
            let (store, _config, _root, project_id) = open(root_override, db_path)?;
            let cfg = tsumugi::similarity::SimConfig::default();
            let threshold = min_score.unwrap_or(cfg.suggest_threshold);
            if !threshold.is_finite() || !(0.0..=1.0).contains(&threshold) {
                eprintln!("error: VALIDATION: --min-score must be a number between 0 and 1");
                std::process::exit(2);
            }
            // Compute every pair so the reported total is exact; `--limit` only
            // trims what is printed.
            let all = store.find_duplicates(project_id, &cfg, threshold, usize::MAX, !live_only)?;
            let total = all.len();
            if total == 0 {
                outln!("No duplicate candidates.");
            } else {
                let shown = limit.map_or(total, |n| n.min(total));
                for p in &all[..shown] {
                    let body = p
                        .body_sim
                        .map_or_else(|| "-".to_string(), |v| format!("{v:.2}"));
                    outln!(
                        "score={:.2} title_sim={:.2} body_sim={} bonus={:.2}  #{} <-> #{}",
                        p.score,
                        p.title_sim,
                        body,
                        p.bonus,
                        p.a,
                        p.b
                    );
                }
                if shown < total {
                    outln!("{shown} pairs (limited from {total})");
                } else {
                    outln!("{total} pairs (all)");
                }
            }
        }
        Command::List {
            all,
            status,
            max_title,
            format,
            etag,
            with_source_ref,
            ready,
            tags,
            view,
        } => {
            let (store, _config, root, project_id) = open(root_override, db_path)?;
            let format = format.as_deref().unwrap_or("json");
            if format != "json" && format != "plain" && format != "table" {
                eprintln!(
                    "error: VALIDATION: unknown format {format:?} (use json, plain or table)"
                );
                std::process::exit(2);
            }
            // A view carries its own predicates, so mixing it with the filters
            // would be ambiguous; refuse instead of silently ignoring one.
            if view.is_some() && (all || status.is_some() || ready || !tags.is_empty()) {
                eprintln!(
                    "error: OUTPUT_MODE_CONFLICT: --view cannot be combined with --status/--tag/--ready/--all; remove one"
                );
                std::process::exit(2);
            }
            // `--all` already means every status; combining it with `--status`
            // silently dropped the explicit filter before. Refuse instead.
            if all && status.is_some() {
                eprintln!(
                    "error: OUTPUT_MODE_CONFLICT: --all and --status cannot be combined; \
                     remove --all or remove --status (--all を外すか --status を外してください)"
                );
                std::process::exit(2);
            }
            let statuses: Vec<String> = if all {
                ["todo", "in_progress", "blocked", "done", "archived"]
                    .iter()
                    .map(|s| s.to_string())
                    .collect()
            } else if let Some(spec) = &status {
                let mut out = Vec::new();
                for part in spec.split(',') {
                    let part = part.trim();
                    if part.is_empty() {
                        continue;
                    }
                    match tsumugi::models::Status::parse(part) {
                        Ok(s) => out.push(s.as_str().to_string()),
                        Err(_) => {
                            eprintln!("error: INVALID_STATUS: {part:?}");
                            std::process::exit(2);
                        }
                    }
                }
                // `--status ","` (all segments empty) is a user error, not an
                // empty filter that silently returns every row.
                if out.is_empty() {
                    eprintln!("error: INVALID_STATUS: {spec:?} (no status names)");
                    std::process::exit(2);
                }
                out
            } else {
                vec!["todo".to_string(), "in_progress".to_string()]
            };

            let tag_filters: Vec<String> = tags
                .iter()
                .map(|tag| tsumugi::store::normalise_tag(tag))
                .filter(|tag| !tag.is_empty())
                .collect();
            let now = tsumugi::models::now_iso();
            let rows: Vec<tsumugi::store::ListRow> = match &view {
                Some(view) => {
                    let query = match store.view_get(project_id, view)? {
                        Some(query) => query,
                        None => {
                            eprintln!("error: NOT_FOUND: no saved view named {view:?}");
                            std::process::exit(2);
                        }
                    };
                    tsumugi::ops::run_view(&store, project_id, &query)?
                        .iter()
                        .map(|task| tsumugi::store::ListRow {
                            id: task.id.clone(),
                            title: task.title.clone(),
                            status: task.status.clone(),
                            priority: task.priority.clone(),
                            assignee: task.assignee.clone(),
                            tags: task.tags.clone(),
                            blocked: store
                                .is_blocked(project_id, &task.id, &now)
                                .unwrap_or(false),
                            deferred: task.defer_until.is_some(),
                            version: task.version,
                        })
                        .collect()
                }
                None => store.list_rows(project_id, &statuses, &now, ready, &tag_filters)?,
            };

            // Deterministic etag: project + filter + the full rows (no time,
            // no randomness, no process state). The filter (status, ready,
            // tags) is part of the hash, so a filter change changes the etag.
            // `--max-title` is display-only.
            let canonical = format!(
                "{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}",
                root.display(),
                statuses.join(","),
                if ready { "ready" } else { "any" },
                tag_filters.join(","),
                view.as_deref().unwrap_or(""),
                serde_json::to_string(&rows).unwrap_or_default()
            );
            let computed = tsumugi::hash::sha256_hex(canonical.as_bytes());
            if etag.as_deref() == Some(computed.as_str()) {
                outln!("{{\"unchanged\":true}}");
                return Ok(());
            }

            let max = max_title.unwrap_or(120);

            if format == "plain" {
                for r in &rows {
                    let (title, _) = tsumugi::formatting::truncate_title(&r.title, max);
                    let title = title.replace(['\t', '\n', '\r'], " ");
                    // `B` = blocked, `D` = deferred (both = `BD`), empty otherwise.
                    let mut flags = String::new();
                    if r.blocked {
                        flags.push('B');
                    }
                    if r.deferred {
                        flags.push('D');
                    }
                    // The raw id is the last column, so `awk -F'\t' '{print $NF}'`
                    // recovers it. The title has no tabs (collapsed above).
                    outln!(
                        "{}\t{}\t{}\t{}\t{}",
                        tsumugi::id::display_id(&r.id),
                        r.status,
                        flags,
                        title,
                        r.id
                    );
                }
                return Ok(());
            }

            if format == "table" {
                // Aligned columns: ID / status / priority / blocked / title.
                // Widths are the max cell (header included); the title is
                // already capped by `--max-title`, so no column grows without
                // bound. `blocked` is `*` or empty.
                let headers: [String; 5] =
                    ["ID", "status", "priority", "blocked", "title"].map(str::to_string);
                let cells: Vec<[String; 5]> = rows
                    .iter()
                    .map(|r| {
                        let (title, _) = tsumugi::formatting::truncate_title(&r.title, max);
                        [
                            tsumugi::id::display_id(&r.id),
                            r.status.clone(),
                            r.priority.clone(),
                            if r.blocked {
                                "*".to_string()
                            } else {
                                String::new()
                            },
                            title.replace(['\t', '\n', '\r'], " "),
                        ]
                    })
                    .collect();
                let mut widths = [0usize; 5];
                for (i, h) in headers.iter().enumerate() {
                    widths[i] = h.chars().count();
                }
                for row in &cells {
                    for (i, cell) in row.iter().enumerate() {
                        widths[i] = widths[i].max(cell.chars().count());
                    }
                }
                let render = |row: &[String; 5]| {
                    row.iter()
                        .enumerate()
                        .map(|(i, c)| format!("{c:<width$}", width = widths[i]))
                        .collect::<Vec<_>>()
                        .join("  ")
                        .trim_end()
                        .to_string()
                };
                outln!("{}", render(&headers));
                outln!(
                    "{}",
                    widths
                        .iter()
                        .map(|w| "-".repeat(*w))
                        .collect::<Vec<_>>()
                        .join("  ")
                );
                for row in &cells {
                    outln!("{}", render(row));
                }
                return Ok(());
            }

            let tasks: Vec<serde_json::Value> = rows
                .iter()
                .map(|r| {
                    let (title, truncated) = tsumugi::formatting::truncate_title(&r.title, max);
                    let mut obj = serde_json::json!({
                        "id": r.id,
                        "display_id": tsumugi::id::display_id(&r.id),
                        "title": title,
                        "status": r.status,
                        "priority": r.priority,
                        "assignee": r.assignee,
                        "tags": r.tags,
                        "blocked": r.blocked,
                        "version": r.version,
                    });
                    if truncated {
                        obj["title_truncated"] = serde_json::Value::Bool(true);
                    }
                    if with_source_ref {
                        if let Ok(Some(source_ref)) = store.source_ref(project_id, &r.id) {
                            obj["source_ref"] = serde_json::Value::from(source_ref);
                        }
                    }
                    obj
                })
                .collect();
            let envelope = serde_json::json!({
                "project": root.display().to_string(),
                "total": tasks.len(),
                "etag": computed,
                "tasks": tasks,
            });
            outln!("{}", serde_json::to_string(&envelope)?);
        }
        Command::Show { id, json: _ } => {
            let (store, _config, root, project_id) = open(root_override, db_path)?;
            let id = tsumugi::id::clean(&id);
            let value = match tsumugi::ops::task_detail_json(
                &store,
                project_id,
                &root.display().to_string(),
                &id,
            )? {
                Some(value) => value,
                None => {
                    eprintln!("error: NOT_FOUND: task {id:?}");
                    std::process::exit(2);
                }
            };
            outln!("{}", serde_json::to_string(&value)?);
        }
        Command::Resolve { id } => {
            let (store, _config, _root, project_id) = open(root_override, db_path)?;
            let raw = id.trim();
            let raw = raw.strip_prefix("ai-todo:").unwrap_or(raw);
            // The same normalisation as `show`, so `resolve 0239` and
            // `resolve 239` agree.
            let raw = tsumugi::id::clean(raw);
            match store.resolve_ai_todo(project_id, &raw)? {
                Some(task_id) => outln!("{task_id}"),
                None => {
                    eprintln!("error: NOT_FOUND: ai-todo id {raw:?}");
                    std::process::exit(2);
                }
            }
        }
        Command::Next { json } => {
            let (store, _config, root, project_id) = open(root_override, db_path)?;
            let now = tsumugi::models::now_iso();
            let rows = store.list_rows(project_id, &["todo".to_string()], &now, true, &[])?;
            let Some(row) = rows.into_iter().next() else {
                // Nothing to do: no line, exit 1 so `tsumugi next || ...` works.
                if json {
                    outln!(
                        "{}",
                        serde_json::json!({
                            "project": root.display().to_string(),
                            "task": serde_json::Value::Null,
                        })
                    );
                }
                std::process::exit(1);
            };
            if json {
                let value = tsumugi::ops::task_detail_json(
                    &store,
                    project_id,
                    &root.display().to_string(),
                    &row.id,
                )?;
                outln!("{}", value.unwrap_or(serde_json::Value::Null));
            } else {
                let title = row.title.replace(['\t', '\n', '\r'], " ");
                outln!(
                    "{}\t{}\t{}\t{}",
                    tsumugi::id::display_id(&row.id),
                    row.status,
                    title,
                    row.id
                );
            }
        }
        Command::StartTask {
            id,
            expected_version,
            force,
            reason,
            dry_run,
            plan_token: expected_token,
            json,
        } => {
            let (store, _config, _root, project_id) = open(root_override, db_path)?;
            let id = tsumugi::id::clean(&id);
            // A `--plan-token` apply must replan to compare, so both paths run
            // the same read-only check.
            if dry_run || expected_token.is_some() {
                let verdict = store.check_start(
                    project_id,
                    &id,
                    force,
                    reason.as_deref(),
                    Some(expected_version),
                )?;
                match verdict {
                    tsumugi::store::StartCheck::Ready { from_status, why } => {
                        let codes = why.iter().map(|w| w.code).collect::<Vec<_>>().join(",");
                        let reason_hash =
                            tsumugi::hash::sha256_hex(reason.as_deref().unwrap_or("").as_bytes());
                        let body = format!(
                            "start_task\u{1f}{id}\u{1f}{from_status}\u{1f}{expected_version}\u{1f}{force}\u{1f}{codes}\u{1f}{reason_hash}"
                        );
                        let token = plan_token(project_id, &[expected_version], &body);
                        if dry_run {
                            if json {
                                outln!(
                                    "{}",
                                    serde_json::json!({
                                        "dry_run": true,
                                        "id": id,
                                        "would": "in_progress",
                                        "from_status": from_status,
                                        "force": force,
                                        "why": why,
                                        "plan_token": token,
                                    })
                                );
                            } else {
                                outln!(
                                    "dry-run: would start #{id} ({from_status} -> in_progress, version {expected_version})"
                                );
                                for w in &why {
                                    outln!("  overriding: {}", w.code);
                                }
                                outln!("plan_token: {token}");
                            }
                            return Ok(());
                        }
                        verify_plan_token(&expected_token, &token);
                    }
                    other => start_check_failure(&id, other, json),
                }
            }
            match store.start_task_versioned(
                project_id,
                &id,
                force,
                reason.as_deref(),
                Some(expected_version),
            )? {
                tsumugi::store::StartOutcome::Started(task) => {
                    if json {
                        outln!(
                            "{}",
                            serde_json::json!({
                                "id": task.id,
                                "status": task.status,
                                "version": task.version,
                            })
                        );
                    } else {
                        outln!(
                            "Started task #{} (status {}, version {}).",
                            task.id,
                            task.status,
                            task.version
                        );
                    }
                }
                other => start_outcome_failure(&id, other, json),
            }
        }
        Command::CompleteTask {
            id,
            expected_version,
            reason,
            commits,
            dry_run,
            plan_token: expected_token,
            json,
        } => {
            let (store, _config, _root, project_id) = open(root_override, db_path)?;
            let id = tsumugi::id::clean(&id);
            for commit in &commits {
                if !valid_commit(commit) {
                    eprintln!("error: VALIDATION: --commit {commit:?} must be 7-40 lowercase hex");
                    std::process::exit(2);
                }
            }
            // The completion note: the reason first, then one `commit:` line
            // per sha. Only written when `--commit` is given, so the
            // note-less behaviour is unchanged otherwise.
            let note_body = if commits.is_empty() {
                None
            } else {
                let mut body = String::new();
                if let Some(reason) = reason.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
                    body.push_str(reason);
                    body.push('\n');
                }
                for commit in &commits {
                    body.push_str(&format!("commit: {commit}\n"));
                }
                Some(body.trim_end().to_string())
            };
            if dry_run || expected_token.is_some() {
                match store.check_complete(project_id, &id, expected_version)? {
                    tsumugi::store::CompleteOutcome::Completed { .. } => {
                        let version = store.get_task(project_id, &id)?.map(|t| t.version);
                        let body = format!(
                            "complete_task\u{1f}{id}\u{1f}{}\u{1f}{}\u{1f}{}",
                            version.unwrap_or(0),
                            reason.as_deref().unwrap_or(""),
                            commits.join(",")
                        );
                        let versions: Vec<i64> = version.into_iter().collect();
                        let token = plan_token(project_id, &versions, &body);
                        if dry_run {
                            if json {
                                outln!(
                                    "{}",
                                    serde_json::json!({
                                        "dry_run": true,
                                        "id": id,
                                        "would": "done",
                                        "version": versions.first(),
                                        "commits": commits,
                                        "plan_token": token,
                                    })
                                );
                            } else if let Some(body) = &note_body {
                                outln!("dry-run: would complete #{id} (now done)");
                                outln!("dry-run: would add note:\n{body}");
                                outln!("plan_token: {token}");
                            } else {
                                outln!("dry-run: would complete #{id} (now done)");
                                outln!("plan_token: {token}");
                            }
                            return Ok(());
                        }
                        verify_plan_token(&expected_token, &token);
                    }
                    other => complete_failure(other, json),
                }
            }
            match store.complete_task_versioned(
                project_id,
                &id,
                false,
                reason.as_deref(),
                expected_version,
            )? {
                tsumugi::store::CompleteOutcome::Completed { affected } => {
                    // The note is part of the completion, so it lands
                    // before the version is read back.
                    if let Some(body) = &note_body {
                        store.add_note(project_id, &id, body)?;
                    }
                    let task = store.get_task(project_id, &id)?;
                    let (status, version) = task
                        .map(|t| (t.status, t.version))
                        .unwrap_or_else(|| ("done".to_string(), 0));
                    if json {
                        outln!(
                            "{}",
                            serde_json::json!({
                                "id": id,
                                "status": status,
                                "version": version,
                                "affected": affected,
                                "commits": commits,
                            })
                        );
                    } else {
                        outln!(
                            "Completed {affected} task(s) (#{id} now {status}, version {version})."
                        );
                    }
                }
                other => complete_failure(other, json),
            }
        }
        Command::AddTask {
            title,
            priority,
            assignee,
            tags,
            json,
            dry_run,
            plan_token: expected_token,
        } => {
            let (store, _config, _root, project_id) = open(root_override, db_path)?;
            if title.trim().is_empty() {
                eprintln!("error: VALIDATION: title must not be empty");
                std::process::exit(2);
            }
            if let Some(value) = &priority {
                if let Err(message) = tsumugi::models::Priority::parse(value) {
                    eprintln!("error: VALIDATION: {message}");
                    std::process::exit(2);
                }
            }
            // The same duplicate guard the MCP tool uses (no `--force` here).
            if let Some(existing) = store.lookup_alias(project_id, &title)? {
                eprintln!("error: DUPLICATE: duplicate of #{existing}");
                std::process::exit(2);
            }
            if dry_run || expected_token.is_some() {
                // `add` has no target version; the inputs (and the absence of a
                // duplicate, checked above) are the whole plan.
                let body = format!(
                    "add_task\u{1f}{title}\u{1f}{}\u{1f}{}\u{1f}{}",
                    priority.as_deref().unwrap_or(""),
                    tags.join(","),
                    assignee.as_deref().unwrap_or("")
                );
                let token = plan_token(project_id, &[], &body);
                if dry_run {
                    if json {
                        outln!(
                            "{}",
                            serde_json::json!({
                                "dry_run": true,
                                "would": "add_task",
                                "title": title,
                                "priority": priority,
                                "assignee": assignee,
                                "tags": tags,
                                "plan_token": token,
                            })
                        );
                    } else {
                        let assignee_note = assignee
                            .as_deref()
                            .map(|value| format!(", assignee {value:?}"))
                            .unwrap_or_default();
                        outln!(
                            "dry-run: would add {:?} (priority {}, tags {:?}{assignee_note})",
                            title,
                            priority.as_deref().unwrap_or("medium"),
                            tags
                        );
                        outln!("plan_token: {token}");
                    }
                    return Ok(());
                }
                verify_plan_token(&expected_token, &token);
            }
            let task = store.add_task(
                project_id,
                &title,
                None,
                None,
                priority.as_deref(),
                None,
                assignee.as_deref(),
                &tags,
                None,
                None,
                None,
            )?;
            if json {
                outln!(
                    "{}",
                    serde_json::json!({
                        "id": task.id,
                        "display_id": tsumugi::id::display_id(&task.id),
                        "version": task.version,
                    })
                );
            } else {
                outln!(
                    "Added task {} (version {}).",
                    tsumugi::id::display_id(&task.id),
                    task.version
                );
            }
        }
        Command::AddSubtask {
            parent_id,
            title,
            priority,
            tags,
            status,
            due,
            assignee,
            description,
            note,
            blocks,
            force,
            json,
            dry_run,
            plan_token: expected_token,
        } => {
            let (store, _config, _root, project_id) = open(root_override, db_path)?;
            if title.trim().is_empty() {
                eprintln!("error: VALIDATION: title must not be empty");
                std::process::exit(2);
            }
            if let Some(value) = &priority {
                if let Err(message) = tsumugi::models::Priority::parse(value) {
                    eprintln!("error: VALIDATION: {message}");
                    std::process::exit(2);
                }
            }
            if let Some(value) = &status {
                if let Err(message) = tsumugi::models::Status::parse(value) {
                    eprintln!("error: VALIDATION: {message}");
                    std::process::exit(2);
                }
            }
            let parent = tsumugi::id::clean(&parent_id);
            // The parent must exist. Checked before the dry-run branch so both
            // paths return the same code (NOT_FOUND).
            if store.task_state(project_id, &parent)?.is_none() {
                eprintln!("error: NOT_FOUND: parent task {parent:?} not found");
                std::process::exit(2);
            }
            if !force {
                if let Some(existing) = store.lookup_alias(project_id, &title)? {
                    eprintln!("error: DUPLICATE: duplicate of #{existing}");
                    std::process::exit(2);
                }
            }
            let blocks: Vec<String> = blocks.iter().map(|b| tsumugi::id::clean(b)).collect();
            // Parent state and blockers are checked before the preview too so
            // dry-run fails with the same code as the write.
            if let Err(err) = store.validate_add_inputs(project_id, Some(&parent), &blocks) {
                eprintln!("error: {err}");
                std::process::exit(2);
            }
            if dry_run || expected_token.is_some() {
                // The parent and every blocker are the inputs; their versions
                // are the state the dry-run saw.
                let mut versions = Vec::new();
                if let Some(version) = store.get_task(project_id, &parent)?.map(|t| t.version) {
                    versions.push(version);
                }
                for blocker in &blocks {
                    versions.push(
                        store
                            .get_task(project_id, blocker)?
                            .map(|t| t.version)
                            .unwrap_or(-1),
                    );
                }
                let body = format!(
                    "add_subtask\u{1f}{parent}\u{1f}{title}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}",
                    priority.as_deref().unwrap_or(""),
                    tags.join(","),
                    status.as_deref().unwrap_or(""),
                    due.as_deref().unwrap_or(""),
                    assignee.as_deref().unwrap_or(""),
                    tsumugi::hash::sha256_hex(description.as_deref().unwrap_or("").as_bytes()),
                    tsumugi::hash::sha256_hex(note.as_deref().unwrap_or("").as_bytes()),
                    blocks.join(","),
                    force
                );
                let token = plan_token(project_id, &versions, &body);
                if dry_run {
                    if json {
                        outln!(
                            "{}",
                            serde_json::json!({
                                "dry_run": true,
                                "would": "add_subtask",
                                "parent_id": parent,
                                "title": title,
                                "priority": priority,
                                "tags": tags,
                                "blocks": blocks,
                                "plan_token": token,
                            })
                        );
                    } else {
                        outln!(
                            "dry-run: would add subtask {:?} under #{} (priority {}, tags {:?})",
                            title,
                            parent,
                            priority.as_deref().unwrap_or("medium"),
                            tags
                        );
                        outln!("plan_token: {token}");
                    }
                    return Ok(());
                }
                verify_plan_token(&expected_token, &token);
            }
            let task = store.add_task_with_blockers(
                project_id,
                &title,
                description.as_deref(),
                status.as_deref(),
                priority.as_deref(),
                due.as_deref(),
                assignee.as_deref(),
                &tags,
                Some(parent.as_str()),
                note.as_deref(),
                None,
                &blocks,
            )?;
            if json {
                outln!(
                    "{}",
                    serde_json::json!({
                        "id": task.id,
                        "display_id": tsumugi::id::display_id(&task.id),
                        "version": task.version,
                    })
                );
            } else {
                outln!(
                    "Added subtask {} (version {}).",
                    tsumugi::id::display_id(&task.id),
                    task.version
                );
            }
        }
        Command::UpdateTask {
            id,
            title,
            description,
            status,
            priority,
            due,
            assignee,
            add_tags,
            remove_tags,
            set_tags,
            blockers_add,
            blockers_remove,
            relates_add,
            relates_remove,
            supersedes,
            parent_id,
            no_parent,
            defer_until,
            no_defer,
            note,
            expected_version,
            force,
            json,
            dry_run,
            plan_token: expected_token,
        } => {
            let (store, _config, _root, project_id) = open(root_override, db_path)?;
            let id = tsumugi::id::clean(&id);
            if no_parent && parent_id.is_some() {
                eprintln!(
                    "error: OUTPUT_MODE_CONFLICT: --parent-id and --no-parent cannot be combined; remove one"
                );
                std::process::exit(2);
            }
            if no_defer && defer_until.is_some() {
                eprintln!(
                    "error: OUTPUT_MODE_CONFLICT: --defer-until and --no-defer cannot be combined; remove one"
                );
                std::process::exit(2);
            }
            if let Some(value) = &priority {
                if let Err(message) = tsumugi::models::Priority::parse(value) {
                    eprintln!("error: VALIDATION: {message}");
                    std::process::exit(2);
                }
            }
            if let Some(value) = &status {
                if let Err(message) = tsumugi::models::Status::parse(value) {
                    eprintln!("error: VALIDATION: {message}");
                    std::process::exit(2);
                }
            }
            // `--parent-id` sets, `--no-parent` detaches, neither leaves it.
            let parent_id = if no_parent {
                Some(None)
            } else {
                parent_id.map(|p| Some(tsumugi::id::clean(&p)))
            };
            let defer_until = if no_defer {
                Some(None)
            } else {
                defer_until.map(Some)
            };
            let request = tsumugi::plan::UpdateRequest {
                title,
                description,
                status,
                priority,
                due,
                assignee,
                add_tags,
                remove_tags,
                set_tags: if set_tags.is_empty() {
                    None
                } else {
                    Some(set_tags)
                },
                blockers_add,
                blockers_remove,
                relates_add,
                relates_remove,
                supersedes,
                defer_until,
                parent_id,
                expected_version,
                force,
            };
            let note_hash = tsumugi::hash::sha256_hex(note.as_deref().unwrap_or("").as_bytes());
            match tsumugi::plan::update(&store, project_id, &id, request, note, dry_run) {
                Ok(plan) => {
                    let version = store.get_task(project_id, &id)?.map(|t| t.version);
                    let versions: Vec<i64> = version.into_iter().collect();
                    let rendered = tsumugi::plan::render(&plan);
                    let body = format!("{rendered}\u{1f}{note_hash}");
                    let token = plan_token(project_id, &versions, &body);
                    if dry_run {
                        outln!("{rendered}");
                        outln!("plan_token: {token}");
                        return Ok(());
                    }
                    verify_plan_token(&expected_token, &token);
                    match tsumugi::plan::commit(&store, &plan) {
                        Ok(outcome) => {
                            let summary = tsumugi::plan::summary(&plan, &outcome);
                            if json {
                                let version = store.get_task(project_id, &id)?.map(|t| t.version);
                                outln!(
                                    "{}",
                                    serde_json::json!({
                                        "id": id,
                                        "version": version,
                                        "summary": summary,
                                    })
                                );
                            } else {
                                outln!("{summary}");
                            }
                        }
                        Err(err) => {
                            eprintln!("error: {err}");
                            std::process::exit(2);
                        }
                    }
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    std::process::exit(2);
                }
            }
        }
        Command::AddNote {
            id,
            body,
            json,
            dry_run,
            plan_token: expected_token,
        } => {
            let (store, _config, _root, project_id) = open(root_override, db_path)?;
            let id = tsumugi::id::clean(&id);
            if body.trim().is_empty() {
                eprintln!("error: VALIDATION: note body must not be empty");
                std::process::exit(2);
            }
            if store.get_task(project_id, &id)?.is_none() {
                eprintln!("error: NOT_FOUND: task {id:?}");
                std::process::exit(2);
            }
            if dry_run || expected_token.is_some() {
                let version = store.get_task(project_id, &id)?.map(|t| t.version);
                let versions: Vec<i64> = version.into_iter().collect();
                let body_token = tsumugi::hash::sha256_hex(body.as_bytes());
                let token = plan_token(
                    project_id,
                    &versions,
                    &format!("add_note\u{1f}{id}\u{1f}{body_token}"),
                );
                if dry_run {
                    if json {
                        outln!(
                            "{}",
                            serde_json::json!({
                                "dry_run": true,
                                "would": "add_note",
                                "id": id,
                                "display_id": tsumugi::id::display_id(&id),
                                "body_len": body.chars().count(),
                                "plan_token": token,
                            })
                        );
                    } else {
                        outln!(
                            "dry-run: would add a {}-char note to #{}",
                            body.chars().count(),
                            id
                        );
                        outln!("plan_token: {token}");
                    }
                    return Ok(());
                }
                verify_plan_token(&expected_token, &token);
            }
            match store.add_note(project_id, &id, &body)? {
                Some(_) => {
                    let task = store
                        .get_task(project_id, &id)?
                        .ok_or_else(|| anyhow::anyhow!("task {id} vanished after add_note"))?;
                    if json {
                        outln!(
                            "{}",
                            serde_json::json!({
                                "id": task.id,
                                "display_id": tsumugi::id::display_id(&task.id),
                                "version": task.version,
                            })
                        );
                    } else {
                        outln!(
                            "Added a note to {} (version {}).",
                            tsumugi::id::display_id(&task.id),
                            task.version
                        );
                    }
                }
                None => {
                    eprintln!("error: NOT_FOUND: task {id:?}");
                    std::process::exit(2);
                }
            }
        }
        Command::ArchiveTask {
            id,
            expected_version,
            reason,
            dry_run,
            plan_token: expected_token,
            json,
        } => {
            let (store, _config, _root, project_id) = open(root_override, db_path)?;
            let id = tsumugi::id::clean(&id);
            if dry_run || expected_token.is_some() {
                match store.check_complete(project_id, &id, Some(expected_version))? {
                    tsumugi::store::CompleteOutcome::Completed { .. } => {
                        let version = store.get_task(project_id, &id)?.map(|t| t.version);
                        let versions: Vec<i64> = version.into_iter().collect();
                        let body = format!(
                            "archive_task\u{1f}{id}\u{1f}{expected_version}\u{1f}{}",
                            reason.as_deref().unwrap_or("")
                        );
                        let token = plan_token(project_id, &versions, &body);
                        if dry_run {
                            if json {
                                outln!(
                                    "{}",
                                    serde_json::json!({
                                        "dry_run": true,
                                        "id": id,
                                        "would": "archived",
                                        "version": versions.first(),
                                        "plan_token": token,
                                    })
                                );
                            } else {
                                outln!("dry-run: would archive #{id} (now archived)");
                                outln!("plan_token: {token}");
                            }
                            return Ok(());
                        }
                        verify_plan_token(&expected_token, &token);
                    }
                    other => complete_failure(other, json),
                }
            }
            match store.set_status_versioned(
                project_id,
                &id,
                tsumugi::models::Status::Archived,
                false,
                reason.as_deref(),
                Some(expected_version),
            )? {
                tsumugi::store::CompleteOutcome::Completed { .. } => {
                    let task = store
                        .get_task(project_id, &id)?
                        .ok_or_else(|| anyhow::anyhow!("task {id} vanished after archive"))?;
                    if json {
                        outln!(
                            "{}",
                            serde_json::json!({
                                "id": task.id,
                                "status": task.status,
                                "version": task.version,
                            })
                        );
                    } else {
                        outln!(
                            "Archived {} (version {}).",
                            tsumugi::id::display_id(&task.id),
                            task.version
                        );
                    }
                }
                other => complete_failure(other, json),
            }
        }
        Command::UnarchiveTask {
            id,
            expected_version,
            dry_run,
            plan_token: expected_token,
            json,
        } => {
            let (store, _config, _root, project_id) = open(root_override, db_path)?;
            let id = tsumugi::id::clean(&id);
            if dry_run || expected_token.is_some() {
                match store.check_complete(project_id, &id, expected_version)? {
                    tsumugi::store::CompleteOutcome::Completed { .. } => {
                        let version = store.get_task(project_id, &id)?.map(|t| t.version);
                        let versions: Vec<i64> = version.into_iter().collect();
                        let body = format!(
                            "unarchive_task\u{1f}{id}\u{1f}{}",
                            expected_version.unwrap_or(0)
                        );
                        let token = plan_token(project_id, &versions, &body);
                        if dry_run {
                            if json {
                                outln!(
                                    "{}",
                                    serde_json::json!({
                                        "dry_run": true,
                                        "id": id,
                                        "would": "todo",
                                        "version": versions.first(),
                                        "plan_token": token,
                                    })
                                );
                            } else {
                                outln!("dry-run: would unarchive #{id} (now todo)");
                                outln!("plan_token: {token}");
                            }
                            return Ok(());
                        }
                        verify_plan_token(&expected_token, &token);
                    }
                    other => complete_failure(other, json),
                }
            }
            match store.set_status_versioned(
                project_id,
                &id,
                tsumugi::models::Status::Todo,
                false,
                None,
                expected_version,
            )? {
                tsumugi::store::CompleteOutcome::Completed { .. } => {
                    let task = store
                        .get_task(project_id, &id)?
                        .ok_or_else(|| anyhow::anyhow!("task {id} vanished after unarchive"))?;
                    if json {
                        outln!(
                            "{}",
                            serde_json::json!({
                                "id": task.id,
                                "status": task.status,
                                "version": task.version,
                            })
                        );
                    } else {
                        outln!(
                            "Unarchived {} (version {}).",
                            tsumugi::id::display_id(&task.id),
                            task.version
                        );
                    }
                }
                other => complete_failure(other, json),
            }
        }
        Command::Migrate => {
            // ensure_current already ran at startup.
        }
        Command::Backup { list } => {
            let db = db_path.unwrap_or_else(config::db_path);
            if list {
                for info in tsumugi::migrate::list_backups(&db)? {
                    outln!(
                        "{}  v{}  {} bytes  {}",
                        info.kind,
                        info.version,
                        info.size,
                        info.path.display()
                    );
                }
            } else {
                let path = tsumugi::migrate::backup(&db)?;
                outln!("wrote {}", path.display());
            }
        }
        Command::Restore {
            file,
            force,
            dry_run,
        } => {
            let db = db_path.unwrap_or_else(config::db_path);
            if dry_run {
                let preview = tsumugi::migrate::restore_preview(&db, &file, force)?;
                let describe = |summary: &tsumugi::migrate::DbSummary| {
                    format!(
                        "{} task(s): live {}, archived {}, deleted {} (schema v{})",
                        summary.total,
                        summary.live,
                        summary.archived,
                        summary.deleted,
                        summary.schema_version
                    )
                };
                outln!(
                    "dry-run: would restore {} over {}",
                    file.display(),
                    db.display()
                );
                outln!("backup:  {}", describe(&preview.backup));
                match &preview.current {
                    Some(current) => outln!("current: {}", describe(current)),
                    None => outln!("current: (missing)"),
                }
                return Ok(());
            }
            let _guard = tsumugi::migrate::lock_for_write(&db, force)?;
            let pre = tsumugi::migrate::restore(&db, &file, force)?;
            outln!(
                "restored from {} (previous kept at {})",
                file.display(),
                pre.display()
            );
            if force {
                eprintln!("warn: restart the server to serve the restored data");
            }
        }
        Command::Errors {
            since,
            code,
            limit,
            offset,
            json,
            jsonl,
            porcelain,
            fields,
            clear,
        } => {
            use tsumugi::output::{self, Mode};
            let logger = tsumugi::errors::Logger::from_env();
            if clear {
                logger.clear()?;
                outln!("cleared");
            } else {
                let mode = match output::resolve_mode(json, jsonl, porcelain) {
                    Ok(mode) => mode,
                    Err(code) => {
                        emit_output_error(json || jsonl, &code, "choose one output mode", None);
                    }
                };
                let valid = ["at", "code", "tool", "task_id", "project", "message"];
                if let Err((code, hint)) = output::validate_fields(&fields, &valid) {
                    emit_output_error(mode.is_json_like(), &code, "unknown field", Some(&hint));
                }
                if mode == Mode::Default {
                    let records = logger.read(since.as_deref(), code.as_deref(), limit + offset)?;
                    let records: Vec<_> = records.into_iter().skip(offset).collect();
                    outln!("{}", tsumugi::errors::render_human(&records));
                } else {
                    let all = logger.read(since.as_deref(), code.as_deref(), usize::MAX)?;
                    let records: Vec<output::Record> = all
                        .iter()
                        .map(|r| {
                            output::record(vec![
                                ("at", serde_json::Value::from(r.at.clone())),
                                ("code", serde_json::Value::from(r.code.clone())),
                                ("tool", serde_json::Value::from(r.tool.clone())),
                                (
                                    "task_id",
                                    r.task_id
                                        .clone()
                                        .map(serde_json::Value::from)
                                        .unwrap_or(serde_json::Value::Null),
                                ),
                                (
                                    "project",
                                    r.project_root
                                        .clone()
                                        .map(serde_json::Value::from)
                                        .unwrap_or(serde_json::Value::Null),
                                ),
                                ("message", serde_json::Value::from(r.message.clone())),
                            ])
                        })
                        .collect();
                    let (slice, total, truncated) =
                        output::paginate(records, Some(limit), Some(offset));
                    outln!(
                        "{}",
                        output::render(mode, &slice, total, truncated, &fields)
                    );
                }
            }
        }
        Command::Triage(args) => run_triage(args, db_path)?,
        Command::Replay { sig, apply } => run_replay(&sig, apply, db_path)?,
        Command::Doctor {
            fix,
            deep,
            json,
            jsonl,
            porcelain,
            fields,
            limit,
            offset,
        } => run_doctor(
            fix,
            deep,
            json,
            jsonl,
            porcelain,
            fields,
            limit,
            offset,
            root_override,
            db_path,
        )?,
        Command::Recompute { all } => run_recompute(all, root_override, db_path)?,
        #[cfg(feature = "dev")]
        Command::Sandbox(args) => run_sandbox(args)?,
        Command::Serve => unreachable!("serve is handled in main"),
    }
    Ok(())
}

/// `sandbox run|replay` (feature `dev`). Never touches the real database.
#[cfg(feature = "dev")]
fn run_sandbox(args: SandboxArgs) -> anyhow::Result<()> {
    use std::time::Duration;
    use tsumugi::sandbox;

    let outcome = match args.action {
        SandboxAction::Run {
            from,
            scenarios,
            keep,
            dir,
            timeout_secs,
            env,
        } => {
            let root = dir.unwrap_or_else(|| {
                std::env::temp_dir().join(format!("tsumugi-sandbox-{}", tsumugi::ulid::new_ulid()))
            });
            let filter = if scenarios == "all" {
                None
            } else {
                Some(scenarios.as_str())
            };
            let mut extra: Vec<(String, String)> = Vec::new();
            for pair in &env {
                let (key, value) = pair
                    .split_once('=')
                    .ok_or_else(|| anyhow::anyhow!("--env expects KEY=VALUE, got {pair:?}"))?;
                extra.push((key.to_string(), value.to_string()));
            }
            let exe = std::env::current_exe()?;
            sandbox::run_with_exe(
                &root,
                from.as_deref(),
                filter,
                keep,
                Duration::from_secs(timeout_secs),
                &exe,
                &extra,
            )?
        }
        SandboxAction::Replay { dir, from } => sandbox::replay(&dir, from.as_deref())?,
    };

    match &outcome {
        sandbox::RunOutcome::Ok { ran } => outln!("sandbox: {ran} scenario(s) ok"),
        _ => eprintln!("sandbox: failed (exit {})", outcome.exit_code()),
    }
    std::process::exit(outcome.exit_code());
}

/// `recompute --all`: recompute every live task's blocked/todo state.
fn run_recompute(
    all: bool,
    root_override: Option<&str>,
    db_path: Option<PathBuf>,
) -> anyhow::Result<()> {
    if !all {
        anyhow::bail!("error: `recompute` requires --all (recovery mode only)");
    }
    let (store, _config, _root, project_id) = open(root_override, db_path)?;
    let (evaluated, changed, truncated) = store.recompute_all(project_id)?;
    for warning in store.take_warnings() {
        eprintln!("{warning}");
    }
    outln!("recomputed {evaluated} task(s): {changed} changed, truncated={truncated}");
    Ok(())
}

/// `triage`, `triage show|resolve|wontfix|export`.
fn run_triage(args: TriageArgs, db_path: Option<PathBuf>) -> anyhow::Result<()> {
    use tsumugi::errors;
    let logger = errors::Logger::from_env();
    let ledger_path = errors::signatures_path();
    match args.action {
        None => {
            use tsumugi::output::{self, Mode};
            // Fetch everything, then page here so `total` is the real count.
            let options = errors::TriageOptions {
                since: args.since,
                code: args.code,
                tool: args.tool,
                limit: 0,
            };
            let (list, recovered) = errors::triage(&logger, &ledger_path, &options)?;
            if recovered {
                eprintln!("warn: signature ledger was unreadable; regenerated");
            }
            let mode = match output::resolve_mode(args.json, args.jsonl, args.porcelain) {
                Ok(mode) => mode,
                Err(code) => emit_output_error(
                    args.json || args.jsonl,
                    &code,
                    "choose one output mode",
                    None,
                ),
            };
            let valid = ["sig", "count", "last_seen", "code", "tool", "message"];
            if let Err((code, hint)) = output::validate_fields(&args.fields, &valid) {
                emit_output_error(mode.is_json_like(), &code, "unknown field", Some(&hint));
            }
            if mode == Mode::Default {
                let limited: Vec<_> = list
                    .iter()
                    .skip(args.offset)
                    .take(args.limit)
                    .cloned()
                    .collect();
                outln!("{}", errors::render_triage(&limited));
            } else {
                let records: Vec<output::Record> = list.iter().map(signature_record).collect();
                let (slice, total, truncated) =
                    output::paginate(records, Some(args.limit), Some(args.offset));
                outln!(
                    "{}",
                    output::render(mode, &slice, total, truncated, &args.fields)
                );
            }
        }
        Some(TriageAction::Show { sig, json }) => {
            let records = errors::occurrences(&logger, &sig, 1_000)?;
            if json {
                for record in &records {
                    outln!("{}", serde_json::to_string(record)?);
                }
            } else {
                outln!("{}", errors::render_show(&sig, &records));
            }
        }
        Some(TriageAction::Resolve { sig, note, test }) => {
            errors::set_status(&ledger_path, &sig, "fixed", &note, test.as_deref())?;
            outln!("resolved {sig}");
        }
        Some(TriageAction::Wontfix { sig, note }) => {
            errors::set_status(&ledger_path, &sig, "wontfix", &note, None)?;
            outln!("wontfix {sig}");
        }
        Some(TriageAction::Export { sig }) => {
            let (ledger, _) = errors::load_ledger(&ledger_path);
            let entry = ledger
                .signatures
                .get(&sig)
                .ok_or_else(|| anyhow::anyhow!("error: unknown signature {sig}"))?;
            let records = errors::occurrences(&logger, &sig, 1_000)?;
            let config = Config::load();
            let cwd = std::env::current_dir()?;
            let home = config::home_dir();
            let (root, _) = project::resolve_project_root(None, &cwd, &home, &config);
            let db = db_path.unwrap_or_else(config::db_path);
            let doctor = doctor_text(&db, &root, &config);
            out!("{}", errors::render_export(entry, &records, &doctor));
        }
    }
    Ok(())
}

/// `replay <sig> [--apply]`: re-run the latest recorded call.
fn run_replay(sig: &str, apply: bool, db_path: Option<PathBuf>) -> anyhow::Result<()> {
    use tsumugi::errors;
    let logger = errors::Logger::from_env();
    let ledger_path = errors::signatures_path();
    let (ledger, _) = errors::load_ledger(&ledger_path);
    let entry = ledger
        .signatures
        .get(sig)
        .ok_or_else(|| anyhow::anyhow!("error: unknown signature {sig}"))?;
    let records = errors::occurrences(&logger, &entry.sig, 1)?;
    let latest = records
        .first()
        .ok_or_else(|| anyhow::anyhow!("error: no occurrences for {sig}"))?;
    let root = latest
        .project_root
        .clone()
        .ok_or_else(|| anyhow::anyhow!("error: project gone"))?;
    if !Path::new(&root).exists() {
        anyhow::bail!("error: project gone");
    }
    let mut args: serde_json::Value = latest
        .args
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    if latest.args_truncated {
        eprintln!("warn: args truncated; not an exact replay");
    }
    // Tools take either `apply` or `dry_run`; a tool that takes neither is
    // read-only and must not receive an unknown key (`deny_unknown_fields`).
    const APPLY_TOOLS: &[&str] = &["import_comments", "sync_comments", "auto_archive"];
    const DRY_RUN_TOOLS: &[&str] = &[
        "import_comments",
        "sync_comments",
        "auto_archive",
        "restore_task",
        "purge_task",
        "update_task",
        "delete_task",
        "merge_tasks",
        "add_task",
        "add_subtask",
        "start_task",
        "complete_task",
        "archive_task",
        "unarchive_task",
        "add_note",
        "hook_install",
        "views",
        "export_markdown",
        "import_markdown",
        "unmerge",
        "use_project",
    ];
    if let Some(map) = args.as_object_mut() {
        if apply {
            // Let the tool write: drop any recorded dry-run and, for the tools
            // that use `apply`, ask to apply.
            map.remove("dry_run");
            map.remove("apply");
            if APPLY_TOOLS.contains(&latest.tool.as_str()) {
                map.insert("apply".to_string(), serde_json::Value::Bool(true));
            }
        } else {
            // Force a dry run regardless of what was recorded.
            map.remove("apply");
            if DRY_RUN_TOOLS.contains(&latest.tool.as_str()) {
                map.insert("dry_run".to_string(), serde_json::Value::Bool(true));
            }
        }
    }
    let bin = std::env::current_exe()?;
    let db = db_path.unwrap_or_else(config::db_path);
    let out = errors::replay(&bin, &db, Path::new(&root), &latest.tool, &args)?;
    outln!("{out}");
    Ok(())
}

/// A signature as an ordered output record.
fn signature_record(entry: &tsumugi::errors::Signature) -> tsumugi::output::Record {
    use serde_json::Value;
    tsumugi::output::record(vec![
        ("sig", Value::from(entry.sig.clone())),
        ("count", Value::from(entry.count)),
        ("last_seen", Value::from(entry.last_seen.clone())),
        ("code", Value::from(entry.code.clone())),
        ("tool", Value::from(entry.tool.clone())),
        ("message", Value::from(entry.message.clone())),
    ])
}

/// Print a structured or plain output-contract error, then exit 1.
fn emit_output_error(json_like: bool, code: &str, message: &str, hint: Option<&str>) -> ! {
    if json_like {
        if let Some(text) =
            tsumugi::output::render_error(tsumugi::output::Mode::Json, code, message, hint)
        {
            outln!("{text}");
        }
    } else {
        eprintln!("error: {code}: {message}");
    }
    std::process::exit(1);
}

/// Print a failed `start_task` / `complete_task` and exit 2.
///
/// With `json`, the object goes to stdout so the sidebar can parse one stream
/// (`{"error": {"code", "message", "details"}}`); otherwise it goes to stderr.
fn fail_action(json: bool, code: &str, message: &str, details: serde_json::Value) -> ! {
    if json {
        outln!(
            "{}",
            serde_json::json!({"error": {"code": code, "message": message, "details": details}})
        );
    } else {
        eprintln!("error: {code}: {message}");
    }
    std::process::exit(2);
}

fn start_check_failure(id: &str, check: tsumugi::store::StartCheck, json: bool) -> ! {
    use tsumugi::store::StartCheck;
    match check {
        StartCheck::Ready { .. } => unreachable!("check_start returned Ready on the failure path"),
        StartCheck::NotFound => fail_action(
            json,
            "NOT_FOUND",
            &format!("task {id:?} not found"),
            serde_json::json!({ "task_id": id }),
        ),
        StartCheck::AlreadyInProgress => fail_action(
            json,
            "ALREADY_IN_PROGRESS",
            &format!("#{id} is already in progress"),
            serde_json::json!({ "task_id": id }),
        ),
        StartCheck::NotReady { why } => {
            let codes = why.iter().map(|w| w.code).collect::<Vec<_>>().join(", ");
            fail_action(
                json,
                "NOT_READY",
                &format!("#{id} is not ready to start ({codes})"),
                serde_json::json!({ "task_id": id, "why": why }),
            );
        }
        StartCheck::ForceReasonRequired => fail_action(
            json,
            "FORCE_REASON_REQUIRED",
            &format!("force on #{id} requires a non-empty reason"),
            serde_json::json!({ "task_id": id }),
        ),
        StartCheck::ForceOnTerminal { status } => {
            let code = if status == "done" {
                "FORCE_ON_DONE"
            } else {
                "FORCE_ON_ARCHIVED"
            };
            fail_action(
                json,
                code,
                &format!("cannot force #{id}: its status is {status}"),
                serde_json::json!({ "task_id": id, "status": status }),
            );
        }
        StartCheck::VersionConflict { expected, actual } => fail_action(
            json,
            "VERSION_CONFLICT",
            &format!("#{id} changed: expected version {expected}, found {actual}"),
            serde_json::json!({ "task_id": id, "expected": expected, "actual": actual }),
        ),
    }
}

fn start_outcome_failure(id: &str, outcome: tsumugi::store::StartOutcome, json: bool) -> ! {
    use tsumugi::store::StartOutcome;
    match outcome {
        StartOutcome::Started(_) => unreachable!("Started is handled before this point"),
        StartOutcome::NotFound => {
            start_check_failure(id, tsumugi::store::StartCheck::NotFound, json)
        }
        StartOutcome::AlreadyInProgress => {
            start_check_failure(id, tsumugi::store::StartCheck::AlreadyInProgress, json)
        }
        StartOutcome::NotReady { why } => {
            start_check_failure(id, tsumugi::store::StartCheck::NotReady { why }, json)
        }
        StartOutcome::ForceReasonRequired => {
            start_check_failure(id, tsumugi::store::StartCheck::ForceReasonRequired, json)
        }
        StartOutcome::ForceOnTerminal { status } => start_check_failure(
            id,
            tsumugi::store::StartCheck::ForceOnTerminal { status },
            json,
        ),
        StartOutcome::VersionConflict { expected, actual } => start_check_failure(
            id,
            tsumugi::store::StartCheck::VersionConflict { expected, actual },
            json,
        ),
    }
}

/// `--commit` accepts a short or full git sha: 7-40 lowercase hex.
fn valid_commit(sha: &str) -> bool {
    (7..=40).contains(&sha.len())
        && sha
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Build the token a `--dry-run` prints, from the same plan shape the dry-run
/// showed. `body` is the rendered plan without the `dry-run` marker.
fn plan_token(project_id: i64, versions: &[i64], body: &str) -> String {
    tsumugi::plan::token(project_id, versions, body)
}

/// Refuse a `--plan-token` apply whose recomputed token differs: the state
/// moved between the dry-run and the apply. The write happens after this, so a
/// mismatch writes nothing and exits 2.
fn verify_plan_token(expected: &Option<String>, actual: &str) {
    if let Some(expected) = expected {
        if expected.as_str() != actual {
            eprintln!(
                "error: PLAN_TOKEN_MISMATCH: the state or arguments changed since the dry-run \
                 (expected {expected}, now {actual}); re-run --dry-run"
            );
            std::process::exit(2);
        }
    }
}

/// Report a CLI error with its coded form (`error: CODE: message`, exit 2).
fn fail_coded(err: anyhow::Error) -> ! {
    eprintln!("error: {err}");
    std::process::exit(2);
}

fn complete_failure(outcome: tsumugi::store::CompleteOutcome, json: bool) -> ! {
    use tsumugi::store::CompleteOutcome;
    match outcome {
        CompleteOutcome::Completed { .. } => unreachable!("Completed is handled before this point"),
        CompleteOutcome::VersionConflict {
            task_id,
            expected,
            actual,
        } => fail_action(
            json,
            "VERSION_CONFLICT",
            &format!("#{task_id} changed: expected version {expected}, found {actual}"),
            serde_json::json!({ "task_id": task_id, "expected": expected, "actual": actual }),
        ),
        CompleteOutcome::NotFound { task_id } => fail_action(
            json,
            "NOT_FOUND",
            &format!("task {task_id:?} not found"),
            serde_json::json!({ "task_id": task_id }),
        ),
    }
}

/// Doctor output for `triage export`, run in-process (never a subprocess).
fn doctor_text(db: &Path, root: &Path, config: &Config) -> String {
    let logger = tsumugi::errors::Logger::from_env();
    let ledger = tsumugi::errors::signatures_path();
    match tsumugi::doctor::run(db, root, config, &logger, &ledger, false) {
        Ok(diagnostics) => tsumugi::doctor::render(&diagnostics),
        Err(err) => format!("doctor: failed ({err})"),
    }
}

/// `doctor [--fix] [--json|--jsonl|--porcelain] [--fields] [--limit] [--offset]`.
#[allow(clippy::too_many_arguments)]
fn run_doctor(
    fix: bool,
    deep: bool,
    json: bool,
    jsonl: bool,
    porcelain: bool,
    fields: Vec<String>,
    limit: Option<usize>,
    offset: usize,
    root_override: Option<&str>,
    db_path: Option<PathBuf>,
) -> anyhow::Result<()> {
    use tsumugi::output::{self, Mode};
    let db = db_path.unwrap_or_else(config::db_path);
    let config = Config::load();
    let cwd = std::env::current_dir()?;
    let home = config::home_dir();
    let (root, _) = project::resolve_project_root(root_override, &cwd, &home, &config);
    let logger = tsumugi::errors::Logger::from_env();
    let ledger = tsumugi::errors::signatures_path();
    let diagnostics = tsumugi::doctor::run(&db, &root, &config, &logger, &ledger, fix)?;

    let mode = match output::resolve_mode(json, jsonl, porcelain) {
        Ok(mode) => mode,
        Err(code) => emit_output_error(json || jsonl, &code, "choose one output mode", None),
    };
    let valid = ["level", "code", "message", "hint"];
    if let Err((code, hint)) = output::validate_fields(&fields, &valid) {
        emit_output_error(mode.is_json_like(), &code, "unknown field", Some(&hint));
    }
    if mode == Mode::Default {
        outln!("{}", tsumugi::doctor::render(&diagnostics));
    } else {
        let records = tsumugi::doctor::records(&diagnostics);
        let (slice, total, truncated) = output::paginate(records, limit, Some(offset));
        outln!(
            "{}",
            output::render(mode, &slice, total, truncated, &fields)
        );
    }

    // `--deep` runs the read-only invariant checks (F28). It is slower than the
    // default diagnostics; a violation is a hard failure (exit non-zero).
    let mut violations: Vec<tsumugi::invariants::Violation> = Vec::new();
    if deep {
        let conn = tsumugi::db::connect(&db)?;
        violations = tsumugi::invariants::run_all(&conn)?;
        if mode == Mode::Default {
            if violations.is_empty() {
                outln!("ok INVARIANTS no violations");
            } else {
                for v in &violations {
                    outln!(
                        "{} {} (project {}): {} [repro: {}]",
                        v.severity.as_str(),
                        v.check,
                        v.project_id,
                        v.detail,
                        v.reproduce
                    );
                }
                outln!("{} invariant finding(s)", violations.len());
            }
        } else {
            for v in &violations {
                let record = output::record(vec![
                    ("level", serde_json::Value::from(v.severity.as_str())),
                    ("code", serde_json::Value::from(v.check)),
                    ("message", serde_json::Value::from(v.detail.clone())),
                    (
                        "hint",
                        serde_json::Value::from(format!(
                            "project {}; repro: {}",
                            v.project_id, v.reproduce
                        )),
                    ),
                ]);
                outln!("{}", output::render(mode, &[record], 1, false, &fields));
            }
        }
    }

    let invariant_error = violations
        .iter()
        .any(|v| v.severity == tsumugi::invariants::Severity::Error);
    if tsumugi::doctor::has_error(&diagnostics) || invariant_error {
        std::process::exit(1);
    }
    Ok(())
}
