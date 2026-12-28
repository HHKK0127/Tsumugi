# tsumugi — backlog

> Hand-written notes. The generated task export lives in `docs/todo.md`.

## 現況

Part A（M3・M4・M2・M5・M10・M11）と Part B/C の B1〜B9（B4-16〜18 の閉包完全化を含む）、F27/F28 まで実装済み。名前空間は `tsumugi`（旧 `todo` は 0.2.0 で廃止）。

- **0.3.0 リリース済み（2026-12-28）**: crates.io 公開（`tsumugi 0.3.0`）・`v0.3.0` タグ（`9022de1`、publish した SHA）・GitHub Release（3アセット: LICENSE-MIT / LICENSE-APACHE / THIRD-PARTY-LICENSES.md、下書き確認後公開）・`~/.local/bin/tsumugi` 0.3.0（ローカル main `57d1b8e` ビルドで置換）・`opencode reload` 済み。CI run 52197689922 / release WF 52233683525 成功、486 passed。内容: 0.3.0 破壊的引数統一（`task_id`→`task_ids` 配列、`note`→`body`。旧名は 0.3.0 のみ隠し Option エイリアスとして受理し `deprecated:` 警告、両方指定は VALIDATION、0.4.0 で削除）、`args_fingerprint` のエイリアス・タスクID表記・キー順の正規化、`TSUMUGI_TOOLS` プリセット（`read` 11 / `readwrite` 25 / `full` 37、既定は全37のまま）、`INVALID_PARAMS` の unexpected/missing/Expected スキーマ表示、`plan_token` mismatch 文言の「state or arguments changed」、`list` JSON への `assignee` 追加（etag 対象）、`doctor ERROR_BURST` が `PLAN_TOKEN_MISMATCH` を除外、`config.json` の `error_args_max_chars`（既定80・0で無制限）、CLI `add_task --assignee`、`export --check` 終了コードのテスト、Sandbox `assert_disjoint` を temp-dir 代理指標から実条件へ置換し `$RUNNER_TEMP` を `TMPDIR` なしで受理。
- **0.3.1 予定**: `57d1b8e`（`docs(sandbox)`: `absolute` / `ensure_writable` の rustdoc コメント修正、動作変更なし）を CHANGELOG `[0.3.1] - Unreleased` に計上済み。バージョン bump・publish・タグは未実施。
- **0.2.14 リリース済み（2026-12-17）**: crates.io 公開（`tsumugi 0.2.14`）・`v0.2.14` タグ（`83c568f`）・GitHub Release（3アセット）・`~/.local/bin/tsumugi` 0.2.14・`opencode reload` 済み（server 0.2.14 / tools 37）。CI run 157 / release WF 成功、477 passed。内容: A11 圧縮の仕上げ（段1 `after_replace_boundary` を `src/store/compact.rs` に集約し `is_compacted_conn` / `uncompact_state_conn` / `in_progress_since` / `COMPACTED_*` 不変条件で共用、`--replace` 後の旧 `in_progress` 行が `elapsed_seconds` に漏れない修正、`import_markdown` は `## in_progress` セクションで in_progress を作成可能とテストで確認。段2 `compact --limit` 既定10 / `--offset` と `total` / `truncated`。段3 カレントプロジェクト限定。段4 MCP `compact` / `compact_apply` / `uncompact` 追加（37ツール、`compact` は dry_run なし、`compact_apply`/`uncompact` は dry_run+plan_token、`mcp_plan_token_fields` に追加）。実DB確認: `manual-1797476210.db` をバックアップし、`compact --older-than 0 --min-chars 200` で候補4件（#10/#17/#25/#18）、#17 を `compact_apply`（7 notes 4063 chars -> 要約、show の compacted:true と要約を確認）、`uncompact` で7 notes/description/created_at 完全復元（body_equal: true）、`doctor --deep` は 0 error / 1 warn（既存 ERROR_BURST）。`#018` 完了。
- **0.2.13 リリース済み（2026-12-16）**: crates.io 公開（`tsumugi 0.2.13`）・`v0.2.13` タグ（`c7c0f85`）・GitHub Release（3アセット）・`~/.local/bin/tsumugi` 0.2.13・`opencode reload` 済み（server 0.2.13 / tools 34）。CI run 148 / release WF run 16 成功、468 passed。内容: `store/` を `mod/read/mutate/relations/merge/views/sources` に分割（最大 49,683 bytes）、`server.rs` をモジュールルート＋`helpers/tools_task/tools_query/tools_admin` に分割（`#[tool_router]` 3本を server.rs で結合、`tests/plan_gate.rs` が `src/server.rs` を `include_str!` するためルートパス維持）、API・振る舞い変更なし、`pub` 増やさず、`tests/` は 0.2.12 以降無変更。N+1 解消: `get_active_tasks --ready-only` は `effective_cte` 再利用の1クエリ＋tags/notes 一括、`ready --include-parents` は `anc` CTE の1クエリ＋tags/notes 一括。計測（47/223件・debug・15回中央値、出力同一）: ready_only 38.770→7.295 ms / 137.322→15.446 ms、include_parents 17.867→12.765 ms / 66.630→32.590 ms。次は #018 A11（ノート圧縮）。
- **0.2.12 リリース済み（2026-12-16）**: crates.io 公開（`tsumugi 0.2.12`）・`v0.2.12` タグ（`809fad4`）・GitHub Release（3アセット）・`~/.local/bin/tsumugi` 0.2.12・`opencode reload` 済み（server 0.2.12 / tools 34）。CI run 135 / release WF run 15 成功、468 passed。内容: 未リリース3件（`0534a0c` README の `--replace`/activity_log、`70314f1` action=replace マーカー、`4a1e321` タスク指定は最新マーカーのみ）＋段1 `import_markdown --replace` に `--plan-token` か `--yes` のいずれかを必須化（CLI/MCP 共通、両方無しは `VALIDATION` で書き込みゼロ、`--dry-run` は免除、`--plan-token` 照合は従来どおり、README 例を `--dry-run`→`--plan-token` 適用に更新、sandbox は `yes: true` を渡す）＋段2 MCP `log_tool_error` が `structuredContent.error.code` を優先（`CYCLE`/`CROSS_PROJECT`/`PLAN_TOKEN_MISMATCH` を `ErrorCode` に追加、未知コードは `INTERNAL`、`McpError` とコード無しは `ErrorCode::classify` フォールバック。テスト `coded_error_logs_its_structured_code` / `mcp_protocol_error_still_classifies_the_message` / `structured_code_wins_and_unknown_is_internal`）。ソーク総括: `--plan-token`（views save 3回・replace 1回で不一致経路）、`views` 3件、`--replace`（実DBコピーで delete31/import31・他プロジェクト428行不変・誤tokenゼロ書き込み・notes 11→0・activity_log 105→106）、0.2.8 一致確認4項目（NOT_FOUND/CROSS_PROJECT/`--set-tag` 差分適用/`--with-subtasks` 子も archived）をすべて確認し、`#025` と `#017` を完了。次は 0.2.13（`store/`・`server/` 分割、N+1 解消、テスト無変更）。
- **0.2.11 リリース済み（2026-12-16）**: crates.io 公開（`tsumugi 0.2.11`）・`v0.2.11` タグ（`fc52d43`）・GitHub Release（3アセット）・`~/.local/bin/tsumugi` 0.2.11・`opencode reload` 済み（server 0.2.11 / tools 34）。内容: `import_markdown --replace` の dry-run / 書き込みメッセージの削除件数が `list_tasks` の根タスク数（実DBで24）しか数えておらず、実際の `DELETE` 件数（サブタスク込み31）と食い違っていたバグを修正（`719e057`、`Store::task_row_count` で全行を数え `DELETE FROM tasks WHERE project_id = ?1` と一致。サブタスク・論理削除・merged 行を含む。README にも範囲を明記）。CI run 127 緑、release WF run 14 成功。462 passed。
- **0.2.10 リリース済み（2026-12-16）**: crates.io 公開（`tsumugi 0.2.10`）・`v0.2.10` タグ（`7e1d1d8`）・GitHub Release（3アセット）・`~/.local/bin/tsumugi` を 0.2.10 に更新後 0.2.11 へ。内容: `duplicates` に `--min-score <0..1>` と内訳表示（`score` / `title_sim` / `body_sim` / `bonus`。本文ありは `min(1, title_sim * sqrt(body_sim) + bonus)`、本文なしは `min(1, title_sim + bonus)`、bonus は同一ファイル +0.10・タグ重複 +0.05。`--min-score` は既定 0.50 の上書きで、本文改変された重複の救済用）、`import_markdown --replace` の dry-run に削除/取り込み件数と plan_token・書き込みメッセージに replaced 件数（削除件数の数え方は 0.2.11 で修正）、README に `views` の `blocked` は status であること（`status:todo blocked:true` は空、`blocked:true` 単独か `status:todo,blocked`）と `ready:true` / `blocked:true` がほぼ補集合であることを追記。CI run 125 緑。461 passed。
- **0.2.9 リリース済み（2026-12-16）**: crates.io 公開（`tsumugi 0.2.9`）・`v0.2.9` タグ（`7fc9f35`）・GitHub Release（3アセット）・`~/.local/bin/tsumugi` 0.2.9・`opencode reload` 済み（server 0.2.9 / tools 34）。内容（0.2.8 ソーク中の独立小リリース、段1とは別）: `restore --dry-run`（backup/current の live/archived/deleted 件数表示・読み取りのみ。存在しない backup を SQLite が空 DB として作って上書きする既存バグも修正）、`duplicates` の本文比較（`SimInput.body` に description+notes、両方本文ありは `title * sqrt(body)`、本文なしは従来スコア、`add_task` の alias ガードは不変）、`import_markdown` CLI（`--replace` / `--allow-lossy` / `--dry-run` / `--plan-token`。`--allow-lossy` は Markdown からノート/activity/ブロッカー/merge 履歴を戻せないため、ノート行 `> ` を含むファイルで必須・指定時はノートを落とす仕様を README に明記）、MCP `import_markdown` dry-run エラーを VALIDATION に統一。460 passed。
- **0.2.8 リリース済み（2026-12-16）**: crates.io 公開（`tsumugi 0.2.8`）・`v0.2.8` タグ（`c2af2a2`）・GitHub Release（3アセット）・`~/.local/bin/tsumugi` 0.2.8・`opencode reload` 済み（server 0.2.8 / tools 34）。内容: **0.2.7 `plan_token` の入力被覆不足を修正**（MCP は引数フィンガープリント、CLI は note/reason/--force を追加。`tests/mcp_plan_token_fields.rs` が全21ツールのスキーマ項目を固定し、1引数変更でトークンが変わることを検証）、`update_task set_tags` の no-op 修正、`archive_task` with expected_version の with_subtasks 無視修正、`add_task`/`add_subtask` dry-run の親・ブロッカー検証（NOT_FOUND/CROSS_PROJECT/VALIDATION）、`sync_comments` の分類（plan=VALIDATION / commit の store・IO=INTERNAL）。454 passed。
- **0.3.0 段取り（2026-12-16 合意）**: 段0 ソーク（約1週間、特に `--plan-token` 不一致経路と `views`）→ 段1 A11 ノート圧縮（`compact --older-than` → 候補 → `compact_apply`、元本文は `activity_log` に退避）→ 段2 振る舞いを変えないリファクタ（`store/` 6分割・`server/` 2分割・`get_active_tasks --ready-only` と `ready --include-parents` の N+1 解消）→ 段3 破壊的引数統一（`task_id`→`task_ids`、`note`→`body`、旧名を1バージョン受理して警告、CHANGELOG に `## Deprecated`）→ 段4 `TSUMUGI_TOOLS` プリセット（read/readwrite/full、既定は段3の反応を見て決める）。`restore --dry-run`・`import_markdown` CLI・`duplicates` 本文比較は段2/3に混ぜず単独の小リリースで（0.2.8 は別件で使用済み）。
- **0.2.7 リリース済み（2026-12-16）**: crates.io 公開（`tsumugi 0.2.7`）・`v0.2.7` タグ（`9c40a24`）・GitHub Release（3アセット）・`~/.local/bin/tsumugi` 0.2.7・`opencode reload` 済み（server 0.2.7 / tools 34、dry_run を持つ21ツールすべて plan_token あり）。内容（機能追加なし）: MCP dry-run の検証先行（`add_task`/`add_subtask`/`views save`）、MCP 全21ツールの `plan_token`（`structuredContent.plan_token`、不一致は `PLAN_TOKEN_MISMATCH`・書き込みゼロ、省略時は従来どおり）、`complete_error` の INTERNAL 廃止、`CodedError` 化（28サイト置換・`commit_error` の文字列 `CODE:` パース廃止・defer は `INVALID_TIMESTAMP`）、`due` は free text のまま。**トークン運用: 0.3.0 を見据えて当面は revoke せず保持する。**
- **0.2.6 リリース済み（2026-12-14）**: crates.io 公開（`tsumugi 0.2.6`）・`v0.2.6` タグ（`7a16a88`）・GitHub Release（3アセット）・`~/.local/bin/tsumugi` を 0.2.6 に更新・`opencode reload` 済み（server 0.2.6 / tools 34）。完了: ①`cargo update`（yanked の serde 1.0.229 → 1.0.230 等25件、`f7d3f0e`）②`update_task --parent-id` 三状態＋plan で循環/CROSS_PROJECT（`57bd6b5`）③`format:"json"` を `json:true` と同じ M5 エンベロープに（`2c6a4ea`、`## Changed`）④CLI 射程（plain の生 id 列 `e7a8766` / `show` の `in_progress_since`・`elapsed_seconds` `ba24f68` / `list --format table` `95a13e3` / `complete_task --commit` `9de65d9` / `next` `f5926e8` / `add_subtask` `d018f9e` / `update_task` `c2b05c9`）⑤`errors` の project 列（`d8eae29`＋`82c943c`）⑥`--parent-id`/`--no-parent`（`--defer-until`/`--no-defer`）を `OUTPUT_MODE_CONFLICT` に、`update_task --status` の二重ログ解消、`next` exit 1 を README に明記（`c35d524`）。⑦`plain` の flags 列 `B`/`D`（`ba7feb1`）。⑧`--dry-run` の `plan_token`＋`--plan-token`（不一致は `PLAN_TOKEN_MISMATCH`、書き込みゼロ、`2a664db`）。リリース bump は `7a16a88`、CI run 106 が緑。（当時の運用。0.2.7 以降は当面 revoke せず保持する）。
- **0.2.6 残り**: なし（0.2.6 の全項目完了。⑧`--dry-run` の `plan_token` は実装済みで、`--plan-token` 不一致は `PLAN_TOKEN_MISMATCH`（exit 2・書き込みゼロ）。省略時は再計画で安全）。⑥`list --view` は完了（パーサ `21699ff` / save検証＋invariant置換 `61b0db4` / CLI `bf7e0b0`。`--view` は `--status`/`--tag`/`--ready`/`--all` と `OUTPUT_MODE_CONFLICT`、未知名は `NOT_FOUND`）。
  - ⑥の仕様: `ViewQuery::parse_strict(query) -> Result<ViewQuery>`。文書化キーは `status`/`tag`/`priority`/`ready`/`blocked`（型検証。`ready`/`blocked` は真偽値、`tag` は複数可）。`is:`/`path:`/`@owner`/`-exclude`/自由語（コロンなし）は**引き続き受理**（上位互換）。**コロン付きで未知のキー**（`stat:todo`）は `VALIDATION`。`run_view` は `parse_strict` を使い、`views save` も保存前に同じパーサで検証。`invariants::check_saved_views_runnable` は `parse_strict` の失敗に置換（`query_unrunnable` は削除、違反コード `SAVED_VIEW_UNRUNNABLE` は据え置き）。CLI に `list --view <name>` を追加（`view_get` → `run_view`）。ヘルプと README には文書化5キーのみ載せ、「従来の記法も使える」と1行添える。コミットは小さく: パーサ追加 → save 検証 → `list --view` → invariant 置換。
