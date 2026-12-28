# Changelog

All notable changes to this project are documented here. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project
adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.3.1] - Unreleased

### Fixed

- **Sandbox rustdoc comments.** Move the `absolute` documentation back onto
  `absolute` and document `ensure_writable`; no runtime change.

## [0.3.0] - 2026-12-28

### Breaking

- **Unified MCP argument names.** `task_id` -> `task_ids` (always an array,
  including single-target tools such as `start_task`, `update_task`,
  `get_task`, `add_note`, `activity`, `unblocks`, `compact_apply`,
  `uncompact`, `unmerge`) and `note` -> `body` (`add_task`, `add_subtask`,
  `update_task`, `add_note`). Tool schemas expose only the new names.
- **`plan_token` hashing canonicalizes aliases, task-id spellings, and key
  order.** Old/new argument spellings, `1` / `#1` / `t#1` / zero-padded IDs,
  and equivalent requests produce the same token. `PLAN_TOKEN_MISMATCH`
  messages now say "state or arguments changed".

### Changed

- **Sandbox safety valve uses real conditions.** `SandboxPaths::assert_disjoint`
  no longer requires the sandbox root under `std::env::temp_dir()` / `TMPDIR`;
  it rejects overlap with the project (either direction) or the real database,
  escaping paths, and non-writable roots. Legitimate temporary directories
  such as `$RUNNER_TEMP` work without setting `TMPDIR`, and the Nightly
  workflow drops that workaround.
- **`doctor` ERROR_BURST ignores `PLAN_TOKEN_MISMATCH`.** Repeated stale
  plan-token retries are normal optimistic-lock behaviour and no longer emit
  the `ERROR_BURST` warning; real error bursts still warn.
- **Invalid MCP argument errors are more actionable.** `INVALID_PARAMS`
  keeps serde's message and appends every unexpected key (e.g.
  `- unexpected: content`), missing required fields (e.g.
  `- missing: title`), and a compact expected schema (e.g.
  `Expected: { task_ids?: string[]; body?: string; ... }`), so a mistyped
  key can be identified without fetching the full tool schema.

### Added

- **`list` JSON snapshot includes `assignee`.** The per-row `assignee` is
  included in the JSON snapshot and therefore moves the deterministic `etag`
  when it changes.
- **`TSUMUGI_TOOLS` presets.** `TSUMUGI_TOOLS=read` exposes 11 common
  read-only tools (the compaction family and `graph` / `critical_path` are
  excluded), `readwrite` exposes 25 day-to-day read/write tools, and `full`
  exposes all 37. Presets compose with comma-separated tool names; the
  default remains all 37 tools in 0.3.0 (narrowing the default is deferred to
  0.4.0).
- **CLI `add_task --assignee`.** The CLI twin of `add_task` now accepts
  `--assignee` like the MCP tool; the value is included in the dry-run
  `plan_token` and the JSON preview.
- **Configurable error-log argument truncation.** `config.json` accepts
  `error_args_max_chars` (default 80, `0` = unlimited) so long reasons and
  arguments can be retained for `errors` / `triage` diagnosis.

### Deprecated

- **Old MCP argument names `task_id` and `note` are accepted only in 0.3.0.**
  They remain as hidden `Option` aliases until 0.4.0, emit
  `deprecated: task_id -> task_ids` / `deprecated: note -> body` through the
  result warnings (`warnings` in JSON envelopes, `warn:` lines otherwise), and
  specifying both old and new names is `VALIDATION`. A schema guard test
  asserts no tool exposes the old names.

## [0.2.14] - 2026-12-17

### Added

