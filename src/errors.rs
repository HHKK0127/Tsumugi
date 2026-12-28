// SPDX-License-Identifier: MIT OR Apache-2.0
//! Persistent error log (M10).
//!
//! Failures are recorded to a JSONL file, never to the database: the DB itself
//! is often the thing that broke, and `activity_log` only survives successful
//! transactions. Each record is written with a single `O_APPEND` write so
//! concurrent processes do not interleave (records are kept under `PIPE_BUF`).

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{bail, Context, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};

/// The current signature scheme version (see M11).
pub const SIGV: u8 = 1;

/// Hard cap on a serialised record, well under `PIPE_BUF` (4096 on Linux).
const MAX_RECORD_BYTES: usize = 3_500;
const MAX_MESSAGE_CHARS: usize = 500;
const MAX_BACKTRACE_CHARS: usize = 1_500;
const MAX_ARG_STRING_CHARS: usize = 80;

/// Rotate once this many records exist, or when the newest record is this many
/// days newer than the oldest kept one.
const MAX_RECORDS: usize = 5_000;
const MAX_AGE_DAYS: i64 = 30;

/// Retention runs on every Nth write (and once at startup).
const RETAIN_EVERY: usize = 200;

static WRITES: AtomicUsize = AtomicUsize::new(0);

/// Known error codes. Anything unrecognised maps to [`ErrorCode::Internal`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    Blocked,
    WipLimit,
    VersionConflict,
    NotFound,
    Validation,
    Duplicate,
    InvalidTimestamp,
    NotReady,
    ForceReasonRequired,
    AlreadyInProgress,
    ForceOnDone,
    ForceOnArchived,
    Cycle,
    CrossProject,
    PlanTokenMismatch,
    Sql,
    Io,
    Panic,
    Internal,
}