- **リリース手順（次回以降の参考）**: `Cargo.toml`/`Cargo.lock` を新バージョンに、`CHANGELOG.md` の `## [Unreleased]` を `## [X.Y.Z] - <日付>` に、`README.md` の `--tag` を `vX.Y.Z` に（`tests/readme_tag.rs` が担保）。CI 緑 → `cargo publish --locked` → publish した SHA に `vX.Y.Z` タグ → リリースワークフロー完了を待つ → ドラフトの本文と3アセットを確認 → `gh release edit vX.Y.Z --draft=false` → `cargo install tsumugi --version X.Y.Z --locked --root ~/.local --force` → `opencode reload`。0.2.6 / 0.2.7 はこの手順で完了（トークンは `publish-update` スコープが必要。読み取り専用トークンだと `cargo owner --list` は通るのに publish が 403 になる）。トークンは当面保持し、publish 予定が無くなった時点で revoke する。
- **0.2.5 リリース済み（2026-12-14）**: crates.io 公開（`tsumugi 0.2.5`、max_stable）・`v0.2.5` タグ（`88809a1`）・GitHub Release（3アセット: LICENSE-MIT / LICENSE-APACHE / THIRD-PARTY-LICENSES.md）。追加: `get_task`（34本目、CLI `show` と同一 JSON を `ops::task_detail_json` で共有）、`add_note` の `note_id`/`version`、`add_task`/`add_subtask` の `quiet`、`project_info` の空プロジェクト誘導。修正: 全エラーを `error_result_details` に統一（裸 `error_result` 廃止、dry-run と本番で同コード）、`add_subtask` の `blocks`/`force` 無視、merge の commit 時 version 再検証（`VERSION_CONFLICT`）、`update_task.note` の原子性、no-op の version 増加、mutation の version 返却、`commit_error` の既定を `INTERNAL` に。変更: フックの export を `--notes none`、ロックは unix のみ（Windows は WSL 経由）。example のサイドバー登録は `cli.json` のみに（`tui.json` の併記を削除）。**注**: サイドバーの `setup` が2回出るのはクライアントの2パス照合（cli スコープ→全体）によるもので、登録の重複ではない（実測: `cli.json` のみ／`tui.json` のみ／両方で同じ2行）。
- **0.2.4 リリース済み（2026-12-07）**: crates.io 公開（`tsumugi 0.2.4`、max_stable）・`v0.2.4` タグ（`3513ee6`）・GitHub Release。バグ修正: MCP の未知引数を `deny_unknown_fields` で拒否（`INVALID_PARAMS` -32602、受理名を列挙）、書き込み系12ツールに `dry_run`（`plan::Preview` 経由・書き込みゼロ）、`list --all --status` を `OUTPUT_MODE_CONFLICT`（exit 2）に。`replay --apply` はツールが受理するフラグだけを注入。`archive_task` の `dry_run` 無視で18件を誤アーカイブした事故の再発防止。
- **0.2.3 リリース済み（2026-12-07）**: crates.io 公開（`tsumugi 0.2.3`、max_stable）・`v0.2.3` タグ（`7b05780`）・GitHub Release。バグ修正: 相対 `export_path` を root 相対化、コメントスキャナの**隠しファイル対応**と**大文字小文字無視**、`sync` の初回コミット（`HEAD~1`）フォールバック、`ensure_project` の競合安全化（`INSERT OR IGNORE`）、`paginate` の `truncated` に offset 加算、バリデーションを `error_result_details` に統一。空タイトル / 空ノート / `list --status ','` を exit 2 の `VALIDATION` / `INVALID_STATUS` に。
- **0.2.2 リリース済み（2026-12-07）**: crates.io 公開（`tsumugi 0.2.2`、max_stable）・`v0.2.2` タグ（`6474a96`）・GitHub Release。内容は `list` / `show` / `resolve` / `start_task` / `complete_task` / `archive_task` / `unarchive_task` / `add_task` / `add_note` の CLI、`list --ready` / `--tag`、`export --notes`、`display_id`、`t#` 接頭辞とゼロ埋めIDの受理、Broken pipe の正常終了。**`get_active_tasks` のタイトルが既定120文字に切り詰め**（`title_truncated`、`max_title:0` で無制限）。`archive_task` / `unarchive_task` の MCP にも additive な `expected_version`。サイドバーは長押しで archive（examples 同梱）。
- **0.3.0 メモ**: `task_ids` 配列の統一などで引数名を変えるときは、`deny_unknown_fields` により旧名が即 `-32602` になるため、**旧名を一時的に受理する移行期間**を必ず設ける（受理時に deprecation を返し、次のメジャーで削除）。
- **0.3.0 対応済み**: `SandboxPaths::assert_disjoint` の temp-dir 代理指標を実条件（実DBと prefix 不一致・プロジェクトと相互に prefix 不一致・書込可能）へ置換。`$RUNNER_TEMP` を `TMPDIR` なしで受理し、Nightly の `TMPDIR` 回避を削除。
- **0.2.0 リリース済み（2026-12-06）**: 名前空間移行（`tools["tsumugi"]` で解決、`tools["todo"]` は `tool not found`、`serverInfo.name == "tsumugi"`）を含む。`v0.2.0` タグ（`4062c97`）と GitHub Release（https://github.com/HHKK0127/Tsumugi/releases/tag/v0.2.0）を作成済み。**クライアント設定 `~/.config/opencode/opencode.jsonc` の二重登録から旧キー `todo` を削除した**（`tsumugi` のみ。両方生かすと毎セッションでツール62本が文脈に載る）。0.2.0 時点は crates.io 未公開（`publish = false`、git タグ配布）だったが、**0.2.1 で crates.io 公開へ切り替える**（下記「ライセンス配布」の 4）。