- **Body compaction (`compact` / `compact_apply` / `uncompact`) CLI.** `compact
  --older-than <days> [--min-chars N] [--limit N] [--offset N] [--json]`
  lists old `done`/`archived` tasks whose body (description + notes) is at
  least N chars (default 200; `in_progress` and short bodies excluded),
  scoped to the current project, and returns the candidate bodies for a
  summarizer. The response carries `total` and `truncated` (`--limit` default
  10, 0 = all, `--offset` pages). `compact_apply <id> --summary <text>`
  replaces the body with one non-empty summary note (clearing description),
  archives the original description+notes as JSON in `activity_log`
  (`action=compact`, full text), preserves an `ai-todo:#N` `source_ref`
  marker, marks the task `compacted` (`show` exposes `compacted: true`), and
  refuses double compaction. `uncompact <id>` restores description+notes
  (with `created_at`) from the latest `compact` row. Both mutating commands
  support `--dry-run`/`--plan-token`; new invariants
  `COMPACTED_SUMMARY_EMPTY` and `COMPACTED_ORIGINAL_MISSING` check summary
  and archive integrity.
- **MCP compaction tools.** `compact`, `compact_apply`, and `uncompact` are
  now exposed over MCP with the same arguments as the CLI (`compact` is
  read-only without `dry_run`; `compact_apply`/`uncompact` accept `dry_run`
  and `plan_token`). Tool count is now 37 in the default unfiltered tool
  set.

### Fixed

- **`activity_log` replace boundary is centralized.** `after_replace_boundary`
  in `store/compact.rs` is shared by `is_compacted_conn`,
  `uncompact_state_conn`, `in_progress_since`, and the `COMPACTED_*`
  invariants. A `--replace` boundary now resets both the `compacted` marker
  and `elapsed_seconds`/`in_progress_since` for a reused task id, instead of
  reading activity rows that belong to the replaced task.

### Changed

- **`tools_note` server module.** Notes/activity/detail and lifecycle tools
  move out of `src/server/tools_task.rs` into `src/server/tools_note.rs`; its
  router is combined with the existing routers in `src/server.rs`, every
  server module is below 50 KB, and `tests/plan_gate.rs` scans
  `src/server.rs` plus all `src/server/*.rs` files. README clarifies that
  `--replace`'s `lossy:` activity notice means existing `activity_log` rows
  remain while `notes` etc. are lost.

## [0.2.13] - 2026-12-16

### Changed

- **Module split with no API or behaviour changes.** `src/store.rs` is split
  into `src/store/{mod,read,mutate,relations,merge,views,sources}.rs`
  (largest 49,683 bytes) and `src/server.rs` into the module root plus
  `src/server/{helpers,tools_task,tools_query,tools_admin}.rs`; the three
  `#[tool_router]` routers are combined in one place and all 34 tools remain
  visible to `#[tool_handler]`. Existing call paths are preserved by
  re-exports, no `pub` API was added, and no test file was changed.
- **N+1 queries removed from two read paths.** `get_active_tasks --ready-only`
  now selects open tasks with no open effective blocker in one query that
  reuses `effective_cte` (and batch-loads tags/notes), instead of calling
  `unresolved_blockers` per task. `ready --include-parents` fetches all
  ancestor task rows for the body ids in one recursive `anc` CTE query
  (body ids excluded, deduped) and batch-loads tags/notes instead of one
  `ancestor_ids` query per body task plus one `get_task` per ancestor.
  Measured on 47/223-task fixtures (debug build median): `ready-only`
  38.8/137.3 ms -> 7.3/15.4 ms; `include-parents` 17.9/66.6 ms ->
  12.8/32.6 ms; outputs identical.

## [0.2.12] - 2026-12-16

### Fixed

- **MCP error log uses `structuredContent.error.code`.** `log_tool_error` now
  reads the explicit code from the tool result (so `CodedError` codes such as
  `CYCLE`, `CROSS_PROJECT`, `PLAN_TOKEN_MISMATCH`, and a `NOT_READY` whose
  message says "blocked by" are logged with their real code instead of a
  message guess); `McpError` protocol errors and results without a code still
  fall back to `ErrorCode::classify`, and unknown codes map to `INTERNAL`.

