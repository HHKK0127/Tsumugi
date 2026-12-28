# Tsumugi

**Tsumugi** (`tsumugi`) — a SQLite-backed TODO tracker exposed as a **Model Context
Protocol (MCP)** server. Persistent, project-scoped task tracking that any
MCP-capable agent (OpenCode, Cursor, Claude Desktop, …) can drive through tools.

Written in **Rust** (`rmcp` + `rusqlite` bundled). The MCP namespace is
**`tsumugi`**, so `tools["tsumugi"].add_task` is the call.

**Why**: an agent that works across many sessions forgets what it decided. A single
SQLite ledger — plus a read-only Markdown export — keeps that context durable,
suppresses duplicate tasks, and enforces dependency order so an agent can ask
"what is ready?" and trust the answer.

<!-- LANG:JA -->
## 概要（日本語）

Tsumugi は **SQLite に保存する TODO トラッカー**を MCP サーバーとして公開する Rust 製ツールです。
タスクはプロジェクト単位で分離され、`TODO`/`FIXME` などのコード内コメントを取り込む機能も備えます。

- **永続化**: 単一の SQLite データベース（`~/.local/share/tsumugi/todo.db`）に `project_id` で分離して保存
- **スキーマのバージョン管理**: `PRAGMA user_version` で管理し、起動時に未適用のマイグレーションを順に適用。新しすぎるDBは起動を拒否
- **楽観ロック**: 各タスクが `version` を持ち、`update_task` の `expected_version` で競合を検出
- **論理削除**: `delete_task` は `deleted_at` を立てるだけ。`purge=true`/`purge_task` で物理削除、`restore_task` で復元
- **プロジェクト自動判定**: `--root` > `TSUMUGI_PROJECT` > マーカー探索 > 設定の既定値 > cwd（ホーム分裂を回避）
- **MCPツール（37個）**: `add_task` / `add_subtask` / `get_task` / `list_tasks` / `get_active_tasks` / `start_task` /
  `complete_task` / `archive_task` / `unarchive_task` / `update_task` / `delete_task` / `restore_task` /
  `purge_task` / `add_note` / `ready` / `unblocks` / `critical_path` / `graph` / `stats` / `find_duplicates` /
  `merge_tasks` / `unmerge` / `sync_comments` / `import_comments` / `activity` / `views` / `export_markdown` /
  `import_markdown` / `project_info` / `list_projects` / `use_project` / `hook_install` / `auto_archive` /
  `errors` / `compact` / `compact_apply` / `uncompact` など（`server.rs` 参照。`TSUMUGI_TOOLS` でプリセット `read` / `readwrite` / `full` またはカンマ区切りの許可リストを指定可能）
- **ページングと出力形式**: `list_tasks` / `get_active_tasks` / `stats` は `limit`（既定50、0で無制限）と
  `offset`、`format:"json"` に対応
- **完了理由**: `complete_task` の `reason?`。`config.require_reason=true` で空を拒否

### 安全機構

エージェントに書かせる前提で、壊さない・戻せることを優先しています。

- **dry-run は明示的に指定**: 変更系ツールの多くは既定で書き込み、`dry_run: true` を渡すと「何が起きるか」だけを返します（プレビューは本番と同じ検証を通ります）。`apply` を持つ3ツール（`auto_archive` / `sync_comments` / `import_comments`）は `apply` が既定 false で、`apply=true` を渡すまで書き込みません。`apply` と `dry_run` が矛盾すれば `conflicting apply/dry_run` で拒否
- **未知引数の拒否**: ツールの引数は厳格（`deny_unknown_fields`）。綴り間違いや削除済みの引数名は `INVALID_PARAMS`（-32602）で拒否し、エラーメッセージに**受理する引数名**を列挙します。0.3.0 からは送信された余分なキー（`- unexpected: ...`）、不足している必須キー（`- missing: ...`）、スキーマから生成した期待引数（`Expected: { ... }`）も併記します。引数不正は JSON-RPC の**プロトコルエラー**（`-32602`）で返るため、`isError` だけを見る実装は取りこぼします。例外は 0.3.0 のみの移行エイリアス `task_id` / `note` で、隠し引数として受理しつつ `warnings`（非 JSON は `warn:` 行）に `deprecated:` を付けます（0.4.0 で削除）
- **生の JSON-RPC**: `initialize` を先に送る通常のハンドシェイクなら各リクエストの `_meta` は不要。`initialize` 無しの自己完結リクエスト（2026-07-28 以降のインラインライフサイクル。`discover` を含む）は `_meta` に `io.modelcontextprotocol/protocolVersion` と `io.modelcontextprotocol/clientCapabilities` が必要で、無いと `INVALID_PARAMS`（-32602）。最小例: `{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}}}`
- **Plan → apply の一本化**: 走査・判定は `src/plan.rs`（純粋）、書き込みは `src/apply.rs` の1箇所。dry-run と本番が同じ経路を通るため「dry-run では成功したのに本番で違う」が起きない
- **論理削除**: `delete_task` は `deleted_at` を立てるだけ。`restore_task` で復元、`purge` は明示したときだけ物理削除（`force` なしでは論理削除済みのみ）
- **マイグレーション前バックアップ**: スキーマ更新前に `VACUUM INTO` で退避。失敗時は自動で復元（`migrate` は終了コード2で停止）
- **`doctor`**: 読み取り専用の診断（整合性・FK・孤児ソース・ブロッカー循環・古い merged/deleted など）。`--fix` は安全な5項目のみ（`id_sort` 補填・自己マージの NULL 化・非アーカイブの `archived_reason` クリア・署名台帳の再生成・`missing_since` 再計算）。孤立ソース削除・循環解消・FK 修復は**提案のみ**
- **エラーログ**: DB とは別ファイル（`$XDG_DATA_HOME/tsumugi/errors.log`）に JSONL で記録。`triage` で署名集約、`replay` で再現、`triage resolve --test` で再発防止テストを紐付け
- **フックの排他**: pre-commit フックは `<db>.hook.lock` を `flock` で取得して直列化（既定10秒、`TSUMUGI_HOOK_LOCK_TIMEOUT` で変更）。取得失敗はコミットを止めない（`exit 0`）
- **ロックは unix のみ**: `try_flock`（サーバー/マイグレーションの `<db>.server.lock`）は **unix のみ**。非 unix では常に成功を返し**ロックなし**になる。対応は unix のみで、Windows は WSL 経由で使うこと