### リリース手順（0.2.0 以降）

配布は crates.io（`cargo publish --locked`）と git のタグ固定（`--tag vX.Y.Z`）の両方。publish した SHA にタグを打つ（後続コミットに打たない。タグが指すツリーが配布物になる）。

1. 変更をコミットし、CI（`test` / `msrv` / `sandbox`）を緑にする。
2. `Cargo.toml` / `Cargo.lock` を新バージョンにし、`CHANGELOG.md` の `[Unreleased]` を `[X.Y.Z] - <日付>` に、`README.md` の `--tag` を新バージョンへ更新する（`tests/readme_tag.rs` が担保）。
3. CI が緑であることを確認して `cargo publish --locked`（トークンは `publish-update` が必要）。
4. **publish した SHA に** `vX.Y.Z` タグを打って push する。
5. リリースワークフロー（`release`）の完了後、ドラフトの本文（`CHANGELOG.md` の該当節）とアセット（`LICENSE-MIT`・`LICENSE-APACHE`・`THIRD-PARTY-LICENSES.md`）を確認し、`gh release edit vX.Y.Z --draft=false` で公開する。
6. `cargo install tsumugi --version X.Y.Z --locked --root ~/.local --force` → `opencode reload`（長寿命 MCP セッションは旧バイナリを握り続ける）。
7. 破壊的な名前空間変更を伴う版のみ、クライアント設定（`~/.config/opencode/opencode.jsonc`）の旧キーを削除する。

