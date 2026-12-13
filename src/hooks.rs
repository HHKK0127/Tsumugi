// SPDX-License-Identifier: MIT OR Apache-2.0
//! `hook_install` (spec 3.2).
//!
//! Installs a `pre-commit` hook that keeps `docs/todo.md` in sync. Commands use
//! the absolute path of the running binary, because hooks run with a minimal
//! `PATH`; a bare `tsumugi` would silently fail under `|| true`.

use std::path::Path;

use anyhow::{bail, Context, Result};

/// Marker that delimits the managed block.
pub const BEGIN: &str = "# tsumugi";
pub const END: &str = "# tsumugi end";
const LEGACY_BEGIN: &str = "# opencode-todo";
const LEGACY_END: &str = "# opencode-todo end";

/// Result of installing the hook.
#[derive(Debug)]
pub enum HookOutcome {
    /// The hook was written (or updated). `locked` is false when `flock` was
    /// unavailable and the block runs unserialized.
    Installed {
        path: std::path::PathBuf,
        locked: bool,
    },
    /// A foreign hook manager is present; the caller must add the block by hand.
    Manual {
        manager: &'static str,
        block: String,
    },
}

/// The managed block, using the absolute path of `exe` (shell-quoted so paths
/// containing spaces still work). When `use_lock` is set, the whole body is
/// wrapped in an advisory `flock` on `<db>.hook.lock` so a concurrent agent
/// write cannot make `sync` exceed its `busy_timeout`.
pub fn hook_block(exe: &Path, db: &Path, use_lock: bool) -> String {
    let q = shell_quote(&exe.display().to_string());
    let marker = crate::ops::DEFERRED_MARKER;
    let lock = shell_quote(&format!("{}.hook.lock", db.display()));
    let guard = if use_lock {
        format!(
            "exec 9>{lock}\n\
             flock -w \"${{TSUMUGI_HOOK_LOCK_TIMEOUT:-10}}\" 9 || {{ echo \"warn: lock timeout; skipping sync\" >&2; exit 0; }}\n"
        )
    } else {
        String::new()
    };
    format!(
        "{BEGIN}\n\
         {guard}\
         out=\"$({q} sync --apply --staged 2>&1 || true)\"\n\
         printf '%s\\n' \"$out\"\n\
         case \"$out\" in *\"{marker}\"*) {q} sync --full --apply || true ;; esac\n\
         {q} auto_archive --apply || true\n\
         # The hook writes docs/todo.md and `git add`s it on every commit, so\n\
         # it exports with `--notes none`: the notes made the file ~1.6 MB and\n\
         # the per-commit diff unusable. The CLI default stays `full`, so a\n\
         # human running `tsumugi export` still gets the notes.\n\
         {q} export --notes none || true\n\
         p=\"$({q} export-path)\" && [ -n \"$p\" ] && git add \"$p\" || true\n\
         {END}\n"
    )
}

/// Whether a `flock` executable is on `PATH`.
pub fn flock_available() -> bool {
    std::env::var_os("PATH")
        .map(|paths| {
            std::env::split_paths(&paths).any(|dir| {
                let candidate = dir.join("flock");
                candidate.is_file()
            })
        })
        .unwrap_or(false)
}

/// POSIX single-quote a string, escaping embedded single quotes.
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Detect a hook manager that owns `.git/hooks`.
pub fn detect_foreign_manager(root: &Path) -> Option<&'static str> {
    if root.join(".husky").is_dir() {
        return Some("husky");
    }
    for name in ["lefthook.yml", "lefthook.yaml", ".lefthook.yml"] {
        if root.join(name).exists() {
            return Some("lefthook");
        }
    }
    if root.join(".pre-commit-config.yaml").exists() {
        return Some("pre-commit");
    }
    None
}

/// Install (or update) the `pre-commit` hook, serializing with `flock` when it
/// is available.
pub fn hook_install(root: &Path, exe: &Path, db: &Path) -> Result<HookOutcome> {
    hook_install_with(root, exe, db, flock_available())
}

