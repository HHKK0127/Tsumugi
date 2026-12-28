// SPDX-License-Identifier: MIT OR Apache-2.0
//! F27 — the developer sandbox (`sandbox run`, `sandbox replay`).
//!
//! A sandbox is a throwaway copy of the database plus a set of fixed scenarios
//! that drive the real MCP server over stdio. After every mutating step it runs
//! `integrity_check`, `foreign_key_check` and the F28 invariants; the first
//! violation stops the run.
//!
//! Isolation is the whole point, so every path the binary could write — data
//! dir, database, error log, backups, export, git hooks, `$HOME`, the project
//! root — is redirected under one sandbox directory, and a safety valve refuses
//! to start if any of those paths could touch the real database.
//!
//! This module is gated behind the `dev` cargo feature and is **never** exposed
//! as an MCP tool.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};

use crate::invariants::{self, Violation};

/// Exit codes (distinct so CI can tell the failure modes apart).
pub const EXIT_OK: i32 = 0;
pub const EXIT_SCENARIO_FAILED: i32 = 2;
pub const EXIT_INVARIANT_VIOLATION: i32 = 3;
pub const EXIT_TIMEOUT: i32 = 4;
pub const EXIT_USAGE: i32 = 5;

/// Per-call read timeout for the MCP client.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

// --------------------------------------------------------------------------- //
// paths
// --------------------------------------------------------------------------- //

/// Every path the sandboxed processes are allowed to touch.
#[derive(Debug, Clone)]
pub struct Paths {
    pub root: PathBuf,
    pub data: PathBuf,
    pub db: PathBuf,
    pub log: PathBuf,
    pub backup: PathBuf,
    pub repo: PathBuf,
    pub home: PathBuf,
    pub xdg_data: PathBuf,
    pub xdg_config: PathBuf,
    pub server_stderr: PathBuf,
}

impl Paths {
    /// Build the sandbox layout under *root* and create the directories.
    pub fn create(root: &Path) -> Result<Self> {
        let data = root.join("data");
        let repo = root.join("repo");
        let home = root.join("home");
        let xdg_data = root.join("xdg-data");
        let xdg_config = root.join("xdg-config");
        for dir in [&data, &repo, &home, &xdg_data, &xdg_config] {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let paths = Paths {
            root: root.to_path_buf(),
            db: data.join("todo.db"),
            log: data.join("errors.log"),
            backup: data.join("backup"),
            server_stderr: data.join("server.stderr"),
            data,
            repo,
            home,
            xdg_data,
            xdg_config,
        };
        paths.assert_disjoint(None)?;
        Ok(paths)
    }

    /// Refuse to run if any sandbox path could collide with *real_db* (or, when
    /// `None`, the configured database), overlaps the project, or is not
    /// writable. This is the safety valve: a sandbox must never be able to
    /// write the real ledger or the repo. The root may live anywhere writable
    /// (for example `$RUNNER_TEMP`) as long as those conditions hold.
    pub fn assert_disjoint(&self, real_db: Option<&Path>) -> Result<()> {
        let root = absolute(&self.root)?;
        if let Ok(cwd) = std::env::current_dir() {
            let cwd = absolute(&cwd)?;
            if root.starts_with(&cwd) {
                bail!(
                    "refusing to run: the sandbox root {} is inside the project {}",
                    root.display(),
                    cwd.display()
                );
            }
            if cwd.starts_with(&root) {
                bail!(
                    "refusing to run: the sandbox root {} contains the project {}",
                    root.display(),
                    cwd.display()
                );
            }
        }
        let configured = real_db
            .map(Path::to_path_buf)
            .unwrap_or_else(crate::config::db_path);
        let real = absolute(&configured)?;
        if real.starts_with(&root) {
            bail!(
                "refusing to run: the real database {} is inside the sandbox {}",
                real.display(),
                root.display()
            );
        }
        if root.starts_with(&real) {
            bail!(
                "refusing to run: the sandbox root {} overlaps the real database {}",
                root.display(),
                real.display()
            );
        }
        for path in [
            &self.db,
            &self.log,
            &self.backup,
            &self.repo,
            &self.home,
            &self.xdg_data,
            &self.xdg_config,
        ] {
            let abs = absolute(path)?;
            if !abs.starts_with(&root) {
                bail!(
                    "refusing to run: sandbox path {} escapes the sandbox root {}",
                    abs.display(),
                    root.display()
                );
            }
            if abs == real {
                bail!(
                    "refusing to run: sandbox path {} equals the real database",
                    abs.display()
                );
            }
        }
        ensure_writable(&root)?;
        Ok(())
    }

    /// The whitelisted environment that redirects a child into the sandbox.
    /// Only these keys are ever passed to a child; callers may layer extra
    /// values (e.g. `TSUMUGI_INJECT_FAIL`, `TSUMUGI_NOW`) on top.
    fn env(&self) -> Vec<(&'static str, String)> {
        vec![
            ("TSUMUGI_DB", self.db.display().to_string()),
            ("TSUMUGI_ERROR_LOG", self.log.display().to_string()),
            ("TSUMUGI_PROJECT", self.repo.display().to_string()),
            ("XDG_DATA_HOME", self.xdg_data.display().to_string()),
            ("XDG_CONFIG_HOME", self.xdg_config.display().to_string()),
            ("HOME", self.home.display().to_string()),
            // Explicit, so git and panic backtraces never rely on ambient env.
            (
                "PATH",
                std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string()),
            ),
            ("RUST_BACKTRACE", "1".to_string()),
            ("GIT_AUTHOR_NAME", "tsumugi sandbox".to_string()),
            ("GIT_AUTHOR_EMAIL", "sandbox@example.invalid".to_string()),
            ("GIT_COMMITTER_NAME", "tsumugi sandbox".to_string()),
            ("GIT_COMMITTER_EMAIL", "sandbox@example.invalid".to_string()),
        ]
    }