### Changed

- **`import_markdown --replace` requires confirmation.** Applying `replace`
  now requires either `plan_token` (from a reviewed `dry_run`) or explicit
  `yes` (`--yes` on the CLI); with neither it stops with `VALIDATION` and
  writes nothing. `--dry-run` remains exempt and the `plan_token` mismatch
  path is unchanged. Applies to both the CLI and MCP tool.
- **`import_markdown --replace` writes an `action=replace` boundary marker.**
  The row is project-level and records `new_value = deleted=N imported=M`;
  `activity --task <id>` and `show` include only the newest `replace` marker
  (project-wide `activity` keeps every marker) so history before it is
  recognizable as another task reusing the same id. Existing `activity_log`
  rows remain (dangling `task_id` rows are tolerated; no invariant added), and
  notes/tags/sources/blockers/aliases still cascade. README documents the
  deletion scope (subtasks, trash, merged), that those cascaded rows cannot be
  restored (`restore_task` before `--replace` for trash), and bodyless
  duplicate comparisons using `title_sim` alone.

## [0.2.11] - 2026-12-16

### Fixed

- **`import_markdown --replace` preview/delete count includes subtasks.** The
  dry-run and write message counted `list_tasks` roots (e.g. 24), while the
  actual `DELETE` removed every task row in the project (e.g. 31 including
  subtasks). Both now use the exact row count that the replace deletes,
  including subtasks and soft-deleted rows.

## [0.2.10] - 2026-12-16

### Added

- **`duplicates --min-score <0..1>`.** Explicitly lower (or raise) the
  combined-score threshold; the default stays 0.50. Useful to rescue a real
  duplicate whose body was rewritten (which the geometric title*body score
  suppresses). MCP already exposes the same as `threshold`.

### Changed

- **`duplicates` shows the score breakdown.** CLI lines and MCP output now carry
  `score`, `title_sim`, `body_sim` (`-`/`null` when either side has no body),
  and `bonus` (shared file +0.10, overlapping tags +0.05), so `score` can be
  reconstructed from the printed fields: `min(1, title_sim * sqrt(body_sim) +
  bonus)` with bodies on both sides, `min(1, title_sim + bonus)` without
  bodies. The 0.50 threshold applies to that `score`.
- **README documents view query semantics.** A blocked task has status
  `blocked`; use `blocked:true` alone or `status:todo,blocked` (not
  `status:todo blocked:true`, which is empty), and `ready:true` /
  `blocked:true` are nearly complements.
- **`import_markdown --replace` dry-run reports deletions and additions.** Both
  CLI and MCP previews now say how many existing tasks in the project would be
  deleted and how many would be imported; the CLI token covers both counts. The
  write message names the replaced count. README documents that `--replace`
  deletes only the current project's tasks (other projects are unaffected).

## [0.2.9] - 2026-12-16

### Added

- **CLI `import_markdown`.** `tsumugi import_markdown <PATH>` mirrors the MCP
  tool (format 1/2, parents/sources/status): `--replace` overwrites a non-empty
  project, `--dry-run` prints the task count and a `plan_token`, and
  `--plan-token <t>` refuses a mismatch with `PLAN_TOKEN_MISMATCH` (exit 2,
  zero writes). `--allow-lossy` semantics: Markdown cannot restore notes,
  activity, blockers, or merge history; a file containing note lines (`> `) is
  refused unless `--allow-lossy` is passed, which accepts dropping the notes.
- **`restore --dry-run`.** The DB-level `restore <FILE>` now accepts
  `--dry-run`: it runs the read-only checks (existence, `integrity_check`,
  schema version / `--force`) and prints the task breakdown — live / archived /
  deleted — for both the backup and the current database, without writing
  anything or taking the server lock.

### Changed

