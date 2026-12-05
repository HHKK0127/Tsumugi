---
name: Bug report
about: Something is broken or behaves unexpectedly
title: ""
labels: bug
---

<!--
Do NOT paste raw logs or terminal output that contains absolute paths —
they leak your username and directory layout. Use `tsumugi triage export`
instead (see below); it is the intended, self-contained report.
-->

## What happened

<!-- A clear description of the bug. -->

## Steps to reproduce

1.
2.

## `tsumugi triage export <sig>`

<!--
Run `tsumugi triage` to find the signature of the failure, then paste the
output of `tsumugi triage export <sig>` below. It contains the occurrences,
the reproduction command, and the `doctor` report.
-->

```text
<paste the output of `tsumugi triage export <sig>` here>
```

## Environment

- tsumugi version (`tsumugi --version`):
- OS:
- MCP client (OpenCode / Claude Desktop / …):