    /// The base env plus any run/scenario/step overrides (later layers win).
    pub fn env_with(&self, overrides: &[&[(String, String)]]) -> Vec<(String, String)> {
        let mut env: Vec<(String, String)> = self
            .env()
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        for layer in overrides {
            for (key, value) in layer.iter() {
                if let Some(slot) = env.iter_mut().find(|(k, _)| k == key) {
                    slot.1 = value.clone();
                } else {
                    env.push((key.clone(), value.clone()));
                }
            }
        }
        env
    }
}

/// Verify the sandbox root can be written by creating and removing a probe.
fn ensure_writable(root: &Path) -> Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static PROBE: AtomicU64 = AtomicU64::new(0);
    let nonce = PROBE.fetch_add(1, Ordering::Relaxed);
    let probe = root.join(format!(
        ".tsumugi-write-check-{}-{nonce}",
        std::process::id()
    ));
    if let Err(err) = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        bail!(
            "refusing to run: sandbox root {} is not writable: {err}",
            root.display()
        );
    }
    let _ = std::fs::remove_file(&probe);
    Ok(())
}

/// Canonicalise a path that may not exist yet (its parent is used as the base).
fn absolute(path: &Path) -> Result<PathBuf> {
    if let Ok(canon) = path.canonicalize() {
        return Ok(canon);
    }
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let base = parent
        .canonicalize()
        .unwrap_or_else(|_| parent.to_path_buf());
    Ok(base.join(path.file_name().unwrap_or_default()))
}

// --------------------------------------------------------------------------- //
// database acquisition
// --------------------------------------------------------------------------- //

/// Copy *source* into *dst* with the SQLite backup API (WAL-safe), or create a
/// fresh migrated database when there is no source. Verifies the copy.
pub fn acquire(source: Option<&Path>, dst: &Path) -> Result<()> {
    if let Some(source) = source {
        if source.exists() {
            // Open the source read-only: the sandbox must never write the real
            // ledger, and the backup API reads through any pending WAL.
            let src = Connection::open_with_flags(source, OpenFlags::SQLITE_OPEN_READ_ONLY)
                .with_context(|| format!("opening source {} read-only", source.display()))?;
            src.backup("main", dst, None::<fn(rusqlite::backup::Progress)>)
                .with_context(|| format!("backing up {} -> {}", source.display(), dst.display()))?;
            drop(src);
            verify_copy(dst)?;
            return Ok(());
        }
    }
    // No source: build an empty, migrated database in the sandbox.
    let conn = crate::db::connect(dst)?;
    drop(conn);
    verify_copy(dst)
}

