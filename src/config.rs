// SPDX-License-Identifier: MIT OR Apache-2.0
//! Filesystem locations and user configuration.
//!
//! Paths honour ``XDG_DATA_HOME`` / ``XDG_CONFIG_HOME`` (and the
//! ``OPENCODE_TODO_DB`` override) so tests never touch real user data.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub const APP_NAME: &str = "tsumugi";
/// Previous name, kept so paths and env vars can be discovered for migration.
pub const LEGACY_APP_NAME: &str = "opencode-todo";

/// Return the first non-empty value among `keys`.
pub fn env_first(keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        std::env::var(key)
            .ok()
            .filter(|value| !value.trim().is_empty())
    })
}

/// The current user's home directory (best effort).
pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn xdg_dir(env_var: &str, default: &str, name: &str) -> PathBuf {
    let base = std::env::var_os(env_var)
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(default));
    base.join(name)
}

/// Directory that holds the SQLite database.
pub fn data_dir() -> PathBuf {
    xdg_dir("XDG_DATA_HOME", ".local/share", APP_NAME)
}

/// Directory that holds the JSON configuration file.
pub fn config_dir() -> PathBuf {
    xdg_dir("XDG_CONFIG_HOME", ".config", APP_NAME)
}

/// Legacy data directory (from the `opencode-todo` era).
pub fn legacy_data_dir() -> PathBuf {
    xdg_dir("XDG_DATA_HOME", ".local/share", LEGACY_APP_NAME)
}

/// Legacy config directory (from the `opencode-todo` era).
pub fn legacy_config_dir() -> PathBuf {
    xdg_dir("XDG_CONFIG_HOME", ".config", LEGACY_APP_NAME)
}

/// Absolute path of the SQLite database file.
pub fn db_path() -> PathBuf {
    if let Some(value) = env_first(&["TSUMUGI_DB", "OPENCODE_TODO_DB"]) {
        return PathBuf::from(value);
    }
    data_dir().join("todo.db")
}

/// Legacy database path, used only for one-time migration.
pub fn legacy_db_path() -> PathBuf {
    legacy_data_dir().join("todo.db")
}

/// Absolute path of the configuration file.
pub fn config_path() -> PathBuf {
    config_dir().join("config.json")
}

/// Legacy configuration path.
pub fn legacy_config_path() -> PathBuf {
    legacy_config_dir().join("config.json")
}

/// Absolute path of the state file.
pub fn state_path() -> PathBuf {
    config_dir().join("state.json")
}

/// Legacy state path.
pub fn legacy_state_path() -> PathBuf {
    legacy_config_dir().join("state.json")
}

fn default_comment_kinds() -> Vec<String> {
    ["TODO", "FIXME", "HACK", "XXX", "BUG"]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

fn default_ignore_dirs() -> Vec<String> {
    [
        ".git",
        ".hg",
        ".svn",
        "node_modules",
        ".venv",
        "venv",
        "__pycache__",
        "dist",
        "build",
        ".mypy_cache",
        ".ruff_cache",
        ".pytest_cache",
        "target",
        ".gradle",
        "vendor",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

fn default_stale_days() -> u32 {
    14
}

fn default_true() -> bool {
    true
}

fn default_sync_max_new() -> usize {
    200
}

/// User-editable settings persisted as JSON.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub default_project: Option<String>,
    #[serde(default = "default_comment_kinds")]
    pub comment_kinds: Vec<String>,
    #[serde(default = "default_ignore_dirs")]
    pub ignore_dirs: Vec<String>,
    /// Reject `complete_task` calls that do not supply a `reason`.
    #[serde(default)]
    pub require_reason: bool,
    /// Auto-archive `done` tasks older than this many days (`None` = never).
    #[serde(default)]
    pub auto_archive_days: Option<u32>,
    /// Days after which a missing source comment triggers archiving.
    #[serde(default = "default_stale_days")]
    pub stale_days: u32,
    /// Where the Markdown export is written (`None` = `<project>/docs/todo.md`).
    #[serde(default)]
    pub export_path: Option<String>,
    #[serde(default = "default_true")]
    pub export_include_done: bool,
    #[serde(default = "default_true")]
    pub export_include_archived: bool,
    /// Fixed leaf id width (`None` = auto).
    #[serde(default)]
    pub export_id_width: Option<u32>,
    /// Merge exact-normalised duplicates automatically.
    #[serde(default)]
    pub auto_merge: bool,
    /// Maximum new tasks a single `sync_comments` run will create.
    #[serde(default = "default_sync_max_new")]
    pub sync_max_new: usize,
    /// Maximum characters per string value stored in error-log `args`
    /// (default 80; 0 = unlimited).
    #[serde(default = "default_error_args_max_chars")]
    pub error_args_max_chars: usize,
}

fn default_error_args_max_chars() -> usize {
    80
}

impl Default for Config {
    fn default() -> Self {
        Self {
            default_project: None,
            comment_kinds: default_comment_kinds(),
            ignore_dirs: default_ignore_dirs(),
            require_reason: false,
            auto_archive_days: None,
            stale_days: default_stale_days(),
            export_path: None,
            export_include_done: true,
            export_include_archived: true,
            export_id_width: None,
            auto_merge: false,
            sync_max_new: default_sync_max_new(),
            error_args_max_chars: default_error_args_max_chars(),
        }
    }
}

impl Config {
    /// Load configuration from disk, falling back to defaults on any error.
    pub fn load() -> Config {
        Self::load_from(&config_path())
    }

    pub fn load_from(path: &std::path::Path) -> Config {
        match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
            Err(_) => Config::default(),
        }
    }

    pub fn save(&self) -> anyhow::Result<()> {
        self.save_to(&config_path())
    }

    pub fn save_to(&self, path: &std::path::Path) -> anyhow::Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let text = serde_json::to_string_pretty(self)?;
        std::fs::write(path, format!("{text}\n"))?;
        Ok(())
    }
}
