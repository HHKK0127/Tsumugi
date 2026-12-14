# Agent notes — tsumugi

Developer-facing rules for agents working **in** this repository. Consumer
agents that drive the MCP server get their guidance from the `instructions`
field in `src/server.rs`, not from this file. Keep this file to prohibitions and
pointers; do not transcribe the spec (it will rot).

## Build & verify

```bash
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test
cargo run -- doctor --deep              # read-only invariant checks (slower)
cargo run --features dev -- sandbox run  # isolated scenarios + invariants
```

Do not push until CI is green. The only exception is a CI-repair commit on its
own.

Run the **whole** suite to completion before committing
(`cargo test --locked --all-targets`, plus clippy default **and** `--features
dev`). Do not mix a heredoc with an `&&` chain: the later command runs
regardless of the test exit, which is how a red commit was pushed once.

After replacing the installed server binary (`~/.local/bin/tsumugi`), run
`opencode reload` — a long-lived MCP session otherwise keeps the old binary and
silently ignores new arguments such as `dry_run`.

Check the **Nightly** workflow each morning: it is a scheduled run, so its red
never shows up on a push. `gh run list -w Nightly -L 5` (or the repo's Actions
tab). A long red streak means nobody is watching.

### Sandbox (feature `dev`)

`sandbox run` copies the database with the SQLite backup API into a throwaway
directory and drives the real MCP server through the fixed scenario table,
checking `integrity_check`, `foreign_key_check` and the F28 invariants after
every mutation. It is CLI-only, never an MCP tool, and never mixed into
`cargo test` (it has its own CI job). A failure keeps the directory and writes
`failure.json`; `sandbox replay <dir>` re-runs the recorded scenario.

## Before you touch

- `src/plan.rs` computes what would happen and writes nothing; it must not log
  or touch the filesystem. A timestamp that the result depends on is captured
  **once** and carried as data (`auto_archive` does this), never read twice.
- A recompute closure is resolved in `plan` and carried on the `Plan` as
  material. **`apply` must not re-derive the closure.** See `src/closure.rs`.
- The plan is **advisory**; the commit is authoritative. `apply`/`commit`
  re-validates existence and version inside the write transaction, so a
  plan-to-commit drift is a `VERSION_CONFLICT`, never a silent write.
- A CLI `--dry-run` prints a `plan_token`; an apply with `--plan-token`
  recomputes it and refuses on a mismatch (`PLAN_TOKEN_MISMATCH`, zero writes).
  The token is a guard, not a cache; omitting it just replans.
- Schema changes ship `user_version` bump + the 12-step ALTER together. Never
  edit an already-released migration in place.
- The depth limit is the constant `closure::RECOMPUTE_MAX_DEPTH`. No literal.
- Adding an MCP tool needs approval. `sandbox` and `recompute` are CLI-only and
  must stay out of the tool list.
- Tool-argument errors are JSON-RPC `-32602` (**protocol** error), not an
  `isError` tool result. A client that only inspects `isError` misses unknown
  arguments; check the JSON-RPC error code too.

## Acceptance numbering

Acceptance items are numbered `B4-16-1` (part-item). **Never reuse a number**;
retire a superseded item by marking it replaced, not by overwriting it.

## Pending swaps

- When a `claim` tool lands (B?), update the MCP `instructions` in
  `src/server.rs`: `start_task` -> `claim`.
- When a saved-view query language lands, replace the structural
  `SAVED_VIEW_UNRUNNABLE` check in `src/invariants.rs` with a real parse/run
  (same violation code).

## Namespace

The MCP namespace is `tsumugi`. The old `todo` key was retired with the v0.2.0
release (no compatibility alias); client configs keep only `tsumugi`.

## Task ids

Bare `#NNN` is the ai-todo id space; a tsumugi task is written `t#NNN`
(`show` / `update_task` / `list` accept it and strip the prefix). Legacy
documents (`tmp/re`, the memory ledger) keep bare `#NNN` — never bulk-rewrite
them. A bare `#N` may also be a **non-task** number (e.g. a golden-image `#1`),
so `resolve 1` succeeding does not mean that `#1` was a task. `id::clean`
strips leading zeros per dotted segment, so the zero-padded form the export
shows (`#001`) resolves to the same task as `1`.

## Invariants

`src/invariants.rs` is the single source of truth; `doctor --deep` and
`sandbox` both call `run_all`. Every check names what it detects **and** the
command that reproduces the broken state.

## Spec

`SPEC v10` is authoritative. When code and spec disagree, report the
discrepancy before changing code.

## Error log (M10)

Failures are persisted to `$XDG_DATA_HOME/tsumugi/errors.log` (JSONL, append-only);
the log lives on disk, never in the database, so it survives a broken DB.

Read it with the `errors` tool or the CLI:

```bash
tsumugi errors                 # newest first
tsumugi errors --since 24h --code VERSION_CONFLICT
tsumugi errors --json --limit 100
```

> 同じ `code` で3回続けて失敗したら `errors --code <code>` を引き、方針を変える。

## Triage (M11)

Failures are aggregated by a stable **signature** (tool + code + normalised
message + top frame) into `errors.signatures.json`, which survives log
rotation.

```bash
tsumugi triage                       # open signatures, count descending
tsumugi triage show <sig>            # every occurrence, with args/root/frame
tsumugi replay <sig>                 # re-run the latest call (dry-run)
tsumugi replay <sig> --apply         # re-run for real
tsumugi triage resolve <sig> --note "fixed by ..." --test tests/x.rs
tsumugi triage wontfix <sig> --note "by design"
tsumugi triage export <sig>          # self-contained Markdown report
```

> 失敗が3回続いたら `triage` を引く。`replay <sig>` で再現し、直したら
> `triage resolve <sig> --test <追加したテスト>` を打つ。
