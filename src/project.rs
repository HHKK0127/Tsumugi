// SPDX-License-Identifier: MIT OR Apache-2.0
//! Resolve which project the current session belongs to.
//!
//! Resolving the project root automatically prevents the "home split": an agent
//! running from `$HOME` keeps writing to the real project's ledger instead of
//! silently creating a second one under the home directory.

use std::path::{Path, PathBuf};

use crate::config::Config;

/// Files/directories that mark the root of a project.
pub const PROJECT_MARKERS: [&str; 5] = [
    ".git",
    ".hg",
    "opencode.json",
    "opencode.jsonc",
    ".opencode",
];

/// Environment variable that pins the active project.
pub const ENV_VAR: &str = "TSUMUGI_PROJECT";
/// Legacy spelling, still read for compatibility.
pub const ENV_VAR_LEGACY: &str = "OPENCODE_TODO_PROJECT";

/// Why a particular root was chosen (useful for `project_info`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    Explicit,
    Env,
    Marker,
    ConfigDefault,
    Cwd,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Reason::Explicit => "explicit",
            Reason::Env => "env",
            Reason::Marker => "marker",
            Reason::ConfigDefault => "config-default",
            Reason::Cwd => "cwd",
        }
    }
}

fn normalise(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Walk upwards from *start* looking for a project marker.
pub fn find_marker_root(start: &Path) -> Option<PathBuf> {
    let start = normalise(start);
    for candidate in start.ancestors() {
        if PROJECT_MARKERS
            .iter()
            .any(|marker| candidate.join(marker).exists())
        {
            return Some(candidate.to_path_buf());
        }
    }
    None
}

/// Return the project root and the reason it was selected.
///
/// Resolution order: `explicit` -> `OPENCODE_TODO_PROJECT` -> nearest marker
/// ancestor -> configured default -> `cwd`.
pub fn resolve_project_root(
    explicit: Option<&str>,
    cwd: &Path,
    home: &Path,
    config: &Config,
) -> (PathBuf, Reason) {
    if let Some(value) = explicit {
        if !value.trim().is_empty() {
            return (normalise(Path::new(value)), Reason::Explicit);
        }
    }

    if let Some(value) = crate::config::env_first(&[ENV_VAR, ENV_VAR_LEGACY]) {
        return (normalise(Path::new(&value)), Reason::Env);
    }

    let home_norm = normalise(home);

    if let Some(root) = find_marker_root(cwd) {
        // A marker located exactly at $HOME (e.g. `~/.opencode`) is not a real
        // project. Prefer the configured default so home runs do not fork the
        // ledger — this is the "home split" the environment guide warns about.
        if normalise(&root) == home_norm {
            if let Some(default) = &config.default_project {
                return (normalise(Path::new(default)), Reason::ConfigDefault);
            }
        }
        return (root, Reason::Marker);
    }

    let cwd_norm = normalise(cwd);
    if cwd_norm == home_norm || home_norm.starts_with(&cwd_norm) {
        if let Some(default) = &config.default_project {
            return (normalise(Path::new(default)), Reason::ConfigDefault);
        }
    }

    (cwd_norm, Reason::Cwd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn clear_env() {
        std::env::remove_var(ENV_VAR);
        std::env::remove_var(ENV_VAR_LEGACY);
    }

    #[test]
    fn explicit_argument_wins() {
        clear_env();
        let tmp = tempfile::tempdir().unwrap();
        let (root, reason) = resolve_project_root(
            Some(tmp.path().join("explicit").to_str().unwrap()),
            tmp.path(),
            tmp.path(),
            &Config::default(),
        );
        assert_eq!(reason, Reason::Explicit);
        assert!(root.ends_with("explicit"));
    }

    #[test]
    fn marker_in_subdirectory_is_found() {
        clear_env();
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("repo");
        let nested = project.join("src/deep");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(project.join(".git")).unwrap();

        let (root, reason) = resolve_project_root(None, &nested, tmp.path(), &Config::default());
        assert_eq!(reason, Reason::Marker);
        assert_eq!(root, std::fs::canonicalize(&project).unwrap());
    }

    #[test]
    fn marker_at_home_prefers_configured_default() {
        clear_env();
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(home.join(".opencode")).unwrap();
        let default = tmp.path().join("default-project");
        std::fs::create_dir_all(&default).unwrap();

        let config = Config {
            default_project: Some(default.to_str().unwrap().to_string()),
            ..Config::default()
        };
        let (root, reason) = resolve_project_root(None, &home, &home, &config);
        assert_eq!(reason, Reason::ConfigDefault);
        assert_eq!(root, std::fs::canonicalize(&default).unwrap());
    }

    #[test]
    fn cwd_is_used_as_last_resort() {
        clear_env();
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();

        let (root, reason) = resolve_project_root(None, &work, &home, &Config::default());
        assert_eq!(reason, Reason::Cwd);
        assert_eq!(root, std::fs::canonicalize(&work).unwrap());
    }
}
