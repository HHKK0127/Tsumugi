// SPDX-License-Identifier: MIT OR Apache-2.0
//! `git diff` execution and unified-diff parsing for `sync_comments` (spec 3.2).
//!
//! Parsing is deliberately narrow: it only cares about `+`/`-` lines that look
//! like TODO comments, plus file renames. Non-ASCII paths are preserved by
//! passing `-c core.quotePath=false` to git.

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result};
use regex::Regex;

/// A comment added on the new side of the diff.
#[derive(Debug, Clone)]
pub struct AddedComment {
    pub file: String,
    pub line: i64,
    pub kind: String,
    pub text: String,
}

/// A comment removed on the old side of the diff (file + raw text).
#[derive(Debug, Clone)]
pub struct RemovedComment {
    pub file: String,
    pub text: String,
}

/// Everything we extract from a diff in one pass.
#[derive(Debug, Default)]
pub struct DiffParse {
    pub added: Vec<AddedComment>,
    pub removed: Vec<RemovedComment>,
    pub renames: Vec<(String, String)>,
}

/// Files larger than this are skipped (mirrors the scanner's guard).
pub const MAX_FILE_BYTES: u64 = 512 * 1024;

/// Git's well-known empty tree hash, used when `HEAD~1` does not exist (the
/// first commit) so the diff still yields the initial files.
const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// Run `git diff` with settings that keep paths intact.
///
/// `from` is `"staged"` (index vs HEAD) or anything else (previous commit vs
/// HEAD). `core.quotePath=false` stops git from octal-escaping non-ASCII paths.
pub fn run_git_diff(root: &Path, from: &str) -> Result<String> {
    let mut cmd = Command::new("git");
    cmd.current_dir(root).args([
        "-c",
        "core.quotePath=false",
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--find-renames",
        "-U0",
    ]);
    if from == "staged" {
        cmd.arg("--cached");
    } else {
        cmd.args(["HEAD~1", "HEAD"]);
    }
    let output = cmd
        .output()
        .with_context(|| format!("running git diff in {}", root.display()))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).to_string());
    }
    // `HEAD~1` does not exist on a repository's first commit (or a shallow
    // clone). Diff against the empty tree instead, so the initial commit's
    // comments are imported rather than aborting the sync.
    if from != "staged" {
        let mut fallback = Command::new("git");
        fallback.current_dir(root).args([
            "-c",
            "core.quotePath=false",
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--find-renames",
            "-U0",
            EMPTY_TREE,
            "HEAD",
        ]);
        if let Ok(output) = fallback.output() {
            if output.status.success() {
                return Ok(String::from_utf8_lossy(&output.stdout).to_string());
            }
        }
    }
    anyhow::bail!(
        "git diff failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    )
}

/// Parse a unified diff, extracting added/removed comments and renames.
///
/// Additions are attributed to the **new** path (`+++`) and removals to the
/// **old** path (`---`), so deleting a file still surfaces its removed comments
/// (where `+++` is `/dev/null`). `/dev/null` marks "no path on this side".
pub fn parse_unified_diff(diff: &str, pattern: &Regex, kinds: &[String], root: &Path) -> DiffParse {
    let mut out = DiffParse::default();
    let mut old_file = String::new();
    let mut new_file = String::new();
    let mut line_no: i64 = 0;
    let mut skip_add = false;
    let mut rename_from: Option<String> = None;

    for raw in diff.lines() {
        if raw.starts_with("diff --git ") {
            old_file.clear();
            new_file.clear();
            skip_add = false;
            rename_from = None;
            continue;
        }
        if let Some(rest) = raw.strip_prefix("rename from ") {
            rename_from = Some(rest.to_string());
            continue;
        }
        if let Some(rest) = raw.strip_prefix("rename to ") {
            if let Some(from) = rename_from.take() {
                out.renames.push((from, rest.to_string()));
            }
            continue;
        }
        if raw.starts_with("R100\t") || raw.starts_with("R0") {
            let parts: Vec<&str> = raw.split('\t').collect();
            if parts.len() >= 3 {
                out.renames
                    .push((parts[1].to_string(), parts[2].to_string()));
            }
            continue;
        }
        if raw.starts_with("Binary files ") {
            skip_add = true;
            continue;
        }
        if let Some(path) = raw.strip_prefix("--- ") {
            let path = path.strip_prefix("a/").unwrap_or(path);
            old_file = if path == "/dev/null" {
                String::new()
            } else {
                path.to_string()
            };
            continue;
        }
        if let Some(path) = raw.strip_prefix("+++ ") {
            let path = path.strip_prefix("b/").unwrap_or(path);
            if path == "/dev/null" {
                new_file = String::new();
                skip_add = true;
            } else {
                new_file = path.to_string();
                if is_binary_or_big(root, &new_file) {
                    skip_add = true;
                }
            }
            continue;
        }
        if raw.starts_with("@@") {
            line_no = parse_new_start(raw);
            continue;
        }
        if raw == r"\ No newline at end of file" {
            continue;
        }

        if let Some(content) = raw.strip_prefix('+') {
            if !skip_add && !new_file.is_empty() {
                if let Some((kind, text)) = match_line(content, pattern, kinds) {
                    out.added.push(AddedComment {
                        file: new_file.clone(),
                        line: line_no,
                        kind,
                        text,
                    });
                }
            }
            line_no += 1;
        } else if let Some(content) = raw.strip_prefix('-') {
            if !old_file.is_empty() {
                if let Some((_, text)) = match_line(content, pattern, kinds) {
                    out.removed.push(RemovedComment {
                        file: old_file.clone(),
                        text,
                    });
                }
            }
        } else if raw.starts_with(' ') {
            line_no += 1;
        }
    }
    out
}

