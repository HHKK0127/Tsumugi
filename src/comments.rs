// SPDX-License-Identifier: MIT OR Apache-2.0
//! Scan source files for `TODO`/`FIXME`-style comment tags.
//!
//! Existing comments become first-class tasks. The scanner is deliberately
//! simple and language-agnostic: it looks for recognised keywords on a line and
//! captures the remainder of that line as the task body.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::Result;
use regex::Regex;

pub const DEFAULT_KINDS: [&str; 5] = ["TODO", "FIXME", "HACK", "XXX", "BUG"];

/// Skip files larger than this (guards against huge generated artefacts).
const MAX_FILE_BYTES: u64 = 1_500_000;

const BINARY_EXTENSIONS: [&str; 44] = [
    "png", "jpg", "jpeg", "gif", "webp", "ico", "bmp", "svgz", "pdf", "zip", "gz", "tar", "tgz",
    "bz2", "xz", "7z", "rar", "exe", "dll", "so", "dylib", "bin", "class", "jar", "pyc", "woff",
    "woff2", "ttf", "otf", "eot", "mp3", "mp4", "mov", "avi", "mkv", "wav", "ogg", "sqlite", "db",
    "o", "a", "rlib", "rmeta", "lock",
];

/// A single matched comment line.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Comment {
    pub path: String,
    pub line: usize,
    pub kind: String,
    pub text: String,
}

/// The outcome of a scan: the comments found, plus any files that could not be
/// read (permissions/I/O). Unreadable files must never be treated as "comment
/// removed" — their TODOs are simply unknown, not gone.
#[derive(Debug, Default)]
pub struct ScanResult {
    pub comments: Vec<Comment>,
    pub unreadable: Vec<String>,
}

pub fn build_pattern(kinds: &[String]) -> Result<Regex> {
    let alternation = kinds
        .iter()
        .map(|k| regex::escape(k))
        .collect::<Vec<_>>()
        .join("|");
    // `(?i)`: `TODO`, `Todo`, and `todo` are the same kind (`kind` is
    // normalised to upper case by the caller).
    Ok(Regex::new(&format!(
        r"(?i)\b(?P<kind>{alternation})\b\s*[:\-]?\s*(?P<text>.*)"
    ))?)
}

fn is_binary(path: &Path) -> bool {
    match path.extension().and_then(|e| e.to_str()) {
        Some(ext) => BINARY_EXTENSIONS.contains(&ext.to_lowercase().as_str()),
        None => false,
    }
}

/// Return every comment matching *kinds* under *targets*.
///
/// `targets` may contain files, directories, or glob patterns. Results are
/// de-duplicated by `(path, line)` and capped at `max_results`.
pub fn scan(
    targets: &[String],
    kinds: &[String],
    ignore_dirs: &[String],
    cwd: &Path,
    max_results: usize,
) -> Result<Vec<Comment>> {
    Ok(scan_report(targets, kinds, ignore_dirs, cwd, max_results)?.comments)
}

/// Like [`scan`], but also reports files that could not be read.
pub fn scan_report(
    targets: &[String],
    kinds: &[String],
    ignore_dirs: &[String],
    cwd: &Path,
    max_results: usize,
) -> Result<ScanResult> {
    let kinds: Vec<String> = if kinds.is_empty() {
        DEFAULT_KINDS.iter().map(|s| s.to_string()).collect()
    } else {
        kinds.iter().map(|k| k.to_uppercase()).collect()
    };
    let pattern = build_pattern(&kinds)?;
    let ignore: Vec<String> = ignore_dirs.to_vec();

    let targets: Vec<String> = if targets.is_empty() {
        vec![".".to_string()]
    } else {
        targets.to_vec()
    };

    let mut files: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();

    for target in &targets {
        if target.contains(['*', '?', '[']) {
            let pattern_path = if Path::new(target).is_absolute() {
                PathBuf::from(target)
            } else {
                cwd.join(target)
            };
            if let Some(pat) = pattern_path.to_str() {
                for entry in glob::glob(pat).into_iter().flatten().flatten() {
                    if entry.is_file() && seen.insert(entry.clone()) {
                        files.push(entry);
                    }
                }
            }
            continue;
        }

        let path = if Path::new(target).is_absolute() {
            PathBuf::from(target)
        } else {
            cwd.join(target)
        };

        if path.is_dir() {
            let ignore = ignore.clone();
            let walker = ignore::WalkBuilder::new(&path)
                .standard_filters(true)
                // Scan hidden files/dirs too (e.g. `.github/`), so a TODO there
                // is not silently missed. `ignore_dirs` still excludes `.git`.
                .hidden(false)
                .filter_entry(move |entry| {
                    let name = entry.file_name().to_string_lossy();
                    !ignore.iter().any(|dir| dir.as_str() == name.as_ref())
                })
                .build();
            for entry in walker.flatten() {
                let p = entry.path();
                if p.is_file() && seen.insert(p.to_path_buf()) {
                    files.push(p.to_path_buf());
                }
            }
        } else if path.is_file() && seen.insert(path.clone()) {
            files.push(path);
        }
    }

    // Sort so the scan order is deterministic (the `new` cap must truncate the
    // same set on every run; filesystem walk order is not stable).
    files.sort();

    let mut results = Vec::new();
    let mut unreadable: Vec<String> = Vec::new();
    let mut seen_keys: HashSet<(String, usize)> = HashSet::new();
    for file in files {
        if is_binary(&file) {
            continue;
        }
        let size = file.metadata().map(|m| m.len()).unwrap_or(0);
        if size > MAX_FILE_BYTES {
            continue;
        }
        let rel = relative(&file, cwd);
        // Distinguish an I/O failure (unreadable) from binary content (not
        // valid UTF-8): only the former must keep a source out of `missing`.
        let bytes = match std::fs::read(&file) {
            Ok(bytes) => bytes,
            Err(_) => {
                unreadable.push(rel);
                continue;
            }
        };
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        for (idx, line) in text.lines().enumerate() {
            // The pattern is case-insensitive (`(?i)`), so a cheap uppercase
            // pre-filter would wrongly drop `// todo:`; match directly.
            let Some(caps) = pattern.captures(line) else {
                continue;
            };
            let lineno = idx + 1;
            if !seen_keys.insert((rel.clone(), lineno)) {
                continue;
            }
            results.push(Comment {
                path: rel.clone(),
                line: lineno,
                kind: caps["kind"].to_uppercase(),
                text: caps["text"].trim().to_string(),
            });
            if results.len() >= max_results {
                return Ok(ScanResult {
                    comments: results,
                    unreadable,
                });
            }
        }
    }
    Ok(ScanResult {
        comments: results,
        unreadable,
    })
}

fn relative(path: &Path, base: &Path) -> String {
    path.strip_prefix(base)
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| path.to_string_lossy().to_string())
}
