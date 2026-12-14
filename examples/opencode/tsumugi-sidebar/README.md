# tsumugi sidebar for OpenCode

An **external** OpenCode TUI plugin that shows `tsumugi list` in the
`sidebar.content` slot and lets you **select / deselect a task by clicking its
row and complete it with a long press**. It is not part of tsumugi: it is a
separate plugin you copy into your OpenCode config, so tsumugi itself stays a
plain MCP server plus CLI.

The data source is the CLI only (`tsumugi list` / `show` / `start_task` /
`unarchive_task` / `complete_task`); it never calls the MCP tools.

## Files

| File | Purpose |
| --- | --- |
| `tui.tsx` | The plugin. This is the working copy (hot-reloaded to `ok` in a live OpenCode). |
| `cli.json` | Example `~/.config/opencode/cli.json` registration. |

## Install

1. Copy the plugin into your OpenCode config:

   ```bash
   mkdir -p ~/.config/opencode/plugins/tsumugi-sidebar
   cp tui.tsx ~/.config/opencode/plugins/tsumugi-sidebar/tui.tsx
   ```

2. Point it at your environment. The plugin reads three environment variables
   (with general defaults), so set these instead of editing the file:

   ```bash
   export TSUMUGI_BIN="$HOME/.local/bin/tsumugi"           # the CLI binary
   export TSUMUGI_ROOT="/path/to/your/project"             # the project to show
   export TSUMUGI_DB="$HOME/.local/share/tsumugi/todo.db"  # optional
   ```

   Defaults: `TSUMUGI_BIN=/usr/local/bin/tsumugi`, `TSUMUGI_ROOT=$PWD`, and
   `TSUMUGI_DB=$XDG_DATA_HOME/tsumugi/todo.db` (`~/.local/share/tsumugi/todo.db`).
   If your OpenCode config cannot set environment variables, edit the three
   `const`s at the top of `tui.tsx` instead. On the machine this example came
   from they are `/home/hirokikogarumai/.local/bin/tsumugi` and
   `/mnt/c/Users/hiroki.kogarumai/Oblivion_Android`.

3. Register the plugin in `cli.json`. TUI-only plugins belong in `cli.json`
   (`opencode.json(c)` is for server plugins), so this is the one file to edit:

   ```jsonc
   // cli.json
   { "plugins": [{ "package": "./plugins/tsumugi-sidebar", "options": { "pollMs": 5000 } }] }
   ```

   Do not also list it under `tui.json` `plugin`: that is redundant, and a
   client reconciles plugins twice, so the setup runs twice per client either
   way (see the log note under Behaviour).

## Behaviour

- Polls `list --format json --with-source-ref --max-title 60` every 5s (15s after
  an error). The `--etag` round-trip makes an unchanged poll a no-op.
- The row label is the server's `display_id` (`#018`); the plugin does not pad
  ids itself.
- Click a `□` row: reads `show`, then `start_task --expected-version` (select).
- Click a `■` row: reads `show`, then `unarchive_task --expected-version`
  (deselect, back to `todo`).
- Long press (500 ms or more): reads `show`, then `complete_task
  --expected-version` (done). The held row shows `▣`.
- `VERSION_CONFLICT` (another session wrote first): shows `更新が競合しました`
  and refetches immediately. `NOT_READY`: shows the first `why` code (e.g.
  `BLOCKED_BY`) and never forces. A running row is dimmed and a double click is
  ignored.
- Failures are surfaced, never swallowed. Runtime transitions are appended to
  `$TMPDIR/opencode/plugin_tsumugi_sidebar.log`.
- A client reconciles plugins twice per start (a `cli`-scope pass, then the full
  set), so `setup` runs twice per client and the log shows two `setup` lines.
  That is OpenCode's behaviour, not a duplicate registration; measured with a
  fresh client, registering in `cli.json` only, in `tui.json` only, or in both
  all yield the same two `setup` lines. The first instance is torn down before
  the second (`cleanup` then `setup`), so only one sidebar is drawn — no guard
  is needed in the plugin.

---

# tsumugi サイドバー（OpenCode 用）