### 非目標

- Web UI / デーモン常駐
- 図（graph）からの編集
- プロジェクトを跨ぐ `blocks`、`duplicates` 関係
- HTML 形式のグラフ
- Jira / リモート同期

### ドキュメント

- `docs/backlog.md` — 仕様・バックログ（M1〜M11）
- `docs/schema.md` — スキーマとマイグレーションの記録
- [CHANGELOG.md](https://github.com/HHKK0127/Tsumugi/blob/main/CHANGELOG.md) — 変更履歴（0.2.0 の破壊的変更を含む）
- [API ドキュメント](https://hhkk0127.github.io/Tsumugi/) — rustdoc（GitHub Pages）

### 旧 `opencode-todo` からの移行

初回起動時に、旧DB（`~/.local/share/opencode-todo/todo.db`）があり新DBが無ければ、
`VACUUM INTO` で新パスへコピーし `PRAGMA integrity_check` を確認したうえで
`migrated from ...` を stderr に1度だけ出します。**旧DBは削除しません**。
`--db` または `TSUMUGI_DB`/`OPENCODE_TODO_DB` を明示した場合は移行しません。
旧環境変数（`OPENCODE_TODO_*`）は読み取りのみ継続します。

ai-todo（前身の MCP サーバー）からの呼び出し対応:

| ai-todo | tsumugi |
| --- | --- |
| `modify_task` | `update_task`（`expected_version` 必須） |
| `note` | `add_note` |
| `#NNN`（裸） | `t#NNN`（`resolve` で現IDへ） |

### 0.3.0 の引数移行

0.3.0 の破壊的変更です。旧名は **0.3.0 のみ**互換エイリアスとして受理し、`deprecated: task_id -> task_ids` / `deprecated: note -> body` の警告を返します（0.4.0 で削除）。

| 旧 | 新 |
| --- | --- |
| `task_id: "12"` | `task_ids: ["12"]`（1件だけのツールでも配列） |
| `note: "本文"` | `body: "本文"`（`add_task` / `add_subtask` / `update_task` / `add_note`） |

新旧を同時に指定した場合は `VALIDATION` です。`plan_token` はエイリアスを正規化した後の引数から計算するため、旧名と新名で同じトークンになります。ツールスキーマには新名だけが現れます。

### ツールの絞り込み（`TSUMUGI_TOOLS`）

未指定時は全37ツールを公開します（既定を絞るのは 0.4.0 以降）。`TSUMUGI_TOOLS` には次のプリセット、カンマ区切りのツール名、またはその組み合わせ（例: `read,graph`）を指定できます。未知名は起動時に `UNKNOWN_TOOL_FILTER` で失敗します。

- `read`（11）: `activity` / `errors` / `find_duplicates` / `get_active_tasks` / `get_task` / `list_projects` / `list_tasks` / `project_info` / `ready` / `stats` / `unblocks`。読み取り専用ですが `compact` 系と `graph` / `critical_path` は含みません。
- `readwrite`（25）: `read` に `add_task` / `add_subtask` / `start_task` / `complete_task` / `update_task` / `merge_tasks` / `unmerge` / `archive_task` / `unarchive_task` / `delete_task` / `restore_task` / `purge_task` / `add_note` / `views` を加えた日常操作用。管理・入出力・圧縮・グラフ系は含みません。
- `full`（37）: 全ツール。

## インストール

```bash
# crates.io から
cargo install tsumugi --locked
# リポジトリのタグを固定して（--locked 必須）
cargo install --git https://github.com/HHKK0127/Tsumugi --tag v0.2.14 --locked
# クローン済みのリポジトリ内なら
cargo install --path . --root ~/.local --force --locked   # ~/.local/bin/tsumugi
```

## OpenCode への登録

`~/.config/opencode/opencode.jsonc` の `mcp.servers`（名前空間は `tsumugi`）:

```jsonc
{
  "mcp": {
    "servers": {
      "tsumugi": {
        "type": "local",
        "command": ["/absolute/path/to/tsumugi"],
        "codemode": true
      }
    }
  }
}
```

## 他のクライアント

OpenCode 以外（Warp など）でも、stdio の MCP サーバーとして登録すれば使える。
Warp の設定例（WSL 内／Windows 側の両形態、**実機未検証**）は
[docs/clients/warp.md](https://github.com/HHKK0127/Tsumugi/blob/main/docs/clients/warp.md) を参照。

## 自動化・プラグイン

MCP ツール一覧とは別に、`list` / `show` / `resolve` と `start_task` / `complete_task` は **CLI 専用**のコマンドです（プラグインや短周期ポーリング向け）。

### CLI

```bash
# 開いているタスクを1行1件で（`display_id<TAB>status<TAB>flags<TAB>title<TAB>id`、
# flags は B=blocked / D=deferred / 両方 BD / 無ければ空）→ rg に流す
tsumugi list --format plain | rg キーワード

# 先頭の生 id を取って show に渡す（最終列が id）
tsumugi show "$(tsumugi list --format plain | awk -F'\t' '{print $NF}' | head -1)"

# 整列表（ID / status / priority / blocked / title）
tsumugi list --format table

# 保存済み view を実行（key:value を空白区切りで AND。キー: status/tag/priority/ready/blocked）
tsumugi list --view weekly

# 完了に commit sha を記録（git は叩かない。`commit: <sha>` のノートを足す）
tsumugi complete_task 18 --reason "done" --commit abc1234

# 次にやる1件（ready が空なら出力なしで exit 1。エラーは exit 2）
tsumugi next

# 親の下にサブタスクを追加（--blocks / --force / --status / --due / --assignee / --note / --description）
tsumugi add_subtask 18 "下調べ" --priority high --blocks 12

# フィールド更新（親は --parent-id で設定、--no-parent で解除、省略で維持）
tsumugi update_task 18 --priority high --parent-id 5

# 状態をまたいで全件、元の ai-todo ID 付きで
tsumugi list --all --with-source-ref

# 変更の前に1件を読む（notes / sources / activity / version / source_ref が入る）
tsumugi show 18

# ai-todo のIDから tsumugi のIDを引く（first note の `ai-todo:#N` を逆引き）
tsumugi resolve 239   # -> 1

# 状態遷移（`show` で読んだ version を楽観ロックとして渡す）
tsumugi start_task 18 --expected-version 3
tsumugi complete_task 18 --expected-version 4 --reason "..."

# ready なタスクだけ / タグで絞る（複数タグは AND、完全一致）
tsumugi list --ready --tag esm

# 追加（CLI）
tsumugi add_task "タイトル" --priority high --assignee agent:main --tag esm --json
tsumugi add_note 18 "本文" --json

# Markdown を取り込む（空のプロジェクト前提。--replace はこのプロジェクト内のタスクを全削除してから取り込む。
# 適用には --plan-token か --yes が必要。--dry-run は削除/取り込み件数と plan_token を出す）
tsumugi import_markdown docs/todo.md --dry-run
tsumugi import_markdown docs/todo.md --replace --plan-token <PLAN_TOKEN>

# 古い done/archived の長文を圧縮（候補と本文を表示。要約は呼び出し側で生成）
tsumugi compact --older-than 30 --min-chars 200
# 要約で置換（原文は activity_log に退避。dry-run で plan_token を確認）
tsumugi compact_apply 18 --summary "要約" --dry-run
tsumugi compact_apply 18 --summary "要約" --plan-token <PLAN_TOKEN>
# 退避した原文から戻す
tsumugi uncompact 18
```

- `list` は JSON を既定にし、`assignee` を各行に含めます。`etag` も含み、同じ状態なら `--etag <prev>` が `{"unchanged":true}` を返すので、ポーリング側は再描画を省けます。`etag` は**プロジェクト＋フィルタ＋全行の正規化 JSON**から計算する決定的な値で、時刻・乱数・プロセス依存は入りません。
- 更新は `show` で読んだ `version` を `update_task` / `start_task` / `complete_task` の `expected_version` に渡します。`VERSION_CONFLICT` が返ったら終了コード 2 です。`show` で読み直して再取得してください。
- `start_task` / `complete_task` は成功時に `{"id","status","version"}` を1個の JSON で返し、拒否時は終了コード 2 と `{"error":{"code","message","details"}}` を返します（`VERSION_CONFLICT` / `NOT_READY` / `NOT_FOUND` など）。`NOT_READY` の `details.why` が理由（例 `BLOCKED_BY`）です。**拒否を握りつぶさず、自動で `--force` しない**でください。
- `--dry-run` は `plan_token`（plan 内容＋プロジェクト＋対象 version のハッシュ）を返します。`task_ids` などのタスクIDは `1` / `#1` / `t#1` / `001` の表記を正規化してからハッシュするため、同じ対象なら同じトークンになります。`--plan-token <t>` を付けた実行は plan を計算し直し、一致しなければ `PLAN_TOKEN_MISMATCH`（exit 2、**書き込みゼロ**）で止まります。トークンは**最適化ではなく、dry-run で見た状態との一致保証**です（安全境界ではありません）。省略すれば従来どおり再計画・再検証して書き込みます。MCP の `dry_run` を持つ全21ツールも `dry_run: true` の `structuredContent.plan_token` を返し、書き込み時の `plan_token` 引数で同じ照合をします（不一致は `PLAN_TOKEN_MISMATCH`、書き込みゼロ、省略時は従来どおり）。
- 日付: `due` は free text で検証されません（ISO `YYYY-MM-DD` は推奨）。`defer_until` は厳密な UTC `YYYY-MM-DDTHH:MM:SSZ` で、不正なら `INVALID_TIMESTAMP` で弾きます。
- `import_markdown <PATH>` は MCP と同じ取り込み（format 1/2）。空のプロジェクトが前提で、既存内容を置き換えるには `--replace` が必要です。`--replace` を適用するには `--plan-token` か `--yes` のどちらかが必須です（`--dry-run` は不要）。どちらも無ければ `VALIDATION` で止まり何も書きません。`--replace` は**このプロジェクト内の全行（サブタスク・ゴミ箱の `deleted_at` 行・`merged` 行を含む）を物理削除**してから取り込みます。ゴミ箱から戻したいものがあるなら `--replace` の前に `restore_task` で戻してください。他プロジェクトには影響しません。削除に伴い notes / tags / sources / blockers / aliases は CASCADE で消え、これらは復元できません。`lossy:` 表示の `activity` は「既存の `activity_log` の該当行は残るが、`notes` 等は失われる」という意味です。`activity_log` の既存行は残ります（削除したタスクの `task_id` を指す行は参照先を失ったまま、または同じ id で再取り込みされたタスクに紐づいたまま残る。`ACTIVITY_ORPHAN_PROJECT` はプロジェクト欠落のみ検査）。`--replace` は `action=replace` の行を残します。それより前の履歴は、同じ id の別タスクのものです（id は再利用されるため）。この行の `new_value` は `deleted=<削除件数> imported=<取り込み件数>` です。プロジェクト全体の `activity` には全件の `replace` 行が残り、`activity --task <id>` と `show` の activity には最新の `replace` 行だけが現れます。Markdown からはノート・activity・ブロッカー・merge 履歴を復元できないため、ノート行（`> `）を含むファイルは `--allow-lossy` を明示しない限り拒否され、指定時はノートを落として取り込みます。`--dry-run` は削除件数（`--replace` 時）・取り込み件数と `plan_token` を出します。
- `compact --older-than <days>` は、`done`/`archived` で最終更新が days 日より古く、本文（description + notes）が `--min-chars`（既定200）文字以上の未圧縮タスクを候補として**本文付きで**表示します（要約は生成しません）。`in_progress` や短い本文は対象外で、`source_ref` の有無ではなく本文の長さで判定します。`compact_apply <ID> --summary <TEXT>` は本文を非空の要約1件のノートに置換し（description はクリア）、原文は `activity_log` の `action=compact` 行に JSON で退避します（200文字切り詰めなし）。`source_ref`（`ai-todo:#N`）がある場合は要約ノートの先頭にマーカーを保持し、`show` には `"compacted": true` が入ります。二重圧縮は `VALIDATION` で拒否します。`uncompact <ID>` は最新の `compact` 行から description と notes（作成時刻を含む）を復元し `action=uncompact` を記録します（圧縮後に本文が変わっている場合は上書き防止で拒否）。`compact_apply` と `uncompact` は `--dry-run`/`--plan-token` を持ち、不一致は `PLAN_TOKEN_MISMATCH`（exit 2・書き込みゼロ）です。圧縮済みタスクの要約が空、または退避原文が空の状態は不変条件 `COMPACTED_SUMMARY_EMPTY` / `COMPACTED_ORIGINAL_MISSING` で検出します。
- `--ready` は ready 集合との積（`ready` と同じ条件を共有）、`--tag` は完全一致（複数は AND）。`--all` は status の既定を解除するだけで、`--ready` はさらに積になります。`--max-title N`（既定 120、0 で無制限）は切り詰めて末尾に `…` と `title_truncated:true` を付けます（`get_active_tasks` も同じ既定・同じ挙動）。**全文は `show <id>` で取ってください**。
- `add_task` / `add_note` の CLI も同じ処理（重複タイトルのガード・`t#`/ゼロ埋めの正規化）を通ります。`--json` は `id` / `display_id` / `version` を返します。`--dry-run` は**プレビューのみ**で、採番される `id` / `version` は出しません（`add` は plan/apply を通らないため）。
- `blocked` は**実効**（自分の分＋祖先継承）です。表示の正しさに直結します。
- `duplicates` は1組ごとに `score` / `title_sim` / `body_sim` / `bonus` を出します。本文（description + notes）がある場合は `title_sim * sqrt(body_sim)`、無い場合は `title_sim` に、file/tag ボーナス `bonus`（同一ファイル +0.10、タグ重複 +0.05）を足して 0..1 に丸めた値が `score` です（`score = min(1, … + bonus)`、`body_sim=-` は本文なし）。本文の無いタスク同士では `title_sim` のみで判定されます。閾値（既定 0.50）は `score` に掛かります。本文が書き換わった本物の重複は合成で抑制されるので、`--min-score <0..1>` を明示指定して救済できます（MCP は `threshold`）。結果は目安として扱い、対象範囲（vNNN 束など）が同じかを確認してから統合してください。
- 保存済み view のクエリは空白区切りの `key:value` を AND で評価します（キー: `status` / `tag` / `priority` / `ready` / `blocked`。`status` / `tag` / `priority` はカンマ区切り可）。`blocked` は status の一種で、ブロック中のタスクは status が `blocked` になるため `status:todo blocked:true` は空になります。`blocked:true` 単独か `status:todo,blocked` を使ってください。`ready:true`（todo かつ未ブロック・未延期）と `blocked:true` はほぼ補集合です。

### IDの書き方

- 入力は `1` / `#1` / `t#1` / `T#1` / `001` を受理します（`.` 区切りの各要素の先頭ゼロは無視）。
- 出力の `id` はベア（`18`）。表示用に `display_id`（`#018`）があります。
- 裸の `#NNN` は**移行前の文書では** ai-todo のIDです。`resolve <ai-todo-id>` で現IDに引けます。画像番号など非タスク番号もあります（例: golden 画像の `#1`/`#2`）。

### エクスポートのノート量

`export --notes full|first|none`（既定 `full`）。**フックは `none` を使います**（ノート全文で約1.6MBになり、毎コミットの `git add` 差分が実用にならないため）。コマンド既定は `full` のままなので、人が `tsumugi export` を実行したときはノートが付きます。`first` は先頭ノートと、先頭に無ければ `ai-todo:#N` マーカーを含む最初のノートだけを書きます。

### pre-commit フック

`hook_install` が `.git/hooks/pre-commit` に自前ブロック（`# tsumugi` … `# tsumugi end`）を書きます。ブロックは `sync` と `export --notes none` を実行し、生成物を `git add` します。**生成器を変えたので、既存のフックは再実行して更新してください**（`hook_install` は冪等）。

### OpenCode サイドバー（外部プラグイン）

OpenCode 用のサイドバー例は [examples/opencode/tsumugi-sidebar/](https://github.com/HHKK0127/Tsumugi/tree/main/examples/opencode/tsumugi-sidebar) にあります（プラグイン本体 `tui.tsx` と `cli.json` の登録例）。**クリックで選択／解除（todo ⇄ in_progress）、長押し（500ms 以上）で完了**します。tsumugi 内蔵の機能ではなく、OpenCode 側へコピーして使う外部プラグインです。

## 設定ファイル

`~/.config/tsumugi/config.json`:

```json
{
  "default_project": "/path/to/primary/project",
  "comment_kinds": ["TODO", "FIXME", "HACK", "XXX", "BUG"],
  "ignore_dirs": [".git", "node_modules", "target", "dist", "build"],
  "require_reason": false,
  "auto_archive_days": null,
  "stale_days": 14,
  "error_args_max_chars": 80
}
```

`error_args_max_chars` はエラーログの `args` に保存する各文字列の最大文字数です（既定80、0で無制限）。長い `reason` や引数を `errors` / `triage` で追跡したいときに引き上げます。

## 生成物とドキュメント

- タスクの生成物は **`docs/todo.md`**（`config.export_path` で変更可、`.gitignore` 済み）。**相対 `export_path` はプロジェクトルート基準**（0.2.3 以降。以前は cwd 基準）、絶対パスはそのまま使います。`tsumugi export-path` は解決後の絶対パスを表示します。**手書きの散文を置かないでください** — 次回 `export` で消えます。
- 手書きのメモは `docs/backlog.md` / `docs/schema.md` に置きます。
- 改行は `.gitattributes`（`* text=auto eol=lf`、`docs/todo.md text eol=lf`）で LF に正規化しています。
- 既知の制約:
  - `gid` 上限（12）に達すると ID のゼロ埋めを外し右寄せのみになります（HTML 等幅が崩れうる）。
  - `docs/todo.md` は生成物です（手編集は次回 `export` で失われます）。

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
- **MCP tools (37)**: `add_task`, `add_subtask`, `get_task`, `list_tasks`,
  `get_active_tasks`, `start_task`, `complete_task`, `archive_task`,
  `unarchive_task`, `update_task`,
  `delete_task`, `restore_task`, `purge_task`, `add_note`, `ready`, `unblocks`,
  `critical_path`, `graph`, `stats`, `find_duplicates`, `merge_tasks`, `unmerge`,
  `sync_comments`, `import_comments`, `activity`, `views`, `export_markdown`,
  `import_markdown`, `project_info`, `list_projects`, `use_project`, `hook_install`,
  `auto_archive`, `errors`, `compact`, `compact_apply`, `uncompact` (see `server.rs`; `TSUMUGI_TOOLS` accepts the `read` / `readwrite` / `full` presets or a comma-separated allow-list).
- **Paging & formats**: `limit` / `offset` / `format:"json"` on `list_tasks`,
  `get_active_tasks`, `stats`.
- **Completion reason**: `complete_task(reason?)`; `config.require_reason` rejects empty.
- **Strict arguments**: tool arguments are strict (`deny_unknown_fields`); a
  misspelled or retired key is `INVALID_PARAMS` (-32602) and the message lists
  the accepted names. Since 0.3.0 the error also shows unexpected keys
  (`- unexpected: ...`), missing required keys (`- missing: ...`), and the
  expected arguments derived from the schema (`Expected: { ... }`). Argument
  errors are a JSON-RPC **protocol** error (-32602), so a client that only
  checks `isError` misses them. Exception: in 0.3.0 only the migration aliases
  `task_id` / `note` are accepted as hidden arguments with a `deprecated:`
  warning in `warnings` (or a `warn:` line); they are removed in 0.4.0.
- **Raw JSON-RPC**: with a normal `initialize` handshake, per-request `_meta`
  is optional. A self-contained request without `initialize` (the 2026-07-28
  inline lifecycle, including `discover`) must carry `_meta` with
  `io.modelcontextprotocol/protocolVersion` and
  `io.modelcontextprotocol/clientCapabilities`, or it is `INVALID_PARAMS`
  (-32602). Minimal example:
  `{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}}}`

### Migrating from `opencode-todo`

On first run, if the legacy database exists (`~/.local/share/opencode-todo/todo.db`)
and the new one does not, it is copied with `VACUUM INTO`, verified with
`PRAGMA integrity_check`, and `migrated from ...` is printed once to stderr. The
legacy database is left in place. Migration is skipped when the database path is
set explicitly. Legacy `OPENCODE_TODO_*` environment variables are still read.

Call mapping from ai-todo (the predecessor MCP server):

| ai-todo | tsumugi |
| --- | --- |
| `modify_task` | `update_task` (`expected_version` required) |
| `note` | `add_note` |
| `#NNN` (bare) | `t#NNN` (map to the current id with `resolve`) |

### Migrating to 0.3.0 arguments

This is the 0.3.0 breaking change. The old names are accepted as compatibility aliases **only in 0.3.0**, with `deprecated: task_id -> task_ids` / `deprecated: note -> body` warnings (removed in 0.4.0).

| Old | New |
| --- | --- |
| `task_id: "12"` | `task_ids: ["12"]` (an array even for single-target tools) |
| `note: "body text"` | `body: "body text"` (`add_task` / `add_subtask` / `update_task` / `add_note`) |

Passing both old and new names is `VALIDATION`. `plan_token` is computed after alias normalization, so the old and new spellings produce the same token. Tool schemas expose only the new names.

### Tool presets (`TSUMUGI_TOOLS`)

With no setting all 37 tools are exposed (narrowing the default is deferred to 0.4.0). `TSUMUGI_TOOLS` accepts the following presets, a comma-separated tool list, or a combination (e.g. `read,graph`). An unknown name fails startup with `UNKNOWN_TOOL_FILTER`.

- `read` (11): `activity`, `errors`, `find_duplicates`, `get_active_tasks`, `get_task`, `list_projects`, `list_tasks`, `project_info`, `ready`, `stats`, `unblocks`. Read-only, intentionally excluding the compaction family and `graph` / `critical_path`.
- `readwrite` (25): `read` plus `add_task`, `add_subtask`, `start_task`, `complete_task`, `update_task`, `merge_tasks`, `unmerge`, `archive_task`, `unarchive_task`, `delete_task`, `restore_task`, `purge_task`, `add_note`, `views` for day-to-day work. Admin, import/export, compaction and graph tools stay in `full`.
- `full` (37): every tool.

### Install

```bash
# From crates.io
cargo install tsumugi --locked
# From the repository (pinned tag; --locked is required)
cargo install --git https://github.com/HHKK0127/Tsumugi --tag v0.2.14 --locked
# Inside a clone
cargo install --path . --root ~/.local --force --locked   # installs ~/.local/bin/tsumugi
```

### Docs

API documentation (rustdoc) is published at
<https://hhkk0127.github.io/Tsumugi/>.

## Automation & plugins

Besides the MCP tool list, `list` / `show` / `resolve` and `start_task` /
`complete_task` are **CLI-only** commands (for plugins and short-interval polling).

### CLI

```bash
# One line per open task (`display_id<TAB>status<TAB>flags<TAB>title<TAB>id`;
# flags is B=blocked / D=deferred / BD / empty) -> pipe to rg
tsumugi list --format plain | rg keyword

# Take the first raw id and hand it to show (the id is the last column)
tsumugi show "$(tsumugi list --format plain | awk -F'\t' '{print $NF}' | head -1)"

# Aligned table (ID / status / priority / blocked / title)
tsumugi list --format table

# Run a saved view (space-separated `key:value` AND; keys:
# status/tag/priority/ready/blocked)
tsumugi list --view weekly

# Record a commit sha on completion (tsumugi never runs git; it adds a
# `commit: <sha>` note)
tsumugi complete_task 18 --reason "done" --commit abc1234

# The single next ready task (no output and exit 1 when ready is empty; an
# error is exit 2)
tsumugi next

# Add a subtask under a parent (--blocks / --force / --status / --due /
# --assignee / --note / --description)
tsumugi add_subtask 18 "investigate" --priority high --blocks 12

# Update fields (the parent: --parent-id sets, --no-parent detaches, neither
# leaves it)
tsumugi update_task 18 --priority high --parent-id 5

# Every status, with the original ai-todo id
tsumugi list --all --with-source-ref

# Read one task before changing it (notes / sources / activity / version / source_ref)
tsumugi show 18

# Map an ai-todo id to the tsumugi id (reverse-looks-up the first note `ai-todo:#N`)
tsumugi resolve 239   # -> 1

# Transitions (pass the version read from `show` as the optimistic lock)
tsumugi start_task 18 --expected-version 3
tsumugi complete_task 18 --expected-version 4 --reason "..."

# Only ready tasks / filter by tag (multiple tags AND, exact match)
tsumugi list --ready --tag esm

# Add (CLI)
tsumugi add_task "title" --priority high --assignee agent:main --tag esm --json
tsumugi add_note 18 "body" --json

# Import Markdown (empty project; --replace deletes this project's tasks first;
# applying it requires --plan-token or --yes; --dry-run prints delete/import counts and plan_token)
tsumugi import_markdown docs/todo.md --dry-run
tsumugi import_markdown docs/todo.md --replace --plan-token <PLAN_TOKEN>

# Compact old done/archived long bodies (prints candidates + body; the caller
# generates the summary)
tsumugi compact --older-than 30 --min-chars 200
tsumugi compact_apply 18 --summary "summary" --dry-run
tsumugi compact_apply 18 --summary "summary" --plan-token <PLAN_TOKEN>
tsumugi uncompact 18
```

- `list` defaults to JSON and includes an `etag`; pass `--etag <prev>` and an
  unchanged state returns `{"unchanged":true}`, so a poller can skip redrawing.
  The `etag` is deterministic (project + filter + all normalized rows); no clock,
  randomness, or process state.
- Pass the `version` read from `show` as `expected_version` to `update_task` /
  `start_task` / `complete_task`. A `VERSION_CONFLICT` exits 2; re-read with
  `show` and refetch.
- `start_task` / `complete_task` return one JSON object `{"id","status","version"}`
  on success and exit 2 with `{"error":{"code","message","details"}}` on refusal
  (`VERSION_CONFLICT` / `NOT_READY` / `NOT_FOUND`, ...). `details.why` on
  `NOT_READY` is the reason (e.g. `BLOCKED_BY`). Never swallow a refusal, and
  never auto-`--force`.
- `--dry-run` prints a `plan_token` (a hash of the plan, the project and the
  versions it was built from). An apply with `--plan-token <t>` replans and
  refuses with `PLAN_TOKEN_MISMATCH` (exit 2, **zero writes**) when the state
  or arguments differ; task-id spellings (`1` / `#1` / `t#1` / `001`) are
  normalized before hashing. The token is a **guard that the state you reviewed is still the
  state being applied** — not an optimisation and not a security boundary;
  omitting it replans and re-validates as before. On MCP, all 21 tools with
  `dry_run` return `structuredContent.plan_token` and accept `plan_token` on the
  write (mismatch is `PLAN_TOKEN_MISMATCH`, zero writes; omitting it is the old
  path).
- Dates: `due` is free text and is not validated (ISO `YYYY-MM-DD` is
  recommended); `defer_until` must be strict UTC `YYYY-MM-DDTHH:MM:SSZ` and is
  rejected with `INVALID_TIMESTAMP`.
- `import_markdown <PATH>` mirrors the MCP tool (format 1/2). It expects an
  empty project unless `--replace` is given. Applying `--replace` requires
  either `--plan-token` or `--yes` (`--dry-run` is exempt); with neither it
  stops with `VALIDATION` and writes nothing. `--replace` **physically deletes
  every row in this project** (subtasks, trash rows with `deleted_at`, and
  `merged` rows) before importing. If you have anything to recover from the
  trash, run `restore_task` before `--replace`. Other projects are unaffected.
  The delete cascades to notes, tags, sources, blockers, and aliases, and
  these cannot be restored. `activity` in the `lossy:` notice means existing
  `activity_log` rows remain while `notes` etc. are lost. Existing
  `activity_log` rows are preserved (rows pointing at deleted tasks keep their
  `task_id` with no target, or attach to a newly imported task that reuses the
  same id; `ACTIVITY_ORPHAN_PROJECT` only checks missing projects). `--replace` leaves one `action=replace` row:
  history before it belongs to a different task with the same id (ids are
  reused). Its `new_value` is `deleted=<deleted count> imported=<imported
  count>`. Project-wide `activity` keeps every `replace` row; `activity --task
  <id>` and `show` activity include only the newest `replace` marker.
  Markdown cannot restore notes, activity, blockers, or merge history, so a
  file with note lines (`> `) is refused unless `--allow-lossy` is passed (the
  notes are then dropped). `--dry-run` prints the delete count (with
  `--replace`), the import count, and a `plan_token`.
- `compact --older-than <days>` lists `done`/`archived` tasks whose `updated_at`
  is older than that many days and whose body (description + notes) is at least
  `--min-chars` characters (default 200), returning the candidate body itself
  (it does not generate summaries). `in_progress` tasks and short bodies are
  excluded; `source_ref` tasks follow the same body-length rule.
  `compact_apply <ID> --summary <TEXT>` replaces the body with one non-empty
  summary note (clearing `description`) and archives the original as JSON in
  an `activity_log` row (`action=compact`, full untruncated text).
  A `source_ref` marker (`ai-todo:#N`) is preserved at the head of the summary
  note, and `show` reports `"compacted": true`. Double compaction is refused
  with `VALIDATION`. `uncompact <ID>` restores description + notes (including
  their `created_at`) from the latest `compact` row and records
  `action=uncompact`; it refuses if the body changed after compaction.
  Both `compact_apply` and `uncompact` support `--dry-run`/`--plan-token`
  (`PLAN_TOKEN_MISMATCH`, exit 2, zero writes). Invariants
  `COMPACTED_SUMMARY_EMPTY` and `COMPACTED_ORIGINAL_MISSING` flag an empty
  summary or missing archived original.
- `--ready` intersects with the ready set (sharing the `ready` conditions);
  `--tag` is an exact match (multiple tags AND). `--all` only lifts the default
  status filter, and `--ready` stacks on top. `--max-title N` (default 120,
  0 = unlimited) cuts a title and appends `…` with `title_truncated:true` (the
  same default and behaviour as `get_active_tasks`). **Get the full text with
  `show <id>`.**
- The `add_task` / `add_note` CLI go through the same paths (duplicate-title
  guard, `t#`/zero-padding normalisation). `--json` returns `id` / `display_id`
  / `version`. `--dry-run` is a **preview only** and does not print the id /
  version it would allocate (`add` does not go through plan/apply).
- `blocked` is **effective** (own plus inherited from ancestors); it drives
  display correctness.
- `duplicates` prints `score` / `title_sim` / `body_sim` / `bonus` per pair.
  With a body (description + notes) on both sides the base is `title_sim *
  sqrt(body_sim)`, otherwise `title_sim` alone; adding `bonus` (shared file
  +0.10, overlapping tags +0.05) and clamping to 0..1 gives `score` (`score =
  min(1, ... + bonus)`; `body_sim=-` means no body). Tasks without bodies are
  scored by `title_sim` alone. The threshold (default 0.50) applies to
  `score`. A rewritten body can suppress a real duplicate, so
  pass `--min-score <0..1>` explicitly to rescue it (MCP: `threshold`). Treat
  results as a hint and check that the scope (e.g. a vNNN bundle) matches
  before merging.
- A saved view query ANDs whitespace-separated `key:value` tokens (keys:
  `status` / `tag` / `priority` / `ready` / `blocked`; `status`, `tag`, and
  `priority` accept comma-separated values). A blocked task has status
  `blocked`, so `status:todo blocked:true` matches nothing; use `blocked:true`
  alone or `status:todo,blocked`. `ready:true` (todo and not blocked/deferred)
  and `blocked:true` are nearly complements.

### Task ids

- Inputs `1` / `#1` / `t#1` / `T#1` / `001` are accepted (leading zeros of each
  `.`-separated segment are ignored).
- The output `id` is bare (`18`); `display_id` (`#018`) is for display.
- A bare `#NNN` is an ai-todo id **in pre-migration documents**;
  `resolve <ai-todo-id>` maps it to the current id. Some numbers are not tasks
  (e.g. golden images `#1`/`#2`).

### Export note volume

`export --notes full|first|none` (default `full`). **The hook uses `none`** (the
notes made the file ~1.6 MB and the per-commit diff unusable); the CLI default
stays `full`. `first` writes the head note and, if the head does not already carry one, the first note with an `ai-todo:#N` marker.
`config.export_path` may be absolute or
**project-root-relative** (a relative path is no longer cwd-relative as of
0.2.3); `export-path` prints the resolved absolute path.

### pre-commit hook

`hook_install` writes its own block (`# tsumugi` … `# tsumugi end`) into
`.git/hooks/pre-commit`. The block runs `sync` and `export --notes none`, then
`git add`s the output. **The generator changed, so re-run it to refresh an
existing hook** (`hook_install` is idempotent).

**Platform**: locking is **unix only**. `try_flock` (the server/migration
`<db>.server.lock`) always succeeds on non-unix, i.e. **no lock**. Use Windows
via WSL.

### OpenCode sidebar (external plugin)

An OpenCode sidebar example lives in
[examples/opencode/tsumugi-sidebar/](https://github.com/HHKK0127/Tsumugi/tree/main/examples/opencode/tsumugi-sidebar)
(the plugin `tui.tsx` plus the `cli.json` registration example). **A
click toggles select / deselect (todo ⇄ in_progress) and a long press (500 ms or
more) completes.** It is not built into tsumugi; it is an external plugin you
copy into OpenCode.

## Layout

```
src/
  main.rs        # CLI entry point (runs legacy migration first)
  lib.rs         # crate root
  config.rs      # paths (new + legacy) + JSON config
  legacy.rs      # one-time migration from opencode-todo
  migrate.rs     # backup / restore / lock around migrations
  db.rs          # SQLite connection + pragmas
  migrations.rs  # user_version migrations (v1..v11)
  models.rs      # enums and data structures
  project.rs     # project-root resolution
  store.rs       # task read/write operations
  plan.rs        # pure dry-run plans (build + render + summary)
  apply.rs       # the single writer: applies a Plan
  closure.rs     # reverse-closure recompute scope (RECOMPUTE_MAX_DEPTH)
  ops.rs         # shared CLI/MCP operations (sync, export, views)
  doctor.rs      # read-only diagnostics + safe --fix
  invariants.rs  # run_all: consistency invariants (doctor --deep)
  errors.rs      # persistent error log, signatures, triage
  output.rs      # output contract (json / jsonl / porcelain, fields)
  comments.rs    # TODO/FIXME scanner
  hash.rs        # dependency-free SHA-1
  formatting.rs  # Markdown rendering
  export.rs      # Markdown export (format 2)
  graph.rs       # dependency-graph rendering (mermaid / dot)
  similarity.rs  # duplicate detection
  hooks.rs       # pre-commit hook (flock-serialized)
  server.rs      # MCP tools + handler
tests/
  integration.rs # store + migrations + scanner tests
  plan_*.rs      # per-tool Plan/dry-run suites
  m2_hooks.rs    # hook flock
  m3_full.rs     # sync --full
  m4_doctor.rs   # doctor
  m5_output.rs   # output contract
  m10_errors.rs  # error log
  m11_triage.rs  # triage / replay
  golden.rs      # golden fixtures
examples/
  opencode/tsumugi-sidebar/  # external OpenCode TUI plugin (not built in)
```

## For agents

Working **inside** this repository? Read
[AGENTS.md](https://github.com/HHKK0127/Tsumugi/blob/main/AGENTS.md) first — build
gates, the plan/apply split, the closure rule, and invariant policy.

## License

Dual-licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](https://github.com/HHKK0127/Tsumugi/blob/main/LICENSE-APACHE))
- MIT license ([LICENSE-MIT](https://github.com/HHKK0127/Tsumugi/blob/main/LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this work, as defined in the Apache-2.0 license, shall be
dual-licensed as above, without any additional terms or conditions.