- **`duplicates` compares task bodies.** `load_sim_inputs` now feeds the
  description and notes into `SimInput.body`; when both tasks have a body, the
  title score is corroborated geometrically (`title * sqrt(body)`), so a
  shared template title with unrelated bodies no longer pairs above the
  suggest threshold. Empty bodies keep the title-only score, and the
  `add_task` duplicate-title alias guard is unchanged.

### Fixed

- **MCP `import_markdown` dry-run errors are `VALIDATION`.** The preview path
  returned `INTERNAL` for a bad file/missing path while the write returned
  `VALIDATION`; both now use `VALIDATION`.
- **`restore` refuses a missing backup file.** Opening the path with SQLite
  created a 0-byte file, passed `integrity_check`, and replaced the database
  with an empty one. It now fails with `backup not found`; a corrupt file also
  reports `backup integrity check failed`.

## [0.2.8] - 2026-12-16

### Fixed

- **`plan_token` covers every request input.** In 0.2.7 the MCP token hashed
  only the preview lines, so changing fields the preview does not print
  (add_task status/description/blocks, add_note body of the same length,
  update_task note, complete/archive `with_subtasks`, start `reason`, export
  `reflow`, ...) still matched the token. The token now also hashes a canonical
  fingerprint of the tool arguments. The CLI token covers the note body, the
  force reason and add_subtask's `--force` the same way. A field-level suite
  asserts that changing each argument of each `dry_run` tool changes the
  token, and the schema field list is pinned so a new argument fails the test.
- **`update_task` `set_tags` actually applies.** `set_tags` alone was a silent
  no-op: `apply::commit`'s no-change guard did not count it as a side effect
  and the plan did not record a tag-set change. It is now a real diff line in
  the dry run and commits on both the CLI and MCP.
- **`archive_task` with `expected_version` honours `with_subtasks`.** The
  store's versioned status change hardcoded `with_subtasks = false`; it now
  takes the flag and archives descendants (the preview mentions them too).
- **`add_task` / `add_subtask` dry-run validates the parent and blockers.** A
  dry run previewed a missing, deleted, or merged parent/blocker (or a
  self-block by the id the new task would get) while the write refused; both
  now validate with the same codes (`NOT_FOUND` / `CROSS_PROJECT` /
  `VALIDATION`) before the preview, and the write path returns structured codes
  via `CodedError`. CLI `add_subtask --blocks` validates too.
- **`sync_comments` error classification.** Plan failures (git diff, comment
  scan/config) are `VALIDATION`; only store/IO failures at commit (locked,
  corrupt, or unwritable DB) are `INTERNAL`. Covered by a test.

## [0.2.7] - 2026-12-16

### Fixed

- **MCP dry-run validates before the preview.** `add_task` / `add_subtask`
  previewed an invalid priority or status that the real write refuses; both now
  return `VALIDATION` before building the preview. `views save` rejects a query
  that `parse_strict` refuses before the dry-run preview too.
- **MCP `plan_token` on every `dry_run` tool.** All 21 MCP tools that accept
  `dry_run` now return `structuredContent.plan_token` and accept an optional
  `plan_token` on the write. A mismatch is `PLAN_TOKEN_MISMATCH` with zero
  writes; omitting it keeps the old behaviour. This brings the CLI's
  dry-run/apply consistency guard to the main MCP surface.
- **`complete_task` dry-run no longer has an INTERNAL fallback.** The result
  match handles `Completed` as the success preview; failures map to their
  structured codes.
- **Error codes are typed, not parsed from message text (`CodedError`).**
  Plan/store failures now carry `CodedError { code, message }`; the MCP error
  mapper reads the code with `downcast_ref` instead of splitting an uppercase
  `CODE: ` prefix, so rewording a message can no longer turn a code into
  `INTERNAL`. Defer timestamp validation reports `INVALID_TIMESTAMP`.

### Changed

- **Error-code classification is typed rather than parsed from message text**
  (`commit_error` no longer inspects an uppercase `CODE: ` prefix).