### ライセンス配布（2026-12-06 着手）

1. **SPDX ヘッダ＋`deny.toml`＋CI 検査** ✅ — 全 `.rs` の1行目に `// SPDX-License-Identifier: MIT OR Apache-2.0`。`tests/spdx.rs` が自己検証（`ignore` で `src/`・`tests/` を走査、`build.rs` も対象）。CI の `test` ジョブに `cargo deny check licenses`（`EmbarkStudios/cargo-deny-action`）。許可外ライセンスが出たら**リストを広げず報告**する。
2. **リリース成果物への同梱** ✅ — `about.toml`（`deny.toml` と同じ許可リスト。`tests/license_config.rs` が両者の一致を検証）＋ **Markdown テンプレート `about-md.hbs`**。新規 `.github/workflows/release.yml`（既存のリリースWFは無かった）が `v*` タグでタグ名と `Cargo.toml` の version 一致を検査し、`cargo about generate about-md.hbs -o THIRD-PARTY-LICENSES.md` を実行、`LICENSE-MIT`・`LICENSE-APACHE`・`THIRD-PARTY-LICENSES.md` の3点を Release アセットに添付（`workflow_dispatch` はドラフトでドライラン）。バイナリ等の既存アセットは無いため tarball 同梱は不要。
3. **README の `--tag` を機械的に担保** ✅ — `tests/readme_tag.rs` が README 内の全 `--tag vX.Y.Z` が `CARGO_PKG_VERSION` と一致することを検証（0件なら失敗）。リリース手順の「README の `--tag` 更新」は手作業項目として残しつつ、テストで担保される。
4. **crates.io 公開** ✅（dry-run まで） — `publish = false` を削除、`[lib]`（`name`/`path`）を明示、`exclude = ["docs/", ".github/", "release/"]`、README のインストールを `cargo install tsumugi` 主・git タグ副に。`cargo package --locked --list` で 90 ファイル（`docs/`・`.github/` を除外、`CHANGELOG.md`・`tests/` は同梱）、`cargo publish --dry-run` 緑。**実際の `cargo publish` は未実行**（トークンが必要。ユーザー指示待ち）。

