# tsumugi — schema

> Hand-written. The generated task export lives elsewhere (`docs/todo.md`).

`user_version` の系譜:

| ver | 内容 |
|---|---|
| 1 | 基盤（`projects` / `tasks` / `tags` / `notes`） |
| 2 | 楽観ロック（`tasks.version`）・論理削除（`tasks.deleted_at`） |
| 3 | `task_sources` / `task_aliases` / `activity_log` ＋ `tasks` に `merged_*` / `archived_reason` |
| 4 | `task_blockers`（依存） |
| 5 | `tasks.id_sort`（テーブル再構築＋`CHECK(id_sort <> '')`、`merged_from_parent` / `merged_from_sort`） |
| 6 | `task_sources.missing_since`（削除検知） |
| 7 | `saved_views` |

- `tasks` の主キーは複合 `(project_id, id)`（`id` は TEXT）。ソートは `id_sort`。
- 版数は `PRAGMA user_version`。超過時は起動拒否。