impl ErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::Blocked => "BLOCKED",
            ErrorCode::WipLimit => "WIP_LIMIT",
            ErrorCode::VersionConflict => "VERSION_CONFLICT",
            ErrorCode::NotFound => "NOT_FOUND",
            ErrorCode::Validation => "VALIDATION",
            ErrorCode::Duplicate => "DUPLICATE",
            ErrorCode::InvalidTimestamp => "INVALID_TIMESTAMP",
            ErrorCode::NotReady => "NOT_READY",
            ErrorCode::ForceReasonRequired => "FORCE_REASON_REQUIRED",
            ErrorCode::AlreadyInProgress => "ALREADY_IN_PROGRESS",
            ErrorCode::ForceOnDone => "FORCE_ON_DONE",
            ErrorCode::ForceOnArchived => "FORCE_ON_ARCHIVED",
            ErrorCode::Cycle => "CYCLE",
            ErrorCode::CrossProject => "CROSS_PROJECT",
            ErrorCode::PlanTokenMismatch => "PLAN_TOKEN_MISMATCH",
            ErrorCode::Sql => "SQL",
            ErrorCode::Io => "IO",
            ErrorCode::Panic => "PANIC",
            ErrorCode::Internal => "INTERNAL",
        }
    }

    /// Parse a code string back (used when filtering / triaging).
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.to_uppercase().as_str() {
            "BLOCKED" => ErrorCode::Blocked,
            "WIP_LIMIT" => ErrorCode::WipLimit,
            "VERSION_CONFLICT" => ErrorCode::VersionConflict,
            "NOT_FOUND" => ErrorCode::NotFound,
            "VALIDATION" => ErrorCode::Validation,
            "DUPLICATE" => ErrorCode::Duplicate,
            "INVALID_TIMESTAMP" => ErrorCode::InvalidTimestamp,
            "NOT_READY" => ErrorCode::NotReady,
            "FORCE_REASON_REQUIRED" => ErrorCode::ForceReasonRequired,
            "ALREADY_IN_PROGRESS" => ErrorCode::AlreadyInProgress,
            "FORCE_ON_DONE" => ErrorCode::ForceOnDone,
            "FORCE_ON_ARCHIVED" => ErrorCode::ForceOnArchived,
            "CYCLE" => ErrorCode::Cycle,
            "CROSS_PROJECT" => ErrorCode::CrossProject,
            "PLAN_TOKEN_MISMATCH" => ErrorCode::PlanTokenMismatch,
            "SQL" => ErrorCode::Sql,
            "IO" => ErrorCode::Io,
            "PANIC" => ErrorCode::Panic,
            "INTERNAL" => ErrorCode::Internal,
            _ => return None,
        })
    }

    /// Resolve the code to log for an MCP tool error: prefer the explicit
    /// `structuredContent.error.code` when present (unknown codes become
    /// `INTERNAL`, never guessed from the message), and fall back to message
    /// classification only when no structured code is available.
    pub fn from_structured_code(code: Option<&str>, message: &str) -> Self {
        match code {
            Some(code) => Self::parse(code).unwrap_or(Self::Internal),
            None => Self::classify(message),
        }
    }

    /// Best-effort classification of a human-readable error message.
    pub fn classify(message: &str) -> Self {
        let m = message.to_lowercase();
        if m.contains("blocked by") || m.contains("blocked (") {
            ErrorCode::Blocked
        } else if m.contains("wip") || m.contains("in progress") && m.contains("limit") {
            ErrorCode::WipLimit
        } else if m.contains("conflict") || m.contains("version") && m.contains("modified") {
            ErrorCode::VersionConflict
        } else if m.contains("not found") || m.contains("missing") {
            ErrorCode::NotFound
        } else if m.contains("already exists") || m.contains("duplicate") {
            ErrorCode::Duplicate
        } else if m.contains("not_ready") {
            ErrorCode::NotReady
        } else if m.contains("force_reason_required") {
            ErrorCode::ForceReasonRequired
        } else if m.contains("already_in_progress") {
            ErrorCode::AlreadyInProgress
        } else if m.contains("force_on_done") {
            ErrorCode::ForceOnDone
        } else if m.contains("force_on_archived") {
            ErrorCode::ForceOnArchived
        } else if m.contains("invalid timestamp") {
            ErrorCode::InvalidTimestamp
        } else if m.contains("force reason required") || m.contains("reason is required") {
            ErrorCode::ForceReasonRequired
        } else if m.contains("already in progress") {
            ErrorCode::AlreadyInProgress
        } else if m.contains("force on done") || m.contains("cannot force a done") {
            ErrorCode::ForceOnDone
        } else if m.contains("force on archived") || m.contains("cannot force an archived") {
            ErrorCode::ForceOnArchived
        } else if m.contains("not ready") {
            ErrorCode::NotReady
        } else if m.contains("unknown status")
            || m.contains("unknown priority")
            || m.contains("invalid")
            || m.contains("must not be empty")
        {
            ErrorCode::Validation
        } else {
            ErrorCode::Internal
        }
    }

    /// Whether a backtrace is worth capturing for this code.
    fn wants_backtrace(self) -> bool {
        matches!(self, ErrorCode::Sql | ErrorCode::Io | ErrorCode::Panic)
    }
}

/// One error-log record. Fields beyond M10's minimum (`args`, `project_root`,
/// `sigv`, `schema_version`) exist so an old record can still be replayed and
/// re-bucketed by M11.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorRecord {
    pub at: String,
    pub actor: String,
    pub tool: String,
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default)]
    pub backtrace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<String>,
    #[serde(default)]
    pub args_truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<String>,
    #[serde(default)]
    pub sigv: u8,
    #[serde(default)]
    pub schema_version: u32,
}

/// The inputs needed to build a record.
pub struct RecordInput<'a> {
    pub tool: &'a str,
    pub code: ErrorCode,
    pub message: &'a str,
    pub task_id: Option<&'a str>,
    pub args: Option<&'a str>,
    pub args_truncated: bool,
    pub project_root: Option<&'a str>,
    pub backtrace: Option<&'a str>,
    pub schema_version: u32,
}

/// A handle to the error log at a specific path.
#[derive(Debug, Clone)]
pub struct Logger {
    path: PathBuf,
}

impl Logger {
    /// The logger for this process, honouring `TSUMUGI_ERROR_LOG`.
    pub fn from_env() -> Self {
        Logger { path: log_path() }
    }