/// Like [`hook_install`] but with an explicit `use_lock` (for testing the
/// no-`flock` path).
pub fn hook_install_with(
    root: &Path,
    exe: &Path,
    db: &Path,
    use_lock: bool,
) -> Result<HookOutcome> {
    let block = hook_block(exe, db, use_lock);

    if let Some(manager) = detect_foreign_manager(root) {
        return Ok(HookOutcome::Manual { manager, block });
    }

    let hooks_dir = root.join(".git/hooks");
    if !root.join(".git").exists() {
        bail!(
            "not a git repository: {} has no .git directory",
            root.display()
        );
    }
    std::fs::create_dir_all(&hooks_dir).context("creating .git/hooks")?;
    let path = hooks_dir.join("pre-commit");

    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    let mut body = strip_block(&existing, BEGIN, END);
    body = strip_block(&body, LEGACY_BEGIN, LEGACY_END);
    let body = body.trim_end();

    let mut content = String::new();
    if !body.is_empty() {
        content.push_str(body);
        content.push_str("\n\n");
    }
    content.push_str(&block);

    std::fs::write(&path, content).context("writing pre-commit hook")?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&path)?.permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms)?;
    }

    Ok(HookOutcome::Installed {
        path,
        locked: use_lock,
    })
}

/// Remove a `[begin..end]` block, tolerating a legacy block with no end marker
/// (bounded to the known five-line body).
fn strip_block(content: &str, begin: &str, end: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    let mut lines = content.lines();
    while let Some(line) = lines.next() {
        if line.trim_end() == begin {
            let mut consumed = 0;
            for next in lines.by_ref() {
                consumed += 1;
                if next.trim_end() == end {
                    break;
                }
                if consumed > 40 {
                    break;
                }
            }
            continue;
        }
        out.push(line);
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> std::path::PathBuf {
        std::path::PathBuf::from("/tmp/x/todo.db")
    }

    #[test]
    fn block_uses_absolute_path() {
        let block = hook_block(Path::new("/opt/bin/tsumugi"), &db(), true);
        assert!(block.contains("'/opt/bin/tsumugi' sync --apply --staged"));
        assert!(block.starts_with(BEGIN));
        assert!(block.trim_end().ends_with(END));
        assert!(block.contains("[ -n \"$p\" ]"), "git add must be guarded");
        assert!(!block.contains("\ntsumugi sync")); // never a bare command
        assert!(block.contains("flock -w"), "wrapped in flock");
    }

    #[test]
    fn block_without_lock_has_no_flock() {
        let block = hook_block(Path::new("/opt/bin/tsumugi"), &db(), false);
        assert!(!block.contains("flock"), "{block}");
    }

    #[test]
    fn path_with_spaces_is_quoted() {
        let block = hook_block(Path::new("/opt/my tools/tsumugi"), &db(), true);
        assert!(block.contains("'/opt/my tools/tsumugi' sync"));
    }

    #[test]
    fn path_with_single_quote_is_escaped() {
        let block = hook_block(Path::new("/opt/it's/tsumugi"), &db(), true);
        assert!(block.contains("'/opt/it'\\''s/tsumugi'"));
    }

    #[test]
    fn install_is_idempotent_and_preserves_existing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".git/hooks")).unwrap();
        let hook = dir.path().join(".git/hooks/pre-commit");
        std::fs::write(&hook, "#!/bin/sh\necho existing\n").unwrap();

        hook_install(dir.path(), Path::new("/opt/bin/tsumugi"), &db()).unwrap();
        hook_install(dir.path(), Path::new("/opt/bin/tsumugi"), &db()).unwrap();

        let content = std::fs::read_to_string(&hook).unwrap();
        let markers = content.lines().filter(|l| l.trim_end() == BEGIN).count();
        assert_eq!(markers, 1, "one marker block");
        assert!(content.contains("echo existing"), "existing content kept");
        assert!(content.contains("'/opt/bin/tsumugi' sync"));
    }

    #[test]
    fn replaces_legacy_marker() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".git/hooks")).unwrap();
        let hook = dir.path().join(".git/hooks/pre-commit");
        std::fs::write(
            &hook,
            "# opencode-todo\nopencode-todo sync --apply --staged || true\nopencode-todo auto_archive --apply || true\nopencode-todo export || true\ngit add \"$(opencode-todo export-path)\"\n",
        )
        .unwrap();

        hook_install(dir.path(), Path::new("/opt/bin/tsumugi"), &db()).unwrap();
        let content = std::fs::read_to_string(&hook).unwrap();
        assert!(
            !content.contains("# opencode-todo"),
            "legacy marker removed"
        );
        let markers = content.lines().filter(|l| l.trim_end() == BEGIN).count();
        assert_eq!(markers, 1);
    }

    #[test]
    fn detects_husky() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".husky")).unwrap();
        match hook_install(dir.path(), Path::new("/opt/bin/tsumugi"), &db()).unwrap() {
            HookOutcome::Manual { manager, block } => {
                assert_eq!(manager, "husky");
                assert!(block.contains("/opt/bin/tsumugi"));
            }
            other => panic!("expected Manual, got {other:?}"),
        }
        assert!(!dir.path().join(".git/hooks/pre-commit").exists());
    }
}
