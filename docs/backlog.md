# tsumugi — backlog

> Hand-written notes. The generated task export lives in `docs/todo.md`.

## 現況

SPEC v10 の第2段まで実装済み（`#27`〜`#31`）。

- `#27` sync_comments / hook_install
- `#28` auto_archive ＋ CLI（sync / auto_archive / export / export-path）
- `#29` activity
- `#30` views
- `#31` export format 2 / import_markdown
- 次: `#32` 最終レビューゲート（受け入れ 1〜39）

## 拡張バックログ v1（別紙）

仕組み（M）・機能（F）・AI（A）。**まず M1〜M9 → バッチ1（M1・M6）**から。

| バッチ | 内容 |
|---|---|
| 1 | M1（migration前バックアップ）, M6（dry-run統一） |
| 2 | M3, M4, M2, M5 |
| 3 | M7, M8, M9 |
| 4 | F2, A5, A2, F1, A3, A4 |
| 5 | F3, F4 |
| 6 | F5, F6, F7, A1, A8, A9, A10, A7, A6 |
| 7 | 残り全項目 |

- **M1 ✅**（pre-migration snapshot / 復元 / ロック / 容量 / 間引き / `migrate`・`backup`・`restore`）。
- **M6**: 次。

## 既知の制約

- `purge` は**常に子孫を含む**（`with_subtasks` 引数は無い）。`delete_task(purge=true)` は `purge` への薄いエイリアス。
- `purge` は `task_aliases` も消すため、同じタイトルを再起票しても `duplicate of` が出なくなる（dry-run に `aliases lost: n` を表示）。
- `gid` 上限（12）到達時はゼロ埋めを外し右寄せのみ。HTML 等幅は崩れうる。
- `idw`（葉の幅）と `gid`（ガター全体）は二重管理。`gid` が効くのは階層の深さで、桁数は `idw` が担う。
- `docs/todo.md` は生成物。直したいときは `update_task` を使い、`import_markdown` は空 DB 時のみ。
- Windows で `core.autocrlf=true` の場合は `.gitattributes` に `docs/todo.md text eol=lf`。