    /// A logger writing to an explicit path (used by tests).
    pub fn with_path(path: impl Into<PathBuf>) -> Self {
        Logger { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Append one record. Never fails the caller: logging must not change the
    /// error being reported.
    pub fn record(&self, input: RecordInput<'_>) {
        let backtrace = if input.code.wants_backtrace() {
            input.backtrace.map(str::to_string)
        } else {
            None
        };
        let record = ErrorRecord {
            at: crate::models::now_iso(),
            actor: crate::store::current_actor(),
            tool: input.tool.to_string(),
            code: input.code.as_str().to_string(),
            message: input.message.to_string(),
            task_id: input.task_id.map(str::to_string),
            backtrace,
            args: input.args.map(str::to_string),
            args_truncated: input.args_truncated,
            project_root: input.project_root.map(str::to_string),
            sigv: SIGV,
            schema_version: input.schema_version,
        };
        let _ = self.append(&record);
        let n = WRITES.fetch_add(1, Ordering::Relaxed) + 1;
        if n.is_multiple_of(RETAIN_EVERY) {
            let _ = self.retain();
        }
    }

    /// Write one record as a single line, in a single `write`.
    fn append(&self, record: &ErrorRecord) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).context("create error-log directory")?;
            }
        }
        let mut line = fit_record(record);
        line.push('\n');
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .context("open error log")?;
        file.write_all(line.as_bytes())
            .context("append error log")?;
        Ok(())
    }

    /// All records, newest first, filtered by `since` (a duration or RFC3339)
    /// and `code`.
    pub fn read(
        &self,
        since: Option<&str>,
        code: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ErrorRecord>> {
        let text = match fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(err).context("read error log"),
        };
        let cutoff = match since {
            Some(value) => Some(parse_since(value)?),
            None => None,
        };
        let want_code = code.map(|c| c.to_uppercase());
        let mut out = Vec::new();
        for line in text.lines().rev() {
            if out.len() >= limit {
                break;
            }
            let Ok(record) = serde_json::from_str::<ErrorRecord>(line) else {
                continue;
            };
            if let Some(cutoff) = &cutoff {
                if record.at.as_str() < cutoff.as_str() {
                    continue;
                }
            }
            if let Some(want) = &want_code {
                if &record.code != want {
                    continue;
                }
            }
            out.push(record);
        }
        Ok(out)
    }

    /// Truncate the log to nothing. Appends resume afterwards.
    pub fn clear(&self) -> Result<()> {
        match OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&self.path)
        {
            Ok(_) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err).context("clear error log"),
        }
    }

    /// Drop old records: keep the newest `MAX_RECORDS` that are within
    /// `MAX_AGE_DAYS` of the newest record. Rewritten via temp + rename, so a
    /// failure leaves the original intact.
    pub fn retain(&self) -> Result<()> {
        let text = match fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(_) => return Ok(()),
        };
        let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
        if lines.len() <= MAX_RECORDS && !self.has_old(&lines) {
            return Ok(());
        }
        let reference = lines
            .last()
            .and_then(|l| serde_json::from_str::<ErrorRecord>(l).ok())
            .map(|r| r.at)
            .unwrap_or_else(crate::models::now_iso);
        let cutoff = days_before(&reference, MAX_AGE_DAYS);

        let mut kept: Vec<&str> = Vec::new();
        for line in lines.iter().rev() {
            if kept.len() >= MAX_RECORDS {
                break;
            }
            let at = serde_json::from_str::<ErrorRecord>(line)
                .map(|r| r.at)
                .unwrap_or_default();
            if at.as_str() < cutoff.as_str() {
                break;
            }
            kept.push(line);
        }
        kept.reverse();

        let tmp = self.path.with_extension("log.tmp");
        let mut body = kept.join("\n");
        if !body.is_empty() {
            body.push('\n');
        }
        if fs::write(&tmp, body.as_bytes()).is_err() {
            let _ = fs::remove_file(&tmp);
            return Ok(());
        }
        if fs::rename(&tmp, &self.path).is_err() {
            let _ = fs::remove_file(&tmp);
            return Ok(());
        }
        Ok(())
    }

    fn has_old(&self, lines: &[&str]) -> bool {
        let Some(last) = lines.last() else {
            return false;
        };
        let reference = serde_json::from_str::<ErrorRecord>(last)
            .map(|r| r.at)
            .unwrap_or_default();
        let cutoff = days_before(&reference, MAX_AGE_DAYS);
        lines.iter().any(|l| {
            serde_json::from_str::<ErrorRecord>(l)
                .map(|r| r.at < cutoff)
                .unwrap_or(false)
        })
    }
}