`rusqlite` を `optional` にするかは公開後に単独で検討する（feature 分岐がツール層に波及するため）。

### ai-todo 移行（2026-12-06）

- 実DBへ投入済み: `## Tasks` `[ ]` 47件＋`[x]` 7件＋`## Archived Tasks` 169件＝**total 223**（`#192` は `#193` と同一内容の重複のため未投入）。
- **重複4ペアは統合しない**（`duplicates` の誤検知）: `#99<->#100`(0.83) / `#164<->#165`(0.54) / `#113<->#114`(0.51) / `#143<->#144`(0.50)。いずれも「残点束」「次束」の**定型文が共通なだけで対象の vNNN 束が別**（例: #99=v382..v389 と #100=v372..v381）。`merge` は archived 同士でも可（拒否は merged/deleted のみ）だが、使う必要はない。`#150`（ai-todo #99.1）の親 `#151`（ai-todo #99）は不変。

- M1（移行前バックアップ）✅ / M6（dry-run 統一・8ツール）✅
- M3（`sync --full`）✅ / M4（`doctor`）✅ / M2（フック flock）✅ / M5（出力契約）✅
- M10（エラーログ）✅ / M11（トリアージ・再発防止）✅
- B1（マイグレーション8）✅ / B2（関係モデル）✅ / B3（実効ブロッカー）✅
- B4（状態遷移）✅ — v9 で `tasks.blocked_manual` を追加。`blocked`/`todo` の自動遷移、`doctor` の `BLOCKED_STATE_DRIFT` と `--fix`。手動ブロックは**祖先から導出**して子孫へ伝播（列は自分の分だけ、子は `blocked_manual=0`）。dry-run は子孫まで書き込みなしで模擬し、表示件数を適用時の実変更件数と一致させる。
- B4-16〜18 ✅ — 再計算範囲を**逆方向推移閉包（`task_blockers` 逆引き ∪ `parent_id` 子孫、深さ `RECOMPUTE_MAX_DEPTH=16`）**へ拡張（`src/closure.rs`）。閉包は plan で確定して `Plan` に素材として持たせ、apply は再導出しない（`closure::call_count` で固定）。打ち切りは `warn: recompute truncated at 16` を出し、`recompute --all` で復旧。`activity_log` は 1 バッチ 1 行（`action=recompute`、`batch_id`=ULID、`changed=N truncated=BOOL`）。
- F28（不変条件）✅ — `src/invariants.rs` の `run_all` を `doctor --deep` が呼ぶ（読み取り専用、違反で exit 1）。`--deep` は既定より重い。
- F27（サンドボックス）✅ — `sandbox run` / `sandbox replay`（`--features dev`、MCPツール非公開）。SQLite backup API で複製し、隔離した専用パスで実サーバーを固定シナリオ表に沿って駆動。各ミューテーション後に `integrity_check` / `foreign_key_check` / `run_all`。失敗時はディレクトリ保持＋`failure.json`、`sandbox replay` で再現。CI は別ジョブ（PR=short、夜間=all）。
- B5（`defer_until` / 実効手動ブロック / `include_parents`）✅ — v10 で `idx_tasks_defer` を部分索引 `WHERE defer_until IS NOT NULL AND deleted_at IS NULL` に張り替え（`DROP INDEX` してから `CREATE`。`ready` の `defer_until <= :now` 分岐がこの索引を使う）。`defer_until` は厳密な UTC `YYYY-MM-DDTHH:MM:SSZ`（年≤9999、`INVALID_TIMESTAMP`）、**親子継承しない**。`update_task` は三状態（省略=無変更／`null`=クリア／値=設定）。`ready` は実効手動ブロック（自分∪祖先）も除外し、`include_deferred`（各行 `deferred`）と `include_parents`（祖先行は `context_only`、`ready_count`=`total` と `context_count` を別々に）に対応。`run_all` に `DEFER_FORMAT`（error）と `DEFER_ON_DELETED`（warn）。論理削除は `defer_until` を NULL にする（警告は旧データ用）。
- **v10 移行ノート**: `defer_until` は v8 で列だけ存在し v10 まで `ready` が見ていなかった。v10 適用後、実DBに未来の `defer_until` が残っているとそのタスクは `ready` から消える。**2026-12-06 時点の実DB（`~/.local/share/tsumugi/todo.db`）は該当0件**（`defer_until` 非NULLも0件）。
- B6（順序規則・`unblocks`・`why`・defer継承）✅ — `ready` の `ORDER BY` を4段（①blocks上流rank ②実効defer昇順・NULL最後 ③priority ④id_sort）に固定。`sort:"id"` で純 `id_sort` 順に戻せる。`why` は `ready --why` と `list_tasks --why` の各行に `{code, task_id?, reason?}` 配列で出し（`reason?` は B7 の `FORCED` 用の追加。`--json` と `structuredContent` で同一形）、順序は4段キーと一致。語彙は `STATUS_DONE/ARCHIVED/MERGED`・`BLOCKED_BY`・`MANUAL_BLOCK`・`DEFERRED`・`DEFERRED_BY_ANCESTOR`。実効deferは自タスク∪祖先の **MAX**（列は書き換えない）。`unblocks`（新規ツール、31本目）は逆閉包を再利用。`run_all` に `WHY_ORDER_INCONSISTENT`・`UNBLOCKS_DANGLING`。
  - **仕様差（実装は実コードに合わせた）**: 指示の `get_task.why` は該当ツールが無いため `list_tasks --why` に載せた。語彙の `PARENT_NOT_DONE`（親の status は ready を左右しない）と `CROSS_PROJECT_DEP`（`blocks` は同一プロジェクト限定）は到達条件が無いため**未定義**（未使用コードを作らない）。`--sort id` は MCP 引数 `sort:"id"`。
