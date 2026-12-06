# Warp で tsumugi を使う

> **未検証**: このページは Warp のドキュメントに基づく設定例です。手元に Warp が
> 無いため、実機での読み込みは未確認です。Warp を導入したら、下の「検証と切り分け」
> の4項目を実施し、`~/.agents/.mcp.json` が実際に読まれるか（oz CLI 側の経路と
> 同じか）を確認してください。`args` の `serve` は実サブコマンド名（`tsumugi --help`
> で確認済み）です。

Warp の MCP 対応（[Warp Docs — MCP](https://docs.warp.dev/agents/capabilities/mcp/)、
[MCP servers for cloud agents](https://docs.warp.dev/platform/mcp/)）に tsumugi を
stdio サーバーとして登録する手順。**サーバー側の変更は不要**（stdio の JSON-RPC）。
ツール本数は 31 のまま。

サーバー名（接頭辞）は **`tsumugi`** に固定する。Warp はサーバー名をそのままツール
名の接頭辞にするため、旧名 `todo` で登録すると後で二度手間になる。

## 1. 配置先

**既定はグローバル配置**: `~/.agents/.mcp.json`（`mcpServers` キー）。

Warp のプロジェクトスコープ設定 `<repo>/.warp/.mcp.json` は**リポジトリルートで
起動**する。tsumugi リポジトリでこれを置くと cwd がリポジトリになり開発用 DB を
掴むため、既定では使わない。「リポジトリの DB で試したい」場合だけの選択肢。

- 第一候補: `~/.agents/.mcp.json`
- 代替: Warp Drive の MCP Servers 設定（GUI）

## 2. 実行形態

Warp が WSL 内で動いているか、Windows 側で動いているかで `command` が変わる。
`command` は**裸名ではなく絶対パス**を使う（Warp 起動環境の `PATH` に依存させない）。
Warp 側で `tsumugi` の起動サブコマンドは `serve`。

### 2-1 WSL 内の Warp

`command` は tsumugi の絶対パス、`args` は `["serve"]`。

```json
{
  "mcpServers": {
    "tsumugi": {
      "command": "/home/<user>/.local/bin/tsumugi",
      "args": ["serve"],
      "env": {
        "TSUMUGI_DB": "/home/<user>/.local/share/tsumugi/todo.db"
      }
    }
  }
}
```

### 2-2 Windows 側の Warp

`command` は `wsl.exe`、`args` は `["-e", "<WSL 内の絶対パス>", "serve"]`。
`env` は WSL 側のパスで指定する。

```json
{
  "mcpServers": {
    "tsumugi": {
      "command": "wsl.exe",
      "args": ["-e", "/home/<user>/.local/bin/tsumugi", "serve"],
      "env": {
        "TSUMUGI_DB": "/home/<user>/.local/share/tsumugi/todo.db"
      }
    }
  }
}
```

`env` が WSL に伝わらない環境では、`env` を起動コマンドに明示する（`WSLENV` に
依存しない形）:

```json
{
  "mcpServers": {
    "tsumugi": {
      "command": "wsl.exe",
      "args": [
        "-e", "env",
        "TSUMUGI_DB=/home/<user>/.local/share/tsumugi/todo.db",
        "/home/<user>/.local/bin/tsumugi", "serve"
      ]
    }
  }
}
```

`<user>` は自分のユーザー名に置き換える。

## 3. 制約

1. **クラウドエージェントでは動かない**。`oz agent run-cloud` の `--mcp` は Warp
   Drive に共有されたサーバーを `warp_id` で参照し、実体はリモートで走る。ローカル
   バイナリ＋ローカル SQLite は届かない。**ローカルエージェント専用**。
2. **31 ツールは多い**。Warp はツール呼び出しのたびに承認を求める。まず読み取り系
   （`ready` / `list_tasks` / `get_active_tasks` / `stats`）を許可し、書き込み系は
   都度承認する運用を推奨する。
3. **ツール絞り込みは未実装**。`TSUMUGI_TOOLS` のような許可リストは無い。将来対応
   （B9 以降、ツール本数は不変）は `docs/backlog.md` に起票済み。

## 4. 検証と切り分け

1. 設定を配置し、Warp の**新規**エージェントでツール一覧に `tsumugi` 接頭辞の
   31 本が出る。
2. `ready` が返る。
3. `add_task` が通る。
4. リポジトリを cwd にしたセッションでも実 DB を掴む（開発用 DB にならない）。
   `TSUMUGI_DB` を絶対パスで与えているため、cwd に依存しない。

うまくいかないとき:

- `tool not found` → 名前解決。サーバー名が `tsumugi` か、旧キー `todo` の設定が
  残っていないかを確認する。
- タイムアウト／起動しない → パスか env。`command` の絶対パスが存在するか、
  `TSUMUGI_DB` が WSL 側の絶対パスか（Windows パスになっていないか）を確認する。
  手元で `TSUMUGI_DB=... /home/<user>/.local/bin/tsumugi serve` が起動するかも見る。

## 参考

- [Warp Docs — MCP](https://docs.warp.dev/agents/capabilities/mcp/)
- [MCP servers for cloud agents](https://docs.warp.dev/platform/mcp/)
