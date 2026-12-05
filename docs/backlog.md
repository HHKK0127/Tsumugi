# tsumugi — backlog

> Hand-written notes. The generated task export lives in `docs/todo.md`.

## 現況

Part A（M3・M4・M2・M5・M10・M11）まで実装済み。Part B（関係モデル）が次。

- M1（移行前バックアップ）✅ / M6（dry-run 統一・8ツール）✅
- M3（`sync --full`）✅ / M4（`doctor`）✅ / M2（フック flock）✅ / M5（出力契約）✅
- M10（エラーログ）✅ / M11（トリアージ・再発防止）✅
- 次: Part A ゲート → Part B（マイグレーション8 → 関係モデル → 可視化）

## TODO（未対応・意図的）

- **`critical_path`**: M5 の対象一覧にあるが、ツール本体は **B8 で新設**する。B8 実装時に `json?: bool` を付けて閉じる。**現状は M5 未完了の1件**（ゲート表で「完了」と誤読しないこと）。
- **`json` 経路の `total`**: 全件を実体化して件数を数えている。同じ WHERE で `SELECT COUNT(*)` を別に打てば行を作らずに済む（`list_tasks` が数千件のときに効く）。性能最適化として保留。
- **B1（マイグレーション8）**: `tasks` 再構築は `sqlite_master` の前後 diff（`'superseded'` 追加のみ）・インデックス/トリガ再作成・行数一致・`foreign_key_check` 空・`integrity_check` ok・`backup/v8-*.db` 生成で検証する。
- **スキーマ変更の版**: v8 は未リリースのため中身を差し替えた（`task_relations` 4列化など）。**次にスキーマを変えるときは v9 に切ること** — v8 のまま書き換えると、既に v8 の環境が取り残される。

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