- B7（force ポイント・エラーコード）✅ — v11 で `forced_at` / `forced_reason` / `forced_why` を追加（`forced_active` は導出、列に持たない）。`start_task(force=false)` は ready でないと `NOT_READY`（`structuredContent.error.details.why` に `why` 配列を構造化で同梱）。`force=true` は `reason` 必須（空は `FORCE_REASON_REQUIRED`）、`done/archived/merged` へは `FORCE_ON_DONE`/`FORCE_ON_ARCHIVED`。二重 force は上書き＋再スナップショット。`why` の先頭に `FORCED{reason}`（`forced_active` の間だけ）。`ready --include-forced` は `in_progress` かつ `forced_active` を `forced:true` 付きで返す。終端遷移で `forced_at`/`forced_why` をクリア（`forced_reason` は履歴として残す）。`run_all` に `FORCED_WITHOUT_REASON`（error）・`FORCED_ON_TERMINAL`（error）・`FORCED_STALE`（warn）。
- B8（`critical_path`）✅ — 残作業の最長依存鎖を返す新規ツール（32本目）。辺は実効ブロッカーと同じ2軸（`own_blocker` の推移＋祖先階層）を `effective` CTE から取得し、**最長路はRustのトポロジカルDP**で計算（SQL内で再帰DPしない）。終端状態は鎖から除外し辺は貫通（推移閉包が担う）。同長は `id_sort` 列の辞書順で決定。`truncated` は深さ上限 `CRITICAL_PATH_MAX_DEPTH=64`（読み取り専用の解析用に `RECOMPUTE_MAX_DEPTH` と分離）到達またはノード上限 `CRITICAL_PATH_MAX_NODES=5000` 超過、循環検出時。`length` は常に `path.len()`（`SINGLE` は1）。循環は `reason: CYCLE` で計算済み範囲を返す。`--json` は `{project_id, path, length, truncated, reason?}` で `structuredContent` と同一、非JSONも `truncated:` を必ず出す。`EMPTY` は `length:0`、`SINGLE` は `length:1`（いずれも `reason` 付き）。`run_all` に `CRITICAL_PATH_DANGLING`・`CRITICAL_PATH_DISCONNECTED`（error）。非重み付け（ノード数）。プロジェクト横断は不可（B9）。
- B9（`graph`・`critical_path --all-projects`・`TSUMUGI_TOOLS`）✅ — `graph`（新規33本目）は mermaid/dot を標準出力（`--json` なし）。ノードは `n<gid>["#<id> <title>"]` の別名形式で**ラベルは別名側のみ**。`"` `[` `]` `(` `)` `` ` `` `#` `;` `|` を置換（mermaid は `#35;` 等の実体参照、dot は backslash）、改行・タブは空白1個に畳む。`id_sort` 昇順・`%% project:`/`// project:` ヘッダ・`--depth`（既定 `RECOMPUTE_MAX_DEPTH`）・`--max-nodes`（既定300、超過は本文に `truncated` 行）・`--include-terminal`・`--all-projects`（subgraph 分割）。`critical_path --all-projects` は最長を1本（同長は `id_sort`）。`TSUMUGI_TOOLS` は `ToolRouter::disable_route` で**登録段階**に絞り（未知名は `UNKNOWN_TOOL_FILTER` で起動失敗）、`instructions` 末尾に「絞り込み中: N/33」。`get_info`/`list_tools`/`get_tool` を自前実装（マクロ既定は毎回ルーターを作り直すため）。`run_all` に `GRAPH_NODE_MISSING`（error）。0.2.0 のラインはここまで。