- **`due` remains free text** (unvalidated); `defer_until` is strict UTC and
  rejects an invalid value with `INVALID_TIMESTAMP`.

## [0.2.6] - 2026-12-14

### Added

- **CLI `--plan-token` guards a reviewed dry-run.** Every write command that
  has `--dry-run` (add_task, add_subtask, add_note, update_task, start_task,
  complete_task, archive_task, unarchive_task) now prints a `plan_token` — a
  hash of the rendered plan, the project and the versions it was built from.
  Passing it back with `--plan-token <t>` replans and refuses on a mismatch
  with `PLAN_TOKEN_MISMATCH` (exit 2, zero writes), the same family as
  `VERSION_CONFLICT`. Omitting the token replans and re-validates as before;
  the token is a consistency guard, not a cache or a security boundary.
  `--json` dry-runs carry `plan_token` too.

### Changed

- **MCP `format: "json"` returns the M5 envelope.** `list_tasks`,
  `get_active_tasks` and `stats` used to return an older
  `{project, total, offset, count, tasks}` / `{project, stats}` shape for
  `format: "json"`. It is now the same as `json: true` (the `v`/`records`
  envelope). `format` stays deprecated; prefer `json`.

## [0.2.5] - 2026-12-14

### Added

- **`get_task` (tool 34).** Read one task in full: the same record as the CLI
  `show` (`notes`, `sources`, `activity`, `version`, `source_ref`,
  `archived_reason`, ...), returned as `structuredContent` and as text. Both
  surfaces are built from `ops::task_detail_json`, so they cannot drift.
- **`add_note` returns the new note id and version.** `structuredContent` is
  `{id, display_id, version, note_id}`, so the caller can reference the note
  without re-reading the task.
- **`add_task` / `add_subtask` take `quiet`.** `quiet: true` returns a one-line
  `Created #001.` instead of the full task detail.
- **`project_info` guides an empty project.** When the resolved project has no
  tasks, it lists up to three projects that do and points at `use_project`.

### Fixed

- **Every MCP error carries a code.** The bare `error_result` helper is gone;
  all errors go through `error_result_details` (`VALIDATION` for plan/ops
  checks, `INTERNAL` for store/IO). A dry run and a real run return the same
  code — `start_task` on a missing task is `NOT_FOUND` on both.
- **`add_subtask` no longer drops arguments.** `blocks` is written as real
  blockers and `force` reaches the duplicate-title guard; a missing parent is
  `NOT_FOUND` on both the dry run and the real run.
- **`commit` re-checks versions inside the write transaction.** A plan -> commit
  drift (a version bumped by another connection) is a `VERSION_CONFLICT`, not a
  silent merge.
- **`update_task`'s `note` is written atomically.** The note lands in the same
  transaction as the field update (a separate `add_note` would break
  atomicity), and an empty note is rejected instead of silently dropped.
- **A no-op `update_task` no longer bumps the version.** Unchanged fields are
  dropped from the request.
- **Mutations return the new version.** Single-id tools return a flat record
  with `version`; many-id tools return `{tasks, count}`.
- **`commit_error` falls back to `INTERNAL`, not `VALIDATION`.** A commit error
  with no `CODE: ` prefix is an unexpected error, and guessing `VALIDATION`
  mislabelled it. Callers that mean a code carry it (`NOT_FOUND`,
  `VALIDATION`, `NOT_READY`).
- **`unarchive_task` clears `archived_reason`**, and `doctor --fix` repairs the
  rows that kept it (`ARCHIVED_REASON_WITHOUT_ARCHIVE`).
- **Merged tasks record `archived_reason = 'superseded'`.**

### Changed

- **The git hook exports with `--notes none`.** The hook writes `docs/todo.md`
  and `git add`s it on every commit; the notes made the file ~1.6 MB and the
  per-commit diff unusable. The CLI default stays `full`, so a human running
  `tsumugi export` still gets the notes.
