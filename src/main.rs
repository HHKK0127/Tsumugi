//! Entry point: migrate legacy data, then either run the MCP server or a CLI
//! subcommand (`sync`, `auto_archive`, `export`, `export-path`).

use std::path::{Path, PathBuf};

use clap::{Parser, Subcommand};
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

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the MCP server over stdio (default).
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
    },
    /// Print where the export is written.
    #[command(name = "export-path")]
    ExportPath,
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
        /// Print raw JSONL records.
        #[arg(long)]
        json: bool,
        /// Truncate the log (appends resume afterwards).
        #[arg(long)]
        clear: bool,
    },
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    let explicit_db =
        cli.db.is_some() || config::env_first(&["TSUMUGI_DB", "OPENCODE_TODO_DB"]).is_some();
    if let Some(message) = tsumugi::legacy::migrate_legacy_default(explicit_db)? {
        eprintln!("{message}");
    }

    let db_path = cli.db.clone().unwrap_or_else(config::db_path);
    match &cli.command {
        Some(Command::Backup { .. })
        | Some(Command::Restore { .. })
        | Some(Command::Errors { .. }) => {}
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
fn open(root_override: Option<&str>, db_path: Option<PathBuf>) -> anyhow::Result<(Store, Config, PathBuf, i64)> {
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
            let paths = if path.is_empty() { None } else { Some(path.as_slice()) };
            let dry_run = tsumugi::plan::resolve_dry_run(apply, None)
                .map_err(|e| anyhow::anyhow!(e))?;
            let rendered =
                ops::sync(&store, project_id, &root, &config, from, staged, dry_run, paths, full)?;
            println!("{rendered}");
        }
        Command::AutoArchive { apply } => {
            let (store, config, _root, project_id) = open(root_override, db_path)?;
            let dry_run = tsumugi::plan::resolve_dry_run(apply, None)
                .map_err(|e| anyhow::anyhow!(e))?;
            let rendered = ops::auto_archive(&store, project_id, &config, dry_run)?;
            println!("{rendered}");
        }
        Command::Export { check, reflow } => {
            let (store, config, root, project_id) = open(root_override, db_path)?;
            let outcome =
                tsumugi::export::export_markdown(&store, project_id, &root, &config, check, reflow)?;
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
                println!(
                    "{} {}{}",
                    if outcome.changed { "wrote" } else { "unchanged" },
                    outcome.path.display(),
                    note
                );
            }
        }
        Command::ExportPath => {
            let (_store, config, root, _project_id) = open(root_override, db_path)?;
            println!("{}", ops::export_path(Path::new(&root), &config).display());
        }
        Command::Migrate => {
            // ensure_current already ran at startup.
        }
        Command::Backup { list } => {
            let db = db_path.unwrap_or_else(config::db_path);
            if list {
                for info in tsumugi::migrate::list_backups(&db)? {
                    println!(
                        "{}  v{}  {} bytes  {}",
                        info.kind,
                        info.version,
                        info.size,
                        info.path.display()
                    );
                }
            } else {
                let path = tsumugi::migrate::backup(&db)?;
                println!("wrote {}", path.display());
            }
        }
        Command::Restore { file, force } => {
            let db = db_path.unwrap_or_else(config::db_path);
            let _guard = tsumugi::migrate::lock_for_write(&db, force)?;
            let pre = tsumugi::migrate::restore(&db, &file, force)?;
            println!(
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
            json,
            clear,
        } => {
            let logger = tsumugi::errors::Logger::from_env();
            if clear {
                logger.clear()?;
                println!("cleared");
            } else {
                let records = logger.read(since.as_deref(), code.as_deref(), limit)?;
                if json {
                    for record in &records {
                        println!("{}", serde_json::to_string(record).unwrap_or_default());
                    }
                } else {
                    println!("{}", tsumugi::errors::render_human(&records));
                }
            }
        }
        Command::Serve => unreachable!("serve is handled in main"),
    }
    Ok(())
}
