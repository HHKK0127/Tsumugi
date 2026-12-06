// SPDX-License-Identifier: MIT OR Apache-2.0
//! Domain types shared across the storage and server layers.

use chrono::{SecondsFormat, Utc};
use serde::Serialize;

/// Statuses an agent should treat as "still open".
pub const OPEN_STATUSES: [&str; 3] = ["todo", "in_progress", "blocked"];

/// Return the current UTC time as a compact ISO-8601 string (e.g. `2026-12-05T12:34:56Z`).
pub fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// The current instant, for callers that need to do date arithmetic before
/// formatting. Kept here so `plan.rs` can capture "now" without touching the
/// clock API directly.
pub fn utc_now() -> chrono::DateTime<Utc> {
    Utc::now()
}

/// Validate a `defer_until` value: strict UTC `YYYY-MM-DDTHH:MM:SSZ` (no
/// offsets, no local time, year ≤ 9999) and a real calendar date. Returns the
/// normalised string or a message for the `INVALID_TIMESTAMP` error.
pub fn parse_defer_until(value: &str) -> Result<String, String> {
    let v = value.trim();
    let shaped = v.len() == 20
        && v.ends_with('Z')
        && v.as_bytes()[4] == b'-'
        && v.as_bytes()[7] == b'-'
        && v.as_bytes()[10] == b'T'
        && v.as_bytes()[13] == b':'
        && v.as_bytes()[16] == b':'
        && v.as_bytes()[..4].iter().all(u8::is_ascii_digit);
    if !shaped {
        return Err(format!(
            "invalid timestamp: {value:?} (expected UTC YYYY-MM-DDTHH:MM:SSZ)"
        ));
    }
    chrono::NaiveDateTime::parse_from_str(v, "%Y-%m-%dT%H:%M:%SZ")
        .map_err(|_| format!("invalid timestamp: {value:?} (not a real UTC date/time)"))?;
    Ok(v.to_string())
}

/// Lifecycle state of a task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Todo,
    InProgress,
    Blocked,
    Done,
    Archived,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Todo => "todo",
            Status::InProgress => "in_progress",
            Status::Blocked => "blocked",
            Status::Done => "done",
            Status::Archived => "archived",
        }
    }

    pub fn is_done(self) -> bool {
        matches!(self, Status::Done | Status::Archived)
    }

    /// Parse a status, accepting common aliases (`active`, `completed`, ...).
    pub fn parse(value: &str) -> Result<Status, String> {
        let normalised = value.trim().to_lowercase().replace(['-', ' '], "_");
        let status = match normalised.as_str() {
            "todo" | "open" => Status::Todo,
            "in_progress" | "active" | "doing" | "inprogress" => Status::InProgress,
            "blocked" | "waiting" => Status::Blocked,
            "done" | "complete" | "completed" | "closed" => Status::Done,
            "archived" | "cancelled" | "canceled" => Status::Archived,
            other => {
                return Err(format!(
                    "unknown status {other:?}; expected one of todo, in_progress, blocked, done, archived"
                ))
            }
        };
        Ok(status)
    }
}

impl std::fmt::Display for Status {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Coarse priority bucket, ordered low -> urgent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Priority {
    Low,
    Medium,
    High,
    Urgent,
}

impl Priority {
    pub fn as_str(self) -> &'static str {
        match self {
            Priority::Low => "low",
            Priority::Medium => "medium",
            Priority::High => "high",
            Priority::Urgent => "urgent",
        }
    }

    /// Rank used when sorting (most urgent first).
    pub fn rank(self) -> u8 {
        match self {
            Priority::Urgent => 0,
            Priority::High => 1,
            Priority::Medium => 2,
            Priority::Low => 3,
        }
    }

    pub fn parse(value: &str) -> Result<Priority, String> {
        let normalised = value.trim().to_lowercase();
        let priority = match normalised.as_str() {
            "urgent" | "critical" | "p1" => Priority::Urgent,
            "high" | "p2" => Priority::High,
            "medium" | "normal" | "p3" => Priority::Medium,
            "low" | "minor" | "p4" => Priority::Low,
            other => {
                return Err(format!(
                    "unknown priority {other:?}; expected one of low, medium, high, urgent"
                ))
            }
        };
        Ok(priority)
    }
}

impl std::fmt::Display for Priority {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A free-form note attached to a task.
#[derive(Debug, Clone, Serialize)]
pub struct Note {
    pub body: String,
    pub created_at: String,
}

/// A single task (which may itself be the parent of subtasks).
#[derive(Debug, Clone, Serialize)]
pub struct Task {
    pub id: String,
    pub title: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub priority: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    pub position: i64,
    pub tags: Vec<String>,
    pub notes: Vec<Note>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
    /// Optimistic-locking counter; bumped on every write.
    pub version: i64,
    /// Zero-padded sort key; see [`crate::migrations::id_sort_key`].
    pub id_sort: String,
    /// Set on tasks that were merged into another task.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merged_into: Option<String>,
    /// Status to restore on `unmerge`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merged_from_status: Option<String>,
    /// Parent to restore on `unmerge`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merged_from_parent: Option<String>,
    /// Sort key to restore on `unmerge`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merged_from_sort: Option<String>,
    /// Why an archived task was archived.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archived_reason: Option<String>,
    /// When the task becomes ready again (UTC `YYYY-MM-DDTHH:MM:SSZ`), if set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_until: Option<String>,
    /// Soft-delete marker; `None` means the task is live.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deleted_at: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<Task>,
}