- **Locking is unix only.** `try_flock` (the `<db>.server.lock`) always succeeds
  on non-unix, i.e. there is no lock. **Windows must run tsumugi through WSL**;
  native Windows is unsupported.

## [0.2.4] - 2026-12-07

### Fixed

- **Unknown MCP arguments are rejected.** Every tool argument struct now uses
  `deny_unknown_fields`, and a misspelled/retired key returns JSON-RPC
  `INVALID_PARAMS` (-32602) instead of being silently ignored. The message
  lists the accepted names (serde's `unknown field ... expected ...`), so the
  caller can fix the call without guessing.
- **`dry_run` is available on every write tool.** `add_task`, `add_subtask`,
  `start_task`, `complete_task`, `archive_task`, `unarchive_task`, `add_note`,
  `hook_install`, `views`, `export_markdown`, `import_markdown`, `unmerge` and
  `use_project` now take `dry_run` (default `false`). A dry run returns the
  same preview shape as the CLI `--dry-run` and writes nothing. This closes the
  incident where `archive_task` silently dropped `dry_run` and archived 18
  tasks.
- **`list --all --status ...` is a conflict.** The two flags used to be
  combined with `--all` silently winning; it now exits 2 with
  `OUTPUT_MODE_CONFLICT` and asks you to remove one. `--all` alone and
  `--status` alone are unchanged.
- `replay --apply` only injects the flag a tool actually accepts (`apply` for
  the comment/auto-archive tools, `dry_run` elsewhere), so strict arguments do
  not break the built-in replay client.

## [0.2.3] - 2026-12-07

### Fixed

- A relative `export_path` now resolves against the **project root**, not the
  process cwd (`export` / `export-path` both use the resolved path). An
  absolute `export_path` is unchanged. **The destination moves** if you relied
  on the cwd.
- The comment scanner now includes **hidden files/dirs** (e.g. `.github/`), so a
  `TODO` there is no longer silently missed. `ignore_dirs` still excludes
  `.git`, and `.gitignore` is still respected.
- Comment kinds are matched **case-insensitively**: `TODO`, `Todo`, and `todo`
  are the same kind.
- `sync` on a repository's **first commit** (or a shallow clone, where `HEAD~1`
  does not exist) no longer aborts; it falls back to the empty tree.
- `ensure_project` is **race-safe**: concurrent processes creating the same
  project read the winner's row instead of failing with
  `UNIQUE constraint failed: projects.root`.
- `paginate` reports `truncated` correctly with an `offset`
  (`offset + len < total`), so a page that reaches the end is not flagged.
- Validation errors are structured (`error_result_details`): duplicate
  `add_task`, `views` unknown/delete-without-name, a bad `export_markdown`
  `--notes`, and `unmerge` on a non-merged task. Internal errors are unchanged.
- `add_task` with an empty title is `VALIDATION` (exit 2); `add_note` rejects an
  empty/whitespace body (CLI and MCP); `list --status ','` is `INVALID_STATUS`
  (exit 2) instead of returning an empty snapshot.

## [0.2.2] - 2026-12-07

### Added

- `list` (CLI): a read-only JSON snapshot of open tasks (`--all`, `--status`)
  with the effective `blocked` flag, the `ready` four-tier order, `--max-title`,
  `--with-source-ref`, `--format plain`, a deterministic `--etag`, and the
  `--ready` / `--tag` filters (exact tag match, multiple tags AND).
- `list --ready` (CLI): intersects with the `ready` set; the conditions are
  shared with `ready`, not copied, and an equivalence test pins them.
- `show <id> --json` (CLI): the full task (notes, sources, activity, version,
  status, priority, tags, blocked, `source_ref`) for the `update_task`
  pre-step; a missing id is `NOT_FOUND`.
- `resolve <ai-todo-id>` (CLI): the tsumugi id whose first note carries
  `ai-todo:#<id>`; a missing id is `NOT_FOUND`.