### エラーコード一覧（M10 の `ErrorCode`）

| code | 意味 |
|---|---|
| `BLOCKED` | 実効ブロッカーで塞がれている |
| `WIP_LIMIT` | 同時進行の上限 |
| `VERSION_CONFLICT` | `expected_version` 不一致 |
| `PLAN_TOKEN_MISMATCH` | `--plan-token` が再計算した plan と一致しない（CLI、書き込みゼロ） |
| `NOT_FOUND` | 対象が無い |
| `VALIDATION` | 引数が不正 |
| `DUPLICATE` | 重複 |
| `INVALID_TIMESTAMP` | `defer_until` が厳密な UTC でない |
| `NOT_READY` | ready でないタスクの起動（`details.why` 同梱） |
| `FORCE_REASON_REQUIRED` | `force=true` で `reason` が空 |
| `ALREADY_IN_PROGRESS` | すでに `in_progress` |
| `FORCE_ON_DONE` | `done` への force |
| `FORCE_ON_ARCHIVED` | `archived`/`merged` への force |
| `SQL` / `IO` / `PANIC` / `INTERNAL` | 内部 |

**起動時のみ・非構造化**: `UNKNOWN_TOOL_FILTER`（`TSUMUGI_TOOLS` に未知のツール名）は `cargo`/`serve` の起動時に `anyhow` の平文で stderr に出して終了する。MCP がまだ話し始めていない段階のエラーなので `ErrorCode`／`--json` の対象外、という契約（MCP のエラー面に載せない）。