`tsumugi list` を `sidebar.content` に表示し、**クリックで選択／解除、長押しで完了**する
**外部** TUI プラグインです。tsumugi 本体の機能ではなく、OpenCode の設定へ自分で
コピーして使う別プラグインです（tsumugi は MCP サーバー＋CLI のまま）。

データ源は CLI のみ（`list` / `show` / `start_task` / `unarchive_task` / `complete_task`）。MCP は叩きません。

## ファイル

| ファイル | 用途 |
| --- | --- |
| `tui.tsx` | プラグイン本体。実機でホットリロード `ok` まで確認済みの実物。 |
| `cli.json` | `~/.config/opencode/cli.json` への登録例。 |

## 導入

1. プラグインを配置する:

   ```bash
   mkdir -p ~/.config/opencode/plugins/tsumugi-sidebar
   cp tui.tsx ~/.config/opencode/plugins/tsumugi-sidebar/tui.tsx
   ```

2. 自分の環境へ向ける。プラグインは3つの環境変数を読む（既定は一般的なパス）ので、
   ファイルを編集せずこれらを設定する:

   ```bash
   export TSUMUGI_BIN="$HOME/.local/bin/tsumugi"           # CLI バイナリ
   export TSUMUGI_ROOT="/path/to/your/project"             # 表示するプロジェクト
   export TSUMUGI_DB="$HOME/.local/share/tsumugi/todo.db"  # 任意
   ```

   既定: `TSUMUGI_BIN=/usr/local/bin/tsumugi`、`TSUMUGI_ROOT=$PWD`、
   `TSUMUGI_DB=$XDG_DATA_HOME/tsumugi/todo.db`（`~/.local/share/tsumugi/todo.db`）。
   OpenCode の設定で環境変数を渡せない場合は `tui.tsx` 先頭の3つの `const` を直接編集する。
   この例を採取した環境では `/home/hirokikogarumai/.local/bin/tsumugi` と
   `/mnt/c/Users/hiroki.kogarumai/Oblivion_Android`。

3. `cli.json` に登録する。TUI-only プラグインは `cli.json`（`opencode.json(c)` は
   サーバープラグイン用）なので、編集するのはこの1ファイル:

   ```jsonc
   // cli.json
   { "plugins": [{ "package": "./plugins/tsumugi-sidebar", "options": { "pollMs": 5000 } }] }
   ```

   `tui.json` の `plugin` にも併記しないこと。冗長であり、クライアントはプラグインを
   2回照合するため、どちらにせよ setup はクライアントごとに2回走る（挙動のログの注記を参照）。

## 挙動

- `list --format json --with-source-ref --max-title 60` を5秒ごとに取得（エラー後は15秒）。
  `--etag` の往復で、変化のないポーリングは再描画しません。
- 行ラベルはサーバーの `display_id`（`#018`）。プラグイン側ではゼロ埋めしません。
- `□` 行クリック: `show` で version を読み、`start_task --expected-version`（選択）。
- `■` 行クリック: `show` で version を読み、`unarchive_task --expected-version`（解除 → todo）。
- 長押し（500ms 以上）: `show` で version を読み、`complete_task --expected-version`（完了）。
  押下中は `▣`。
- `VERSION_CONFLICT`（他セッションが先に書いた）: `更新が競合しました` を表示し即再取得。
  `NOT_READY`: `why` の先頭コード（例 `BLOCKED_BY`）を表示し、**force はしない**。
  実行中の行は淡色、二度押しは無視。
- 失敗は握りつぶしません。実行時の遷移は `$TMPDIR/opencode/plugin_tsumugi_sidebar.log` に残ります。
- クライアントは起動時にプラグインを2回照合する（`cli` スコープのパス→全体のパス）ため、
  `setup` はクライアントごとに2回走り、ログには `setup` が2行出ます。これは OpenCode の
  挙動で、登録の重複ではありません（新しいクライアントで実測: `cli.json` のみ／`tui.json`
  のみ／両方、いずれも `setup` は2行）。2回目の前に1回目は破棄される（`cleanup`→`setup`）
  ため、描画されるサイドバーは1本です（プラグイン側のガードは不要）。
