# Tsumugi

**Tsumugi** (`tsumugi`) — a SQLite-backed TODO tracker exposed as a **Model Context
Protocol (MCP)** server. Persistent, project-scoped task tracking that any
MCP-capable agent (OpenCode, Cursor, Claude Desktop, …) can drive through tools.

Written in **Rust** (`rmcp` + `rusqlite` bundled). The MCP namespace is **`todo`**
(unchanged), so `tools["todo"].add_task` keeps working.

<!-- LANG:JA -->
## 概要（日本語）

Tsumugi は **SQLite に保存する TODO トラッカー**を MCP サーバーとして公開する Rust 製ツールです。
タスクはプロジェクト単位で分離され、`TODO`/`FIXME` などのコード内コメントを取り込む機能も備えます。

- **永続化**: 単一の SQLite データベース（`~/.local/share/tsumugi/todo.db`）に `project_id` で分離して保存
- **スキーマのバージョン管理**: `PRAGMA user_version` で管理し、起動時に未適用のマイグレーションを順に適用。新しすぎるDBは起動を拒否
- **楽観ロック**: 各タスクが `version` を持ち、`update_task` の `expected_version` で競合を検出
- **論理削除**: `delete_task` は `deleted_at` を立てるだけ。`purge=true`/`purge_task` で物理削除、`restore_task` で復元
- **プロジェクト自動判定**: `--root` > `TSUMUGI_PROJECT` > マーカー探索 > 設定の既定値 > cwd（ホーム分裂を回避）
- **MCPツール（18個）**: `add_task` / `add_subtask` / `list_tasks` / `get_active_tasks` / `start_task` /
  `complete_task` / `archive_task` / `unarchive_task` / `update_task` / `delete_task` / `restore_task` /
  `purge_task` / `add_note` / `import_comments` / `stats` / `project_info` / `list_projects` / `use_project`
- **ページングと出力形式**: `list_tasks` / `get_active_tasks` / `stats` は `limit`（既定50、0で無制限）と
  `offset`、`format:"json"` に対応
- **完了理由**: `complete_task` の `reason?`。`config.require_reason=true` で空を拒否

### 旧 `opencode-todo` からの移行

初回起動時に、旧DB（`~/.local/share/opencode-todo/todo.db`）があり新DBが無ければ、
`VACUUM INTO` で新パスへコピーし `PRAGMA integrity_check` を確認したうえで
`migrated from ...` を stderr に1度だけ出します。**旧DBは削除しません**。
`--db` または `TSUMUGI_DB`/`OPENCODE_TODO_DB` を明示した場合は移行しません。
旧環境変数（`OPENCODE_TODO_*`）は読み取りのみ継続します。

## インストール

```bash
cargo install --path . --root ~/.local --force   # ~/.local/bin/tsumugi
```

## OpenCode への登録

`~/.config/opencode/opencode.jsonc` の `mcp.servers`（名前空間は `todo` のまま）:

```jsonc
{
  "mcp": {
    "servers": {
      "todo": {
        "type": "local",
        "command": ["/home/hirokikogarumai/.local/bin/tsumugi"],
        "codemode": true
      }
    }
  }
}
```

## 設定ファイル

`~/.config/tsumugi/config.json`:

```json
{
  "default_project": "/path/to/primary/project",
  "comment_kinds": ["TODO", "FIXME", "HACK", "XXX", "BUG"],
  "ignore_dirs": [".git", "node_modules", "target", "dist", "build"],
  "require_reason": false,
  "auto_archive_days": null,
  "stale_days": 14
}
```

## 生成物とドキュメント

- タスクの生成物は **`docs/todo.md`**（`config.export_path` で変更可）。**手書きの散文を置かないでください** — 次回 `export` で消えます。
- 手書きのメモは `docs/backlog.md` / `docs/schema.md` に置きます。
- Windows で `core.autocrlf=true` の場合は `.gitattributes` に `docs/todo.md text eol=lf` を登録してください。
- 既知の制約: `gid` 上限（12）に達すると ID のゼロ埋めを外し右寄せのみになります（HTML 等幅が崩れうる）。