- `start_task` / `complete_task` (CLI): the sidebar write path, with an
  optimistic lock (`--expected-version`), `--dry-run`, `--json`, and exit 2 on
  `VERSION_CONFLICT` / `NOT_READY`.
- `add_task` / `add_note` (CLI): the write twins of the MCP tools, with the
  duplicate-title guard, id normalisation, `--json` (`id` / `display_id` /
  `version`), and `--dry-run`.
- `archive_task` / `unarchive_task` (CLI): the status change with an optimistic
  lock (`--expected-version`), `--reason`, `--dry-run`, `--json`, and exit 2 on
  `VERSION_CONFLICT`. The MCP `archive_task` / `unarchive_task` gain the same
  optional `expected_version` (additive).
- `show` now reports `archived_reason` (`manual` / `auto` / `superseded`).
- `export --notes full|first|none`: `first` (the pre-commit hook's choice)
  writes the head note plus any `ai-todo:#N` marker.
- `list` rows carry `display_id` (`#018`), and `--format plain` uses it, so the
  display form has one owner.
- A leading `t#` is accepted wherever a task id is taken (`show`, `update_task`,
  …) and stripped before normal resolution; a bare `#87` still resolves to the
  tsumugi task.
- Zero-padded ids (`#001`, `t#002.1`) are accepted everywhere an id is taken,
  so the padded form `list` / the export display round-trips through `show`.
- A closed stdout pipe (`list --format plain | head`) is a clean exit 0
  instead of a panic.
- `find_duplicates` (MCP): the default stays `live_only=false` (archived
  included), matching the CLI `duplicates`; `tests/duplicates.rs` pins both.
  The README/backlog now note that title-only similarity false-positives on
  shared boilerplate.

### Changed

- `get_active_tasks` (MCP): titles are truncated to 120 characters by default
  and the row gains `title_truncated: true`; pass `max_title: 0` for the full
  title. `list --max-title` behaves the same. **This is a quiet behaviour
  change for existing consumers** — fetch the full text with `show <id>`.
- `duplicates` (CLI): the default `--limit` is now unlimited (it only trims the
  printed rows); the output ends with the exact total, `N pairs (all)` or
  `N pairs (limited from M)`. The threshold comparison is pinned as inclusive
  (`>=`) by `tests/duplicates.rs`.

### Fixed

- `show 001` (and `show t#001`, `resolve 0239`) no longer returns `NOT_FOUND`:
  the leading zeros of each `.`-separated segment are stripped.
- `list | head` no longer panics with `failed printing to stdout: Broken pipe`.

## [0.2.1] - 2026-12-06

- Every Rust source carries an `SPDX-License-Identifier` header; CI runs
  `cargo deny check licenses` against `deny.toml`.
- The `release` workflow generates `THIRD-PARTY-LICENSES.md` from the Markdown
  template `about-md.hbs` (cargo-about), checks the tag against the crate
  version, and attaches it plus `LICENSE-MIT` / `LICENSE-APACHE` to the GitHub
  Release.
- `tests/license_config.rs` keeps the `deny.toml` and `about.toml` license
  lists identical.
- `tests/readme_tag.rs` keeps the README `--tag vX.Y.Z` install snippets in
  step with the crate version.
- crates.io: `publish = false` removed, explicit `[lib]`, a package `exclude`
  list, and `cargo install tsumugi` as the primary install path.

- `doctor` now creates the export parent directory (`docs/`) when it is missing
  (idempotent) instead of warning forever on a fresh project.
  `EXPORT_PARENT_MISSING` fires only when the directory cannot be created (e.g.
  permissions).
- Publish rustdoc to GitHub Pages (`https://hhkk0127.github.io/Tsumugi/`).
- CI: verify `cargo package` again (it still works with `publish = false`); the
  docs workflow also tracks `Cargo.lock`.
- README: mark the Warp client example as unverified.

## [0.2.0] - 2026-12-06

The first public release (tagged `v0.2.0`). Everything below is new relative to
the unpublished `0.1.x` line, so the **Breaking** section matters most.

### Breaking

- **MCP namespace renamed `todo` → `tsumugi`.** `serverInfo.name` is now
  `tsumugi`. There is no compatibility alias: a client still configured with
  the `todo` key sees the tools as `tool not found`. Update the `mcp` config key
  (OpenCode: `~/.config/opencode/opencode.jsonc`) and any stored prompts/plugins
  that call `tools["todo"]`. During migration you can register both keys against
  the same command; remove `todo` once you are done.
- **Database schema moved to v11.** Migration v10 re-indexes `defer_until` and
  makes `ready` honor it (tasks with a future `defer_until` disappear from
  `ready`). Migration v11 adds `forced_at` / `forced_reason` / `forced_why` for
  the force-point feature. Migrations run automatically on startup, after a
  `VACUUM INTO` backup; a database from a newer build is refused. The database
  file name (`todo.db`) is unchanged.

### Added

- **MCP server** exposing 33 tools over stdio (`rmcp`), with a CLI that mirrors
  most of them. Tasks are scoped per project in a single SQLite database.
- **Dependency model**: `blocks` / `relates` / `supersedes` relations, plus
  `parent_id` subtasks. Effective (inherited) blockers, and `ready` that only
  returns tasks whose blockers are done.
- **`ready` ordering**: a fixed four-tier order (blocker-upstream rank →
  effective `defer_until` → priority → `id_sort`); `sort:"id"` restores plain
  `id_sort`.
- **`why`**: `ready --why` and `list_tasks --why` attach a `{code, task_id?,
  reason?}` array explaining why a task is (or is not) ready.
- **`unblocks`**: the inverse closure of the blockers of a task.
- **`critical_path`**: the longest dependency chain of remaining work
  (unweighted, node count), with `reason` (`EMPTY` / `SINGLE` / `CYCLE`) and a
  separate depth limit. `--all-projects` returns the single longest chain across
  every project.
- **`graph`**: render the dependency graph as **mermaid** (default) or **dot** to
  stdout. Options: `--depth`, `--max-nodes` (default 300, over that a
  `truncated` line is emitted), `--include-terminal`, and `--all-projects`
  (one subgraph per project). Hostile title characters are escaped.
- **`defer_until`**: strict UTC timestamp; three-state updates (omit = unchanged,
  `null` = clear, value = set). Inherited by descendants (effective = MAX of self
  and ancestors).
- **Force points**: `start_task(force: true, reason: …)` to start a not-ready
  task, with structured `why` in the error. `ready --include-forced` surfaces
  forced-active work.
- **`TSUMUGI_TOOLS`**: a comma-separated allow-list applied at MCP registration
  time (an unknown name fails startup with `UNKNOWN_TOOL_FILTER`). The MCP
  `instructions` note how many tools are exposed.
- **`doctor --deep`**: read-only invariant checks (`run_all`); violations exit
  non-zero. `doctor --fix` repairs only a safe subset.
- **Error log**: a JSONL ledger separate from the database, with `triage`,
  `replay`, and `triage resolve --test` for regression tests.
- **Markdown export/import** (`docs/todo.md`, format 2) and `TODO`/`FIXME`
  comment import.
- **Developer sandbox** (`--features dev`): `sandbox run` / `sandbox replay`
  drive the real server through fixed scenarios. Not part of the default build
  and never exposed as an MCP tool.

### Notes

- Dual-licensed under MIT OR Apache-2.0.
- Legacy migration from `opencode-todo` (`~/.local/share/opencode-todo/todo.db`)
  is still performed once, without deleting the old database.

[0.2.0]: https://github.com/HHKK0127/Tsumugi/releases/tag/v0.2.0
