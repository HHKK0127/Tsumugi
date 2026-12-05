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

