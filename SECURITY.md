# Security

Tsumugi is a local tool: it runs on your machine, stores data in your home
directory, and drives `git` in the project it is pointed at. This page lists
exactly what it touches so you can decide whether to trust it.

## What tsumugi reads and writes

- **Database**: `$XDG_DATA_HOME/tsumugi/todo.db` (default
  `~/.local/share/tsumugi/todo.db`), or the path given by `--db` /
  `TSUMUGI_DB`. A one-time migration copies a legacy `opencode-todo` database
  here; the legacy file is left in place.
- **Config**: `~/.config/tsumugi/config.json` (read on start; written by
  `use_project`).
- **Error log**: `$XDG_DATA_HOME/tsumugi/errors.log` and
  `errors.signatures.json` (override with `TSUMUGI_ERROR_LOG`). The log records
  the tool name, error code, a normalised message, and the tool arguments with
  secret-looking keys (`token`, `key`, `secret`, `password`, `authorization`,
  `cookie`) replaced by `***`. Absolute paths are stored as-is, so treat the
  log as local-only.
- **Markdown export**: `<project>/docs/todo.md` by default (or
  `config.export_path`). This file is generated; do not hand-edit it.
- **Project files**: the scanner reads source files under the project root to
  import `TODO`/`FIXME` comments, honouring `ignore_dirs` and `.gitignore`.

## `git` and hooks

- `sync_comments` runs `git diff` in the project to find changed comments. It
  does not push, fetch, or modify history.
- `hook_install` writes or updates **`.git/hooks/pre-commit`** in the project.
  It only manages its own block, delimited by `# tsumugi` … `# tsumugi end`:
  - On reinstall it strips that block (and the legacy `# opencode-todo` block)
    and appends a fresh one, so it is idempotent and **never touches the rest
    of your hook**.
  - If a known hook manager (husky, lefthook, pre-commit) is detected, it does
    **not** write anything; it returns the block for you to add by hand.
  - The block runs `tsumugi sync --apply`, `auto_archive`,
    `export --notes first`, and `git add` on the export path, wrapped in an
    advisory `flock` so concurrent agent writes cannot make it fail.
    (`--notes first` keeps `docs/todo.md` small: the full note text made it
    ~1.6 MB and the hook `git add`s it on every commit.)
- To remove it, delete the `# tsumugi` … `# tsumugi end` block from
  `.git/hooks/pre-commit`.

## Privileges and network

- No network access. Tsumugi never phones home.
- No privilege escalation and no writes outside the paths above.
- `doctor` runs read-only unless you pass `--fix`, and `--fix` only repairs the
  four documented safe items (see the README).

## Reporting a vulnerability

Open a private security advisory on the repository
(<https://github.com/HHKK0127/Tsumugi/security/advisories/new>) rather than a
public issue, and include the version and a minimal reproduction.