/// `integrity_check` on a freshly acquired copy.
fn verify_copy(dst: &Path) -> Result<()> {
    let conn = Connection::open_with_flags(dst, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let problems = integrity_problems(&conn)?;
    if !problems.is_empty() {
        bail!(
            "sandbox copy failed integrity_check: {}",
            problems.join("; ")
        );
    }
    Ok(())
}

/// `PRAGMA integrity_check`; empty means "ok" (anything else is a problem).
fn integrity_problems(conn: &Connection) -> Result<Vec<String>> {
    let mut stmt = conn.prepare("PRAGMA integrity_check")?;
    let rows = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if rows.len() == 1 && rows[0] == "ok" {
        return Ok(Vec::new());
    }
    Ok(rows)
}

/// `PRAGMA foreign_key_check`; one string per violating row.
fn foreign_key_problems(conn: &Connection) -> Result<Vec<String>> {
    let mut stmt = conn.prepare("PRAGMA foreign_key_check")?;
    let rows = stmt
        .query_map([], |r| {
            Ok(format!(
                "{} rowid={} -> {}",
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1).unwrap_or(-1),
                r.get::<_, String>(2)?
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Everything checked after a mutating step.
#[derive(Debug, Default)]
pub struct DbCheck {
    pub integrity: Vec<String>,
    pub foreign_keys: Vec<String>,
    pub violations: Vec<Violation>,
}

impl DbCheck {
    pub fn is_clean(&self) -> bool {
        self.integrity.is_empty()
            && self.foreign_keys.is_empty()
            && !self
                .violations
                .iter()
                .any(|v| v.severity == invariants::Severity::Error)
    }

    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if !self.integrity.is_empty() {
            parts.push(format!("integrity_check: {}", self.integrity.join("; ")));
        }
        if !self.foreign_keys.is_empty() {
            parts.push(format!(
                "foreign_key_check: {}",
                self.foreign_keys.join("; ")
            ));
        }
        for v in &self.violations {
            parts.push(format!(
                "{} (project {}): {}",
                v.check, v.project_id, v.detail
            ));
        }
        parts.join("\n")
    }
}

/// Run the full post-mutation check against the sandbox database.
pub fn check_db(db: &Path) -> Result<DbCheck> {
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let integrity = integrity_problems(&conn)?;
    let foreign_keys = foreign_key_problems(&conn)?;
    let violations = invariants::run_all(&conn)?;
    Ok(DbCheck {
        integrity,
        foreign_keys,
        violations,
    })
}

// --------------------------------------------------------------------------- //
// MCP client
// --------------------------------------------------------------------------- //

/// Outcome of one `tools/call`.
pub struct CallResult {
    pub is_error: bool,
    pub text: String,
}

/// A long-lived sandboxed MCP server driven over stdio.
pub struct Mcp {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<String>,
    next_id: i64,
}

impl Mcp {
    /// Spawn the server (this same binary) inside the sandbox and handshake.
    pub fn spawn(paths: &Paths, exe: &Path, env: &[(String, String)]) -> Result<Self> {
        let stderr = std::fs::File::create(&paths.server_stderr)?;
        let mut child = Command::new(exe)
            .current_dir(&paths.repo)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(stderr))
            .env_clear()
            .envs(env.iter().map(|(k, v)| (k.clone(), v.clone())))
            .spawn()
            .with_context(|| format!("spawning {}", exe.display()))?;

        let stdout = child.stdout.take().expect("piped stdout");
        let stdin = child.stdin.take().expect("piped stdin");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });

        let mut mcp = Mcp {
            child,
            stdin,
            rx,
            next_id: 0,
        };
        mcp.initialize()?;
        Ok(mcp)
    }

    fn initialize(&mut self) -> Result<()> {
        self.send(json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": "2025-11-25", "capabilities": {},
                       "clientInfo": {"name": "sandbox", "version": "1"}}
        }))?;
        self.await_id(1)?;
        self.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))?;
        self.next_id = 1;
        Ok(())
    }

    fn send(&mut self, value: Value) -> Result<()> {
        writeln!(self.stdin, "{value}")?;
        self.stdin.flush()?;
        Ok(())
    }

    fn await_id(&mut self, id: i64) -> Result<Value> {
        loop {
            match self.rx.recv_timeout(CALL_TIMEOUT) {
                Ok(line) => {
                    let Ok(value) = serde_json::from_str::<Value>(&line) else {
                        continue;
                    };
                    if value.get("id").and_then(Value::as_i64) == Some(id) {
                        return Ok(value);
                    }
                }
                Err(RecvTimeoutError::Timeout) => bail!("timed out waiting for response {id}"),
                Err(RecvTimeoutError::Disconnected) => bail!("server closed the connection"),
            }
        }
    }

    /// Call an MCP tool and return its result.
    pub fn call(&mut self, tool: &str, args: Value) -> Result<CallResult> {
        self.next_id += 1;
        let id = self.next_id;
        self.send(json!({
            "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {"name": tool, "arguments": args}
        }))?;
        let value = self.await_id(id)?;
        if let Some(err) = value.get("error") {
            return Ok(CallResult {
                is_error: true,
                text: err.to_string(),
            });
        }
        let result = &value["result"];
        let text = result["content"]
            .as_array()
            .and_then(|items| items.first())
            .and_then(|item| item.get("text"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        Ok(CallResult {
            is_error: result
                .get("isError")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            text,
        })
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// --------------------------------------------------------------------------- //
// scenarios
// --------------------------------------------------------------------------- //

/// One step in a scenario.
pub enum Action {
    /// An MCP tool call.
    Tool { name: &'static str, args: Value },
    /// A CLI invocation of the tsumugi binary (argv after the binary name).
    Cli { args: Vec<&'static str> },
    /// An arbitrary program run in the sandbox repo (e.g. `git`). For
    /// inspection/setup only: it must not mutate the database. All database
    /// changes go through the `Tool` action so the post-step checks see them.
    Shell {
        program: &'static str,
        args: Vec<&'static str>,
    },
}

pub struct Step {
    pub label: &'static str,
    pub action: Action,
    /// Whether this step changes the database (checked afterwards).
    pub mutates: bool,
    /// Expected error code (`None` = must succeed).
    pub expect_error: Option<&'static str>,
    /// Substring the output must contain (when set).
    pub expect_contains: Option<&'static str>,
    /// Environment overrides applied on top of the scenario env.
    pub env: Vec<(String, String)>,
}

impl Step {
    fn tool(name: &'static str, args: Value) -> Self {
        Step {
            label: name,
            action: Action::Tool { name, args },
            mutates: true,
            expect_error: None,
            expect_contains: None,
            env: Vec::new(),
        }
    }

    fn read(name: &'static str, args: Value) -> Self {
        Step {
            mutates: false,
            ..Step::tool(name, args)
        }
    }

    fn cli(label: &'static str, args: Vec<&'static str>, mutates: bool) -> Self {
        Step {
            label,
            action: Action::Cli { args },
            mutates,
            expect_error: None,
            expect_contains: None,
            env: Vec::new(),
        }
    }

    fn shell(label: &'static str, program: &'static str, args: Vec<&'static str>) -> Self {
        Step {
            label,
            action: Action::Shell { program, args },
            mutates: false,
            expect_error: None,
            expect_contains: None,
            env: Vec::new(),
        }
    }

    fn expect_error(mut self, code: &'static str) -> Self {
        self.expect_error = Some(code);
        self
    }

    fn expect_contains(mut self, needle: &'static str) -> Self {
        self.expect_contains = Some(needle);
        self
    }
}

pub struct Scenario {
    pub name: &'static str,
    /// Included in the CI "short" set (each ≤ ~20 steps).
    pub short: bool,
    /// Environment overrides applied to every child this scenario spawns.
    pub env: Vec<(String, String)>,
    pub steps: Vec<Step>,
}

impl Scenario {
    fn new(name: &'static str, short: bool, steps: Vec<Step>) -> Self {
        Scenario {
            name,
            short,
            env: Vec::new(),
            steps,
        }
    }
}

fn add(title: &str) -> Step {
    Step::tool("add_task", json!({ "title": title }))
}

/// The fixed scenario table (deterministic: no clock, no randomness).
pub fn scenarios() -> Vec<Scenario> {
    let mut all = vec![
        Scenario::new(
            "create_complete",
            true,
            vec![
                add("alpha"),
                add("beta"),
                Step::tool("complete_task", json!({ "task_ids": ["1"] })),
                Step::read("get_active_tasks", json!({})),
                Step::read("stats", json!({})),
            ],
        ),
        Scenario::new(
            "blockers_ready",
            true,
            vec![
                add("blocker"),
                add("dependent"),
                Step::tool(
                    "update_task",
                    json!({ "task_id": "2", "blockers_add": ["1"] }),
                ),
                Step::read("ready", json!({})),
                // Starting a blocked task is refused.
                Step::tool("start_task", json!({ "task_id": "2" })).expect_error("NOT_READY"),
                Step::tool("complete_task", json!({ "task_ids": ["1"] })),
                Step::read("ready", json!({})),
            ],
        ),
        Scenario::new(
            "manual_block",
            true,
            vec![
                add("m"),
                Step::tool(
                    "update_task",
                    json!({ "task_id": "1", "status": "blocked" }),
                ),
                Step::tool("update_task", json!({ "task_id": "1", "status": "todo" })),
                Step::read("ready", json!({})),
            ],
        ),
        Scenario::new(
            "archive_restore",
            true,
            vec![
                add("a"),
                Step::tool("archive_task", json!({ "task_ids": ["1"] })),
                Step::tool("restore_task", json!({ "task_ids": ["1"] })),
                Step::read("get_active_tasks", json!({})),
            ],
        ),
        Scenario::new(
            "delete_purge",
            true,
            vec![
                add("d"),
                Step::tool("delete_task", json!({ "task_ids": ["1"] })),
                Step::tool("restore_task", json!({ "task_ids": ["1"] })),
                Step::tool("delete_task", json!({ "task_ids": ["1"] })),
                Step::tool("purge_task", json!({ "task_ids": ["1"], "force": true })),
                Step::read("stats", json!({})),
            ],
        ),
        Scenario::new(
            "export_import",
            true,
            vec![
                add("x"),
                add("y"),
                Step::tool("export_markdown", json!({})),
                // The export wrote docs/todo.md; commit it so the git path is
                // actually exercised (author identity comes from the sandbox
                // env, not the user's config).
                Step::shell("git add", "git", vec!["add", "-A"]),
                Step::shell(
                    "git commit",
                    "git",
                    vec!["commit", "-q", "-m", "sandbox-export"],
                ),
                Step::shell("git log", "git", vec!["log", "--oneline"])
                    .expect_contains("sandbox-export"),
                Step::tool(
                    "import_markdown",
                    json!({ "path": "docs/todo.md", "replace": true, "yes": true }),
                ),
                Step::read("list_tasks", json!({})),
            ],
        ),
        Scenario::new(
            "notes_and_activity",
            true,
            vec![
                add("n"),
                Step::tool("add_note", json!({ "task_id": "1", "note": "hello" })),
                Step::read("activity", json!({})),
                Step::read("list_tasks", json!({})),
            ],
        ),
        Scenario::new(
            "views",
            true,
            vec![
                add("v"),
                Step::tool(
                    "views",
                    json!({ "action": "save", "name": "open", "query": "status=todo" }),
                ),
                Step::read("views", json!({ "action": "list" })),
            ],
        ),
        Scenario::new(
            "doctor",
            true,
            vec![
                add("z"),
                Step::cli("doctor", vec!["doctor"], false),
                Step::cli("doctor --deep", vec!["doctor", "--deep"], false),
            ],
        ),
        Scenario::new(
            "subtasks",
            true,
            vec![
                add("parent"),
                Step::tool("add_subtask", json!({ "parent_id": "1", "title": "child" })),
                Step::read("list_tasks", json!({})),
            ],
        ),
        Scenario::new(
            "defer",
            true,
            vec![
                add("d"),
                Step::tool(
                    "update_task",
                    json!({ "task_id": "1", "defer_until": "9999-12-31T23:59:59Z" }),
                ),
                Step::read("ready", json!({})),
                Step::tool(
                    "update_task",
                    json!({ "task_id": "1", "defer_until": null }),
                ),
                Step::read("ready", json!({})),
            ],
        ),
        Scenario::new(
            "b6_why_unblocks",
            true,
            vec![
                add("up"),
                add("down"),
                Step::tool(
                    "update_task",
                    json!({ "task_id": "2", "blockers_add": ["1"] }),
                ),
                Step::read("unblocks", json!({ "task_id": "1", "json": true })),
                Step::read("ready", json!({ "json": true, "why": true })),
                Step::tool("complete_task", json!({ "task_ids": ["1"] })),
                Step::read("ready", json!({ "json": true, "why": true })),
            ],
        ),
        Scenario::new(
            "b7_force",
            true,
            vec![
                add("blocker"),
                add("target"),
                Step::tool(
                    "update_task",
                    json!({ "task_id": "2", "blockers_add": ["1"] }),
                ),
                // Not ready without force.
                Step::tool("start_task", json!({ "task_id": "2" })).expect_error("NOT_READY"),
                // Force needs a reason.
                Step::tool("start_task", json!({ "task_id": "2", "force": true }))
                    .expect_error("FORCE_REASON_REQUIRED"),
                // Force with a reason succeeds.
                Step::tool(
                    "start_task",
                    json!({ "task_id": "2", "force": true, "reason": "ship" }),
                ),
                Step::read("ready", json!({ "json": true, "include_forced": true })),
                Step::read("ready", json!({ "json": true, "why": true })),
            ],
        ),
        Scenario::new(
            "b8_critical_path",
            true,
            vec![
                add("a"),
                add("b"),
                add("c"),
                Step::tool(
                    "update_task",
                    json!({ "task_id": "2", "blockers_add": ["1"] }),
                ),
                Step::tool(
                    "update_task",
                    json!({ "task_id": "3", "blockers_add": ["2"] }),
                ),
                Step::read("critical_path", json!({ "json": true })),
                Step::read("critical_path", json!({})),
            ],
        ),
        Scenario::new(
            "b9_graph",
            true,
            vec![
                add("a"),
                add("b"),
                add("c"),
                Step::tool(
                    "update_task",
                    json!({ "task_id": "2", "blockers_add": ["1"] }),
                ),
                Step::tool(
                    "update_task",
                    json!({ "task_id": "3", "blockers_add": ["2"] }),
                ),
                Step::read("graph", json!({ "format": "mermaid" })),
                Step::read("graph", json!({ "format": "dot" })),
                Step::read(
                    "critical_path",
                    json!({ "all_projects": true, "json": true }),
                ),
            ],
        ),
        {
            let mut scenario = Scenario::new(
                "b9_tool_filter",
                true,
                vec![
                    Step::read("ready", json!({})),
                    // `add_task` is filtered out, so it is `tool not found`.
                    Step::tool("add_task", json!({ "title": "x" })).expect_error("NOT_FOUND"),
                ],
            );
            scenario.env = vec![("TSUMUGI_TOOLS".to_string(), "ready,list_tasks".to_string())];
            scenario
        },
    ];

    // The deep-chain scenario is not in the short set (it needs 18 tasks + 17
    // blockers to cross RECOMPUTE_MAX_DEPTH).
    all.push(deep_chain_scenario());
    all
}

fn deep_chain_scenario() -> Scenario {
    let mut steps = Vec::new();
    // 18 tasks: t0 blocked by t1, t1 by t2, ... t16 by t17 (17 hops).
    for i in 0..18 {
        steps.push(add(&format!("t{i}")));
    }
    for i in 0..17 {
        steps.push(Step::tool(
            "update_task",
            json!({ "task_id": format!("{}", i + 1), "blockers_add": [format!("{}", i + 2)] }),
        ));
    }
    // Completing the far end (t17) must truncate and warn.
    steps.push(
        Step::tool("complete_task", json!({ "task_ids": ["18"] }))
            .expect_contains("recompute truncated"),
    );
    // `recompute --all` closes the gap; the deep check then finds nothing.
    steps.push(Step::cli(
        "recompute --all",
        vec!["recompute", "--all"],
        true,
    ));
    Scenario::new("deep_chain", false, steps)
}

// --------------------------------------------------------------------------- //
// runner
// --------------------------------------------------------------------------- //

/// How a run ended.
pub enum RunOutcome {
    /// Every selected scenario completed with no violation.
    Ok { ran: usize },
    /// A step did not behave as expected.
    ScenarioFailed {
        scenario: String,
        step: String,
        detail: String,
    },
    /// A post-step check found a violation.
    Violation {
        scenario: String,
        step: String,
        check: DbCheck,
    },
    /// The wall-clock budget was exhausted.
    Timeout { scenario: String, step: String },
}

impl RunOutcome {
    pub fn exit_code(&self) -> i32 {
        match self {
            RunOutcome::Ok { .. } => EXIT_OK,
            RunOutcome::ScenarioFailed { .. } => EXIT_SCENARIO_FAILED,
            RunOutcome::Violation { .. } => EXIT_INVARIANT_VIOLATION,
            RunOutcome::Timeout { .. } => EXIT_TIMEOUT,
        }
    }
}

/// Run the selected scenarios inside a fresh sandbox at *root*.
///
/// `filter`: `None` = all; `Some(("short", _))` = the short set; otherwise the
/// first entry is a scenario name to run alone.
pub fn run(
    root: &Path,
    source: Option<&Path>,
    filter: Option<&str>,
    keep: bool,
    timeout: Duration,
) -> Result<RunOutcome> {
    let exe = std::env::current_exe().context("resolving the tsumugi binary")?;
    run_with_exe(root, source, filter, keep, timeout, &exe, &[])
}

/// Like [`run`], but with an explicit server binary and extra environment
/// (used by tests, and by `--env` on the CLI). `extra_env` is layered on top of
/// the sandbox whitelist, so it can carry e.g. `TSUMUGI_INJECT_FAIL`.
pub fn run_with_exe(
    root: &Path,
    source: Option<&Path>,
    filter: Option<&str>,
    keep: bool,
    timeout: Duration,
    exe: &Path,
    extra_env: &[(String, String)],
) -> Result<RunOutcome> {
    let paths = Paths::create(root)?;
    paths.assert_disjoint(source)?;
    init_git(&paths.repo)?;

    let selected: Vec<Scenario> = scenarios()
        .into_iter()
        .filter(|s| match filter {
            None => true,
            Some("short") => s.short,
            Some(name) => s.name == name,
        })
        .collect();
    if selected.is_empty() {
        bail!("no scenario matches {:?}", filter.unwrap_or(""));
    }

    let mut ran = 0usize;
    let mut commands: Vec<String> = Vec::new();

    for scenario in &selected {
        // Fresh database per scenario keeps runs independent and deterministic.
        let _ = std::fs::remove_file(&paths.db);
        acquire(source, &paths.db)?;
        let scenario_env = paths.env_with(&[extra_env, &scenario.env]);
        let mut mcp = Mcp::spawn(&paths, exe, &scenario_env)?;

        // Per-scenario wall-clock budget (the whole run is bounded by CI).
        let started = Instant::now();
        for step in &scenario.steps {
            if started.elapsed() > timeout {
                record_failure(&paths, scenario, step, &commands, "timeout")?;
                return Ok(RunOutcome::Timeout {
                    scenario: scenario.name.to_string(),
                    step: step.label.to_string(),
                });
            }
            commands.push(render_command(step));

            if let Some(failure) = run_step(&paths, exe, &mut mcp, step, &scenario_env)? {
                record_failure(&paths, scenario, step, &commands, &failure)?;
                return Ok(RunOutcome::ScenarioFailed {
                    scenario: scenario.name.to_string(),
                    step: step.label.to_string(),
                    detail: failure,
                });
            }

            if step.mutates {
                let check = check_db(&paths.db)?;
                if !check.is_clean() {
                    let detail = check.summary();
                    record_failure(&paths, scenario, step, &commands, &detail)?;
                    return Ok(RunOutcome::Violation {
                        scenario: scenario.name.to_string(),
                        step: step.label.to_string(),
                        check,
                    });
                }
            }
        }
        ran += 1;
    }

    // Success: drop the sandbox unless asked to keep it.
    if !keep {
        let _ = std::fs::remove_dir_all(root);
    }
    Ok(RunOutcome::Ok { ran })
}

/// Execute one step; `Ok(Some(reason))` means it failed its expectation.
fn run_step(
    paths: &Paths,
    exe: &Path,
    mcp: &mut Mcp,
    step: &Step,
    base_env: &[(String, String)],
) -> Result<Option<String>> {
    let step_env = paths.env_with(&[base_env, &step.env]);
    let (is_error, text) = match &step.action {
        Action::Tool { name, args } => {
            let result = mcp.call(name, args.clone())?;
            (result.is_error, result.text)
        }
        Action::Cli { args } => {
            let out = command(&paths.repo, exe, args, &step_env)?;
            (out.status.code() != Some(0), combined(&out))
        }
        Action::Shell { program, args } => {
            let out = command(&paths.repo, Path::new(program), args, &step_env)?;
            (out.status.code() != Some(0), combined(&out))
        }
    };

    let code = crate::errors::ErrorCode::classify(&text).as_str();
    match step.expect_error {
        Some(expected) => {
            if !is_error {
                return Ok(Some(format!(
                    "expected error {expected}, but the step succeeded: {text}"
                )));
            }
            if code != expected {
                return Ok(Some(format!(
                    "expected error {expected}, got {code}: {text}"
                )));
            }
        }
        None => {
            if is_error {
                return Ok(Some(format!("unexpected error ({code}): {text}")));
            }
        }
    }
    if let Some(needle) = step.expect_contains {
        if !text.contains(needle) {
            return Ok(Some(format!("output did not contain {needle:?}: {text}")));
        }
    }
    Ok(None)
}

fn combined(out: &std::process::Output) -> String {
    let mut text = String::from_utf8_lossy(&out.stdout).to_string();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    text
}

/// Run a program in *cwd* with exactly `env` (the caller supplies the full set).
fn command(
    cwd: &Path,
    program: &Path,
    args: &[&str],
    env: &[(String, String)],
) -> Result<std::process::Output> {
    let out = Command::new(program)
        .current_dir(cwd)
        .args(args)
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k.clone(), v.clone())))
        .output()
        .with_context(|| format!("running {}", program.display()))?;
    Ok(out)
}

fn render_command(step: &Step) -> String {
    match &step.action {
        Action::Tool { name, args } => format!("tool {name} {args}"),
        Action::Cli { args } => format!("cli {}", args.join(" ")),
        Action::Shell { program, args } => format!("shell {program} {}", args.join(" ")),
    }
}

/// Record the failure and keep the sandbox for inspection.
///
/// All recorded paths are sandbox-relative so the directory can be moved and
/// replayed; the only external reference is the source database, which
/// `sandbox replay --from` supplies.
fn record_failure(
    paths: &Paths,
    scenario: &Scenario,
    step: &Step,
    commands: &[String],
    detail: &str,
) -> Result<()> {
    let record = json!({
        "scenario": scenario.name,
        "failed_step": step.label,
        "detail": detail,
        "commands": commands,
    });
    std::fs::write(
        paths.root.join("failure.json"),
        serde_json::to_string_pretty(&record)?,
    )?;
    eprintln!("sandbox kept at {}", paths.root.display());
    eprintln!("scenario {} failed at step {}", scenario.name, step.label);
    eprintln!("{detail}");
    Ok(())
}

/// Create an empty git repository inside the sandbox so git scenarios never
/// touch a real repository.
fn init_git(repo: &Path) -> Result<()> {
    let out = Command::new("git")
        .args(["init", "-q"])
        .current_dir(repo)
        .output();
    match out {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => bail!(
            "git init failed: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        ),
        Err(e) => bail!("git is required for the sandbox: {e}"),
    }
}

// --------------------------------------------------------------------------- //
// replay
// --------------------------------------------------------------------------- //

/// Re-run the scenario recorded in a kept sandbox directory and report whether
/// it fails the same way.
pub fn replay(dir: &Path, source: Option<&Path>) -> Result<RunOutcome> {
    let failure_path = dir.join("failure.json");
    let record: Value = serde_json::from_str(
        &std::fs::read_to_string(&failure_path)
            .with_context(|| format!("reading {}", failure_path.display()))?,
    )?;
    let scenario = record["scenario"]
        .as_str()
        .context("failure.json has no scenario")?
        .to_string();
    let root = std::env::temp_dir().join(format!("tsumugi-sandbox-{}", crate::ulid::new_ulid()));
    std::fs::create_dir_all(&root)?;
    run(
        &root,
        source,
        Some(&scenario),
        false,
        Duration::from_secs(300),
    )
}