fn match_line(line: &str, pattern: &Regex, kinds: &[String]) -> Option<(String, String)> {
    if !kinds.iter().any(|kind| line.contains(kind.as_str())) {
        return None;
    }
    let caps = pattern.captures(line)?;
    Some((caps["kind"].to_uppercase(), caps["text"].trim().to_string()))
}

/// New-file start line from `@@ -a,b +c,d @@`.
fn parse_new_start(hunk: &str) -> i64 {
    hunk.split('+')
        .nth(1)
        .and_then(|rest| rest.split([',', ' ']).next())
        .and_then(|num| num.trim().parse::<i64>().ok())
        .unwrap_or(0)
}

fn is_binary_or_big(root: &Path, file: &str) -> bool {
    match std::fs::metadata(root.join(file)) {
        Ok(meta) => meta.len() > MAX_FILE_BYTES,
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::comments::build_pattern;

    fn kinds() -> Vec<String> {
        ["TODO", "FIXME"].iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_added_and_removed_and_renames() {
        let diff = "\
diff --git a/src/a.rs b/src/a.rs
index 111..222 100644
--- a/src/a.rs
+++ b/src/a.rs
@@ -3,0 +4,2 @@
+// TODO: added here
+let x = 1;
@@ -10 +11,0 @@
-// FIXME: gone
diff --git a/src/old.rs b/src/new.rs
similarity index 100%
rename from src/old.rs
rename to src/new.rs
";
        let pattern = build_pattern(&kinds()).unwrap();
        let parsed = parse_unified_diff(diff, &pattern, &kinds(), Path::new("."));
        assert_eq!(parsed.added.len(), 1);
        assert_eq!(parsed.added[0].file, "src/a.rs");
        assert_eq!(parsed.added[0].line, 4);
        assert_eq!(parsed.added[0].text, "added here");
        assert_eq!(parsed.removed.len(), 1);
        assert_eq!(parsed.removed[0].text, "gone");
        assert_eq!(
            parsed.renames,
            vec![("src/old.rs".to_string(), "src/new.rs".to_string())]
        );
    }

    #[test]
    fn skips_binary_and_headers() {
        let diff = "\
diff --git a/img.png b/img.png
Binary files a/img.png and b/img.png differ
diff --git a/x.rs b/x.rs
--- a/x.rs
+++ b/x.rs
@@ -1 +1 @@
-// TODO old
+// TODO new
";
        let pattern = build_pattern(&kinds()).unwrap();
        let parsed = parse_unified_diff(diff, &pattern, &kinds(), Path::new("."));
        assert_eq!(parsed.added.len(), 1);
        assert_eq!(parsed.added[0].file, "x.rs");
        assert_eq!(parsed.removed.len(), 1);
    }

    #[test]
    fn deletion_is_attributed_to_the_old_path() {
        // acceptance 30: `+++` is /dev/null, so removals must use `---`.
        let diff = "\
diff --git a/gone.rs b/gone.rs
deleted file mode 100644
--- a/gone.rs
+++ /dev/null
@@ -1 +0,0 @@
-// TODO: removed with the file
";
        let pattern = build_pattern(&kinds()).unwrap();
        let parsed = parse_unified_diff(diff, &pattern, &kinds(), Path::new("."));
        assert!(parsed.added.is_empty());
        assert_eq!(parsed.removed.len(), 1);
        assert_eq!(parsed.removed[0].file, "gone.rs");
    }
}
