# Agent notes — tsumugi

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