## 開発

```bash
cargo test                       # テスト
cargo clippy -- -D warnings      # lint
cargo build --release
```

> **ゴールデン出力**: `tests/fixtures/golden/*.txt` は8ツールの dry-run / apply 出力を
> 正規化（時刻→`<ts>`、root→`<root>`）して固定したものです。意図して変えたときだけ
> `UPDATE_GOLDEN=1 cargo test --test golden` で更新し、`git diff` で差分を確認してください。

> **`sync --full` の実測**（release ビルド・WSL）: 5,000ファイル（TODO 2,000件）のツリーで
> dry-run 約 0.1–0.25 秒、apply 約 0.6 秒。除外の既定（`ignore_dirs` ＋ `.gitignore`）は十分です。

> **CRLF の注意**: `docs/todo.md` は常に `\n` で書き出し、読み込み時に `\r` を除去して
> `unchanged` を判定します。Windows 側で `core.autocrlf=true` を使う場合は、
> `.gitattributes` に `docs/todo.md text eol=lf` を登録してください。

<!-- LANG:EN -->
## Overview (English)

Tsumugi stores tasks in **SQLite** and exposes them over **MCP**. Tasks are scoped
per project, and existing `TODO`/`FIXME` comments can be imported as tasks.

- **Persistence**: one SQLite database (`~/.local/share/tsumugi/todo.db`), separated by `project_id`.
- **Schema versioning**: tracked in `PRAGMA user_version`; pending migrations run on
  startup and a database from a newer build is refused.
- **Optimistic locking**: pass `expected_version` to `update_task` to detect concurrent edits.
- **Soft delete**: `delete_task` sets `deleted_at`; `restore_task` undoes it and
  `purge=true` / `purge_task` removes permanently.
- **Project resolution**: `--root` > `TSUMUGI_PROJECT` > nearest marker dir > configured
  default > cwd (prevents the "home split").
- **MCP tools (18)**: `add_task`, `add_subtask`, `list_tasks`, `get_active_tasks`,
  `start_task`, `complete_task`, `archive_task`, `unarchive_task`, `update_task`,
  `delete_task`, `restore_task`, `purge_task`, `add_note`, `import_comments`,
  `stats`, `project_info`, `list_projects`, `use_project`.
- **Paging & formats**: `limit` / `offset` / `format:"json"` on `list_tasks`,
  `get_active_tasks`, `stats`.
- **Completion reason**: `complete_task(reason?)`; `config.require_reason` rejects empty.

### Migrating from `opencode-todo`

On first run, if the legacy database exists (`~/.local/share/opencode-todo/todo.db`)
and the new one does not, it is copied with `VACUUM INTO`, verified with
`PRAGMA integrity_check`, and `migrated from ...` is printed once to stderr. The
legacy database is left in place. Migration is skipped when the database path is
set explicitly. Legacy `OPENCODE_TODO_*` environment variables are still read.

### Install

```bash
cargo install --path . --root ~/.local --force   # installs ~/.local/bin/tsumugi
```

## Layout

```
src/
  main.rs        # CLI entry point (runs legacy migration first)
  lib.rs         # crate root
  config.rs      # paths (new + legacy) + JSON config
  legacy.rs      # one-time migration from opencode-todo
  db.rs          # SQLite connection + pragmas
  migrations.rs  # user_version migrations
  models.rs      # enums and data structures
  project.rs     # project-root resolution
  store.rs       # task read/write operations
  plan.rs        # pure dry-run plans (build + render + summary)
  apply.rs       # the single writer: applies a Plan
  comments.rs    # TODO/FIXME scanner
  hash.rs        # dependency-free SHA-1
  formatting.rs  # Markdown rendering
  server.rs      # MCP tools + handler
tests/
  integration.rs # store + migrations + scanner tests
```

## License

MIT