/// Install a panic hook that records `PANIC` before the default hook runs.
/// Call once at startup.
pub fn install_panic_hook(logger: Logger) {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let message = panic_message(info);
        let backtrace = std::backtrace::Backtrace::force_capture().to_string();
        logger.record(RecordInput {
            tool: "",
            code: ErrorCode::Panic,
            message: &message,
            task_id: None,
            args: None,
            args_truncated: false,
            project_root: None,
            backtrace: Some(&backtrace),
            schema_version: 0,
        });
        default(info);
    }));
}

fn panic_message(info: &std::panic::PanicHookInfo<'_>) -> String {
    if let Some(s) = info.payload().downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = info.payload().downcast_ref::<String>() {
        s.clone()
    } else {
        "panic".to_string()
    }
}

/// The error log path: `TSUMUGI_ERROR_LOG`, else `$XDG_DATA_HOME/tsumugi/errors.log`.
pub fn log_path() -> PathBuf {
    if let Ok(value) = std::env::var("TSUMUGI_ERROR_LOG") {
        if !value.is_empty() {
            return PathBuf::from(value);
        }
    }
    let base = std::env::var("XDG_DATA_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::config::home_dir().join(".local/share"));
    base.join("tsumugi/errors.log")
}

/// The signature ledger path (M11), beside the log.
pub fn signatures_path() -> PathBuf {
    log_path().with_file_name("errors.signatures.json")
}

/// One line per record: `at  code  tool  #id  message`.
pub fn render_human(records: &[ErrorRecord]) -> String {
    if records.is_empty() {
        return "no errors".to_string();
    }
    records
        .iter()
        .map(|record| {
            let mut parts = vec![record.at.clone(), record.code.clone(), record.tool.clone()];
            if let Some(root) = &record.project_root {
                parts.push(root.clone());
            }
            if let Some(id) = &record.task_id {
                parts.push(format!("#{id}"));
            }
            parts.push(record.message.clone());
            parts.join("  ")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// ---------------------------------------------------------------------- //
// formatting helpers
// ---------------------------------------------------------------------- //

/// Truncate to at most `max` characters, appending `…` when cut.
pub fn truncate_chars(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        return value.to_string();
    }
    let mut out: String = value.chars().take(max).collect();
    out.push('…');
    out
}

/// Truncate to at most `max` bytes on a char boundary, appending `…` when cut.
pub fn truncate_bytes(value: &str, max: usize) -> String {
    if value.len() <= max {
        return value.to_string();
    }
    let mut end = max;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = value[..end].to_string();
    out.push('…');
    out
}

fn fit_record(record: &ErrorRecord) -> String {
    let mut record = record.clone();
    record.message = truncate_chars(&record.message, MAX_MESSAGE_CHARS);
    record.backtrace = record
        .backtrace
        .map(|b| truncate_chars(&b, MAX_BACKTRACE_CHARS));
    let mut line = serde_json::to_string(&record).unwrap_or_default();
    if line.len() > MAX_RECORD_BYTES {
        record.backtrace = record.backtrace.map(|b| truncate_bytes(&b, 500));
        line = serde_json::to_string(&record).unwrap_or_default();
    }
    while line.len() > MAX_RECORD_BYTES && !record.message.is_empty() {
        let keep = record
            .message
            .len()
            .saturating_sub(line.len() - MAX_RECORD_BYTES + 8);
        record.message = truncate_bytes(&record.message, keep);
        line = serde_json::to_string(&record).unwrap_or_default();
    }
    line
}

/// Normalised tool arguments, plus whether any value was truncated.
#[derive(Debug)]
pub struct NormalizedArgs {
    pub json: String,
    pub truncated: bool,
}

/// A key is secret if it mentions one of these (or ends in `_key`).
fn is_secret_key(key: &str) -> bool {
    let lower = key.to_lowercase();
    lower.contains("token")
        || lower.contains("secret")
        || lower.contains("password")
        || lower.contains("authorization")
        || lower.contains("cookie")
        || lower.contains("key")
}

/// Serialise tool arguments for storage: real values (so the record can be
/// replayed), secret keys redacted, long strings cut to 80 chars. Keys are
/// emitted sorted so a log line is byte-stable regardless of JSON key order.
pub fn normalize_args(args: &serde_json::Value) -> Option<NormalizedArgs> {
    normalize_args_with_limit(args, MAX_ARG_STRING_CHARS)
}

/// Like [`normalize_args`] but with a configurable per-string character limit
/// (`0` keeps full strings).
pub fn normalize_args_with_limit(
    args: &serde_json::Value,
    max_chars: usize,
) -> Option<NormalizedArgs> {
    let serde_json::Value::Object(map) = args else {
        return None;
    };
    let mut truncated = false;
    let mut out: std::collections::BTreeMap<String, serde_json::Value> =
        std::collections::BTreeMap::new();
    for (key, value) in map {
        out.insert(
            key.clone(),
            normalize_arg_value(key, value, &mut truncated, max_chars),
        );
    }
    serde_json::to_string(&out)
        .ok()
        .map(|json| NormalizedArgs { json, truncated })
}

fn normalize_arg_value(
    key: &str,
    value: &serde_json::Value,
    truncated: &mut bool,
    max_chars: usize,
) -> serde_json::Value {
    if is_secret_key(key) {
        return serde_json::Value::String("***".to_string());
    }
    match value {
        serde_json::Value::String(s) => {
            if max_chars > 0 && s.chars().count() > max_chars {
                *truncated = true;
                serde_json::Value::String(truncate_chars(s, max_chars))
            } else {
                serde_json::Value::String(s.clone())
            }
        }
        serde_json::Value::Array(items) => serde_json::Value::Array(
            items
                .iter()
                .map(|v| normalize_arg_value(key, v, truncated, max_chars))
                .collect(),
        ),
        serde_json::Value::Object(map) => {
            let mut out: std::collections::BTreeMap<String, serde_json::Value> =
                std::collections::BTreeMap::new();
            for (k, v) in map {
                out.insert(k.clone(), normalize_arg_value(k, v, truncated, max_chars));
            }
            serde_json::to_value(out).unwrap_or(serde_json::Value::Null)
        }
        other => other.clone(),
    }
}

/// Parse a `--since` value: `30m` / `24h` / `7d`, or an RFC3339 timestamp.
/// Returns the cutoff as an ISO string (records older than it are excluded).
pub fn parse_since(value: &str) -> Result<String> {
    let trimmed = value.trim();
    if let Some(cutoff) = parse_duration(trimmed) {
        return Ok(cutoff);
    }
    // Validate it as RFC3339-ish by round-tripping through chrono.
    if chrono::DateTime::parse_from_rfc3339(trimmed).is_ok() {
        return Ok(trimmed.to_string());
    }
    anyhow::bail!("error: invalid --since value {value:?} (use 30m, 24h, 7d, or RFC3339)")
}

fn parse_duration(value: &str) -> Option<String> {
    let (num, unit) = value.split_at(value.len().checked_sub(1)?);
    let n: i64 = num.parse().ok()?;
    let seconds = match unit {
        "m" => n * 60,
        "h" => n * 3_600,
        "d" => n * 86_400,
        _ => return None,
    };
    Some(
        (crate::models::utc_now() - chrono::Duration::seconds(seconds))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    )
}

/// `reference - days`, both as ISO strings.
fn days_before(reference: &str, days: i64) -> String {
    let parsed = chrono::DateTime::parse_from_rfc3339(reference)
        .map(|d| d.with_timezone(&chrono::Utc))
        .unwrap_or_else(|_| crate::models::utc_now());
    (parsed - chrono::Duration::days(days)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

// ---------------------------------------------------------------------- //
// M11: signatures, ledger, triage
// ---------------------------------------------------------------------- //

/// Whether a code's backtrace participates in its signature ("INTERNAL family").
fn wants_frame(code: &str) -> bool {
    matches!(code, "INTERNAL" | "SQL" | "IO" | "PANIC")
}

/// Collapse volatile parts of a message so similar failures share a signature.
pub fn normalize_message(message: &str) -> String {
    let ts = Regex::new(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z?").unwrap();
    let path = Regex::new(r"(?:/[\w.\-+@]+)+").unwrap();
    let hex = Regex::new(r"\b[0-9a-fA-F]{8,}\b").unwrap();
    let id = Regex::new(r"#\d+").unwrap();
    let num = Regex::new(r"\d+").unwrap();
    let text = ts.replace_all(message, "<ts>");
    let text = path.replace_all(&text, "<path>");
    let text = hex.replace_all(&text, "<hex>");
    let text = id.replace_all(&text, "#n");
    num.replace_all(&text, "<n>").to_string()
}

/// The first stack frame, normalised (empty for expected errors).
fn top_frame(backtrace: &str) -> String {
    for line in backtrace.lines() {
        let trimmed = line.trim();
        if let Some((idx, rest)) = trimmed.split_once(": ") {
            if !idx.is_empty() && idx.chars().all(|c| c.is_ascii_digit()) {
                return normalize_message(rest);
            }
        }
        if let Some(rest) = trimmed.strip_prefix("at ") {
            return normalize_message(rest);
        }
    }
    String::new()
}

/// A stable 12-character signature for an error record.
pub fn signature(record: &ErrorRecord) -> String {
    let frame = if wants_frame(&record.code) {
        top_frame(record.backtrace.as_deref().unwrap_or(""))
    } else {
        String::new()
    };
    let material = format!(
        "sigv{}\u{0}{}\u{0}{}\u{0}{}\u{0}{}",
        record.sigv,
        record.tool,
        record.code,
        normalize_message(&record.message),
        frame
    );
    crate::hash::sha1_hex(material.as_bytes())
        .chars()
        .take(12)
        .collect()
}

/// One aggregated signature in the ledger.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Signature {
    pub sig: String,
    pub status: String,
    pub first_seen: String,
    pub last_seen: String,
    pub count: usize,
    /// How many of the current log's records were already folded into `count`.
    #[serde(default)]
    pub seen: usize,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub test: Option<String>,
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub tool: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub task_id: Option<String>,
    #[serde(default)]
    pub sigv: u8,
}

/// The signature ledger (a file beside the log, so it survives DB corruption).
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Ledger {
    #[serde(default)]
    pub signatures: BTreeMap<String, Signature>,
}

/// Load the ledger. `true` means the file was corrupt and was treated as empty.
pub fn load_ledger(path: &Path) -> (Ledger, bool) {
    match fs::read_to_string(path) {
        Ok(text) => match serde_json::from_str::<Ledger>(&text) {
            Ok(mut ledger) => {
                for entry in ledger.signatures.values_mut() {
                    if entry.sigv != SIGV {
                        entry.status = "stale".to_string();
                    }
                }
                (ledger, false)
            }
            Err(_) => (Ledger::default(), true),
        },
        Err(_) => (Ledger::default(), false),
    }
}

/// Persist the ledger (best-effort; failure must not break the caller).
pub fn save_ledger(path: &Path, ledger: &Ledger) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let text = serde_json::to_string_pretty(ledger)?;
    fs::write(path, text)?;
    Ok(())
}

/// Options for a `triage` query.
#[derive(Debug, Default)]
pub struct TriageOptions {
    pub since: Option<String>,
    pub code: Option<String>,
    pub tool: Option<String>,
    pub limit: usize,
}

/// Fold the log into the ledger and return the open signatures (count desc).
/// Returns the list and whether the ledger had to be regenerated.
pub fn triage(
    logger: &Logger,
    ledger_path: &Path,
    options: &TriageOptions,
) -> Result<(Vec<Signature>, bool)> {
    let records = logger.read(None, None, usize::MAX)?;
    let (mut ledger, recovered) = load_ledger(ledger_path);

    // Count occurrences of each signature in the current log.
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut firsts: BTreeMap<String, String> = BTreeMap::new();
    let mut lasts: BTreeMap<String, String> = BTreeMap::new();
    let mut latest: BTreeMap<String, ErrorRecord> = BTreeMap::new();
    for record in &records {
        let sig = signature(record);
        *counts.entry(sig.clone()).or_insert(0) += 1;
        firsts
            .entry(sig.clone())
            .and_modify(|v| {
                if record.at < *v {
                    *v = record.at.clone();
                }
            })
            .or_insert_with(|| record.at.clone());
        lasts.insert(sig.clone(), record.at.clone());
        latest.insert(sig.clone(), record.clone());
    }

    for (sig, log_count) in &counts {
        let first = firsts.get(sig).cloned().unwrap_or_default();
        let last = lasts.get(sig).cloned().unwrap_or_default();
        let meta = latest.get(sig);
        let entry = ledger
            .signatures
            .entry(sig.clone())
            .or_insert_with(|| Signature {
                sig: sig.clone(),
                status: "open".to_string(),
                first_seen: first.clone(),
                last_seen: last.clone(),
                count: 0,
                seen: 0,
                note: None,
                test: None,
                code: String::new(),
                tool: String::new(),
                message: String::new(),
                task_id: None,
                sigv: SIGV,
            });
        // New occurrences = log_count minus what was already folded in. A
        // shrinking log (rotation) cannot reveal new records.
        if *log_count >= entry.seen {
            entry.count += *log_count - entry.seen;
            entry.seen = *log_count;
        } else {
            entry.seen = *log_count;
        }
        if entry.first_seen.is_empty() || first < entry.first_seen {
            entry.first_seen = first;
        }
        if last > entry.last_seen {
            entry.last_seen = last;
        }
        if let Some(record) = meta {
            entry.code = record.code.clone();
            entry.tool = record.tool.clone();
            entry.message = record.message.clone();
            entry.task_id = record.task_id.clone();
        }
        entry.sigv = SIGV;
    }

    save_ledger(ledger_path, &ledger)?;

    let cutoff = match options.since.as_deref() {
        Some(value) => Some(parse_since(value)?),
        None => None,
    };
    let want_code = options.code.as_ref().map(|c| c.to_uppercase());
    let mut list: Vec<Signature> = ledger
        .signatures
        .values()
        .filter(|entry| !matches!(entry.status.as_str(), "fixed" | "wontfix" | "stale"))
        .filter(|entry| want_code.as_ref().map(|c| &entry.code == c).unwrap_or(true))
        .filter(|entry| {
            options
                .tool
                .as_ref()
                .map(|t| &entry.tool == t)
                .unwrap_or(true)
        })
        .filter(|entry| {
            cutoff
                .as_ref()
                .map(|c| entry.last_seen.as_str() >= c.as_str())
                .unwrap_or(true)
        })
        .cloned()
        .collect();
    list.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.sig.cmp(&b.sig)));
    if options.limit > 0 {
        list.truncate(options.limit);
    }
    Ok((list, recovered))
}

/// `triage` output: one line per signature, count descending.
pub fn render_triage(signatures: &[Signature]) -> String {
    if signatures.is_empty() {
        return "no open errors".to_string();
    }
    signatures
        .iter()
        .map(|entry| {
            format!(
                "{}  {}x  last {}  {}  {}  {}",
                entry.sig,
                entry.count,
                short_ts(&entry.last_seen),
                entry.code,
                entry.tool,
                entry.message
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `2026-12-05T03:11:20Z` -> `2026-12-05T03:11Z`.
fn short_ts(value: &str) -> String {
    if value.len() >= 17 && value.as_bytes().get(16) == Some(&b':') {
        format!("{}Z", &value[..16])
    } else {
        value.to_string()
    }
}

/// Records whose signature equals `sig`, newest first.
pub fn occurrences(logger: &Logger, sig: &str, limit: usize) -> Result<Vec<ErrorRecord>> {
    let records = logger.read(None, None, usize::MAX)?;
    Ok(records
        .into_iter()
        .filter(|record| signature(record) == sig)
        .take(limit)
        .collect())
}

/// `triage show` output: every occurrence with args, root, and backtrace.
pub fn render_show(sig: &str, records: &[ErrorRecord]) -> String {
    if records.is_empty() {
        return format!("no occurrences for {sig}");
    }
    let mut out = format!("{sig}  {}x\n", records.len());
    for record in records {
        out.push_str(&format!(
            "\n{}  {}  {}\n",
            record.at, record.code, record.tool
        ));
        if let Some(id) = &record.task_id {
            out.push_str(&format!("  task: #{id}\n"));
        }
        if let Some(root) = &record.project_root {
            out.push_str(&format!("  root: {root}\n"));
        }
        if let Some(args) = &record.args {
            out.push_str(&format!("  args: {args}\n"));
        }
        out.push_str(&format!("  message: {}\n", record.message));
        if let Some(bt) = &record.backtrace {
            if let Some(frame) = bt.lines().find(|l| !l.trim().is_empty()) {
                out.push_str(&format!("  frame: {}\n", frame.trim()));
            }
        }
    }
    out.trim_end().to_string()
}

/// Mark a signature resolved (`fixed`) or `wontfix`. A note is required, and a
/// `--test` path must exist.
pub fn set_status(
    ledger_path: &Path,
    sig: &str,
    status: &str,
    note: &str,
    test: Option<&Path>,
) -> Result<()> {
    if note.trim().is_empty() {
        bail!("error: --note is required");
    }
    if let Some(path) = test {
        if !path.exists() {
            bail!("error: test file not found: {}", path.display());
        }
    }
    let (mut ledger, _) = load_ledger(ledger_path);
    let entry = ledger
        .signatures
        .get_mut(sig)
        .ok_or_else(|| anyhow::anyhow!("error: unknown signature {sig}"))?;
    entry.status = status.to_string();
    entry.note = Some(note.to_string());
    if let Some(path) = test {
        entry.test = Some(path.display().to_string());
    }
    save_ledger(ledger_path, &ledger)
}

/// A self-contained Markdown report for one signature.
pub fn render_export(entry: &Signature, records: &[ErrorRecord], doctor: &str) -> String {
    let mut out = format!("# Error `{}`\n\n", entry.sig);
    out.push_str(&format!(
        "- code: {}\n- tool: {}\n- count: {}\n- first seen: {}\n- last seen: {}\n- sigv: {}\n- status: {}\n",
        entry.code, entry.tool, entry.count, entry.first_seen, entry.last_seen, entry.sigv, entry.status
    ));
    if let Some(note) = &entry.note {
        out.push_str(&format!("- note: {note}\n"));
    }
    if let Some(test) = &entry.test {
        out.push_str(&format!("- test: {test}\n"));
    }
    out.push_str(&format!("\n## Occurrences ({})\n", records.len()));
    for record in records {
        out.push_str(&format!("\n### {}\n\n", record.at));
        out.push_str(&format!("- message: {}\n", record.message));
        if let Some(root) = &record.project_root {
            out.push_str(&format!("- project: {root}\n"));
        }
        if let Some(args) = &record.args {
            out.push_str(&format!("- args: `{args}`\n"));
        }
        if let Some(id) = &record.task_id {
            out.push_str(&format!("- task: #{id}\n"));
        }
    }
    if let Some(record) = records.first() {
        let root = record.project_root.clone().unwrap_or_default();
        out.push_str(&format!(
            "\n## Reproduce\n\n```sh\ncd {root}\ntsumugi replay {}\n```\n",
            entry.sig
        ));
    }
    out.push_str("\n## doctor\n\n```\n");
    out.push_str(doctor);
    out.push_str("\n```\n");
    out
}

/// Re-run a recorded tool call via the MCP server, in the recorded project.
pub fn replay(
    bin: &Path,
    db: &Path,
    root: &Path,
    tool: &str,
    args: &serde_json::Value,
) -> Result<String> {
    use std::process::{Command, Stdio};
    let mut child = Command::new(bin)
        .arg("serve")
        .env("TSUMUGI_DB", db)
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("spawn replay server")?;
    let mut stdin = child.stdin.take().context("open replay stdin")?;
    writeln!(
        stdin,
        "{}",
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize",
            "params":{"protocolVersion":"2025-11-25","capabilities":{},
                      "clientInfo":{"name":"replay","version":"1"}}})
    )?;
    writeln!(
        stdin,
        "{}",
        serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"})
    )?;
    writeln!(
        stdin,
        "{}",
        serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call",
            "params":{"name": tool, "arguments": args}})
    )?;
    drop(stdin);
    let out = child.wait_with_output().context("wait for replay")?;
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(line) {
            if value.get("id").and_then(|i| i.as_i64()) == Some(2) {
                let content = &value["result"]["content"][0]["text"];
                return Ok(content.as_str().unwrap_or_default().to_string());
            }
        }
    }
    bail!("error: no response from replay")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structured_code_wins_and_unknown_is_internal() {
        assert_eq!(
            ErrorCode::from_structured_code(Some("NOT_READY"), "blocked by #1"),
            ErrorCode::NotReady,
            "an explicit structured code must not be overridden by the message"
        );
        assert_eq!(
            ErrorCode::from_structured_code(Some("NO_SUCH_CODE"), "invalid"),
            ErrorCode::Internal,
            "an unknown structured code is INTERNAL, not guessed from the message"
        );
        assert_eq!(
            ErrorCode::from_structured_code(None, "unknown status"),
            ErrorCode::Validation,
            "no structured code falls back to message classification"
        );
    }
}