### 名前空間移行（0.2.0・破壊的）

MCP の名前空間を `todo` → **`tsumugi`** に変更した（`serverInfo.name` も `tsumugi`）。互換エイリアスは無い。

- 旧設定のまま起動すると、ツールは `tool not found` として現れる（サーバーは起動していても、`tools["todo"]` が解決できない）。
- 利用側は次を置換する必要がある: `~/.config/opencode/` の `mcp` 設定キー（`todo` → `tsumugi`）と、プラグイン／保存済みプロンプト中の `tools["todo"]`。
- 移行中は `mcp` に `todo` と `tsumugi` の2キーを同じコマンドで一時登録すると両名前空間が同時に生きる。慣れたら `todo` を削除する。
- 既存インストールの DB パス（`todo.db`）は**変更しない**。



## TODO（未対応・意図的）

- **M5 出力契約の追加（意図的）**: ミューテーションが警告（例: 切り詰められた再計算）を出した場合、`json` エンベロープに `warnings: []` を追加し、非 JSON 出力には末尾に `warn: ...` 行を足す。成功・エラー応答の両方に載せる（`server.rs` の `append_warnings`）。
- **`json` 経路の `total`**: 全件を実体化して件数を数えている。同じ WHERE で `SELECT COUNT(*)` を別に打てば行を作らずに済む（`list_tasks` が数千件のときに効く）。性能最適化として保留。
- **B1（マイグレーション8）**: `tasks` 再構築は `sqlite_master` の前後 diff（`'superseded'` 追加のみ）・インデックス/トリガ再作成・行数一致・`foreign_key_check` 空・`integrity_check` ok・`backup/v8-*.db` 生成で検証する。
- **スキーマ変更の版**: v8 は未リリースのため中身を差し替えた（`task_relations` 4列化など）。v9 で `blocked_manual` を追加済み。**次にスキーマを変えるときは v10 に切ること** — 既存の版を書き換えると、その版の環境が取り残される。
- **`restore --dry-run` が無い（穴）**: DB レベルの `restore <FILE>` は `--force` のみで、破壊操作なのに「何件戻るか（live/archived/deleted の内訳）」を事前に確認できない。`--dry-run` を足す。※ `restore_task` 側の `count_live`/`count_restorable`（`plan.rs`）はタスク単位の復元で、DB 全体の `restore` とは別物。
- **A11（古い完了タスクの圧縮）— 最優先級へ格上げ（2026-12-07）**: ai-todo 移行で done/archived が 176 件増え、実DBが 831KB → 約1MB に膨らんだ（長文ノートが効いている）。`export --notes first`（フック採用）でも 190KB 残るのは、**移行タスクが本文を丸ごと先頭ノートに入れているため**で、`first` は本文を削らない。`export` の縮小は応急であり、**根本は DB 側の圧縮**（古い done/archived の本文/ノートを切り詰め、または別テーブルへ退避）——ここを先にやる価値が上がった。
- **`import_markdown` が CLI に無い（穴）**: MCP ツールのみで、CLI から「`export` → 手編集 → `import_markdown`」の MD ワークフローが使えない。CLI にも `import_markdown`（`--replace`/`--allow-lossy` 付き）を出す。
- **`duplicates` が定型文で誤検知する**: `load_sim_inputs` がタイトルのみを見ているため、「残点束」「次束」のような共通テンプレートで高い類似度になる（実例: `#99<->#100` 0.83）。定型文の除去か本文比較を検討する。当面は結果を目安として扱い、`docs/todo.md` の vNNN 束が同じかを目視で確認する。
- **ai-todo importer は `parent_id` を張らない（意図的）**: `scripts/import-ai-todo.py` は `add_task` のみで親子を張らない（元データに階層がほぼ無いため。Oblivion の 223 件でドット付きIDは `#99.1` の1件だけ）。ドット付きIDが現れたら手当てする。実例として `#99.1` は手作業で親（`#99`）を設定した。
- **`add_task` の重複ガードは正規化タイトルのみ（意図的）**: 同一タイトルは `force=true` で通す（既定で弾くのは意図的）。本文まで比較するには `task_aliases` が正規化タイトルをキーにしているため、スキーマか判定ロジックの作り直しが要る。今回の移行では変えない。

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
