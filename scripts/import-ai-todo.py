#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Import ai-todo tasks from a TODO.md into tsumugi over MCP.

ai-todo format (from ai_todo/core/file_ops.py):
  - task line:  ^\\s*-\\s*\\[([ xD])\\]\\s*\\*\\*#([0-9.]+)\\*\\*\\s*(.*)$
  - tags:       `#tag`  (backtick-wrapped, removed from the description)
  - notes:      lines whose stripped form starts with '>'
  - sections:   '## Tasks' / '## Archived Tasks' / '## Recently Completed'
  - other non-empty lines inside a task section are "interleaved content"

Import rules (stage 1):
  - only `[ ]` tasks under `## Tasks`
  - the title is split at the first sentence end (。 / newline / '. '), capped at
    120 chars (no ellipsis); the remainder is kept verbatim in the first note
  - the first note starts with `ai-todo:#<id>`; the original notes and the
    interleaved content follow
  - backtick tags are copied except numeric ones; priority is mapped from the
    【…高優先/低優先/中優先…】 marker

Run with --selftest for the parser tests (no network, no database).
"""
import argparse
import csv
import json
import re
import sqlite3
import subprocess
import sys

TASK_RE = re.compile(r"^\s*-\s*\[([ xD])\]\s*\*\*#([0-9.]+)\*\*\s*(.*)$")
TAG_RE = re.compile(r"`#([a-zA-Z0-9_-]+)`")
SECTION_RE = re.compile(r"^##\s+(.*)$")
SINGLE_SECTION_RE = re.compile(r"^#\s+Tasks\s*$")
# Sentence end: 。, a newline, or a '.' that ends a sentence (followed by
# space/end) -- not the '.' inside `com.example`.
SENTENCE_RE = re.compile(r"[。\n]|\.(?=\s|$)")

TITLE_MAX = 120
TITLE_FALLBACK = 30
MAP_FIELDS = ["ai_todo_id", "tsumugi_id", "orig_title_len", "split_title_len",
              "rest_len", "priority", "tags", "notes", "interleaved"]


def priority_of(title):
    if "高優先" in title:
        return "high"
    if "低優先" in title:
        return "low"
    return "medium"


def split_title(title):
    """Return (short_title, rest) for the migration title rule."""
    head, rest = title, ""
    m = SENTENCE_RE.search(title)
    if m:
        head = title[: m.end()]
        rest = title[m.end():]
    head = head.strip()
    rest = rest.lstrip("\n")
    if len(head) > TITLE_MAX:
        head = title[:TITLE_MAX].rstrip()
        rest = title[TITLE_MAX:].lstrip()
    if not any(ch.isalnum() for ch in head):
        head = title[:TITLE_FALLBACK].strip()
        rest = title[TITLE_FALLBACK:].lstrip()
    return head, rest


def parse(text):
    """Return a list of task dicts (id, section, checkbox, title, ...)."""
    tasks = []
    section = None
    current = None
    for raw in text.replace("\r\n", "\n").replace("\r", "\n").split("\n"):
        stripped = raw.strip()
        if SINGLE_SECTION_RE.match(raw):
            section = "Tasks"
            continue
        m = SECTION_RE.match(raw)
        if m:
            section = m.group(1).strip()
            current = None
            continue
        m = TASK_RE.match(raw)
        if m:
            checkbox, task_id, description = m.groups()
            tags = TAG_RE.findall(description)
            title = TAG_RE.sub("", description).strip()
            title = re.sub(r" \(([0-9]{4}-[0-9]{2}-[0-9]{2})\)$", "", title).strip()
            short, rest = split_title(title)
            current = {
                "id": task_id, "section": section, "checkbox": checkbox,
                "title": title, "short_title": short, "title_rest": rest,
                "priority": priority_of(title), "tags": tags,
                "notes": [], "interleaved": [],
            }
            tasks.append(current)
            continue
        if current is not None and stripped.startswith(">"):
            current["notes"].append(stripped[1:].strip())
            continue
        if current is not None and stripped and section in (
            "Tasks", "Archived Tasks", "Recently Completed"
        ):
            current["interleaved"].append(raw.rstrip())
            continue
    return tasks


def selftest():
    fixture = "\n".join([
        "# TODO", "", "## Tasks", "",
        "- [ ] **#239** first line `#alpha` `#239`",
        "  > note one", "  > note two",
        "- [x] **#238** 【作製・高優先】do the thing。second sentence here.",
        "  > a done note",
        "**interleaved** bold line", "",
        "- [ ] **#237** A very long lead sentence that keeps going and going and going and going and going and going and going and going without any stop",
        "", "## Archived Tasks", "",
        "- [x] **#100** archived one", "  > archived note",
    ])
    by_id = {t["id"]: t for t in parse(fixture)}
    assert set(by_id) == {"239", "238", "237", "100"}, by_id.keys()
    assert by_id["239"]["title"] == "first line", by_id["239"]["title"]
    assert by_id["239"]["tags"] == ["alpha", "239"], by_id["239"]["tags"]
    assert by_id["239"]["notes"] == ["note one", "note two"], by_id["239"]["notes"]
    assert by_id["238"]["interleaved"] == ["**interleaved** bold line"]
    assert by_id["239"]["section"] == "Tasks"
    assert by_id["100"]["section"] == "Archived Tasks"
    assert by_id["100"]["notes"] == ["archived note"]
    assert by_id["238"]["short_title"] == "【作製・高優先】do the thing。"
    assert by_id["238"]["title_rest"] == "second sentence here."
    assert by_id["238"]["priority"] == "high"
    assert by_id["239"]["title_rest"] == ""
    assert len(by_id["237"]["short_title"]) == TITLE_MAX
    assert by_id["237"]["title_rest"]
    print("selftest: ok")


class Mcp:
    def __init__(self, bin_path, db, root):
        self.p = subprocess.Popen(
            [bin_path, "--db", db, "--root", root, "serve"],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            text=True, encoding="utf-8", bufsize=1,
        )
        self.next_id = 1

    def _send(self, msg):
        self.p.stdin.write(json.dumps(msg) + "\n")
        self.p.stdin.flush()

    def _read(self, want_id):
        while True:
            line = self.p.stdout.readline()
            if not line:
                raise RuntimeError(f"server closed: {self.p.stderr.read()}")
            try:
                v = json.loads(line)
            except json.JSONDecodeError:
                continue
            if v.get("id") == want_id:
                return v

    def call(self, method, params):
        mid = self.next_id
        self.next_id += 1
        self._send({"jsonrpc": "2.0", "id": mid, "method": method, "params": params})
        return self._read(mid)

    def tool(self, name, args):
        v = self.call("tools/call", {"name": name, "arguments": args})
        if "error" in v:
            return None, json.dumps(v["error"], ensure_ascii=False)
        content = v.get("result", {}).get("content", [])
        text = content[0].get("text", "") if content else ""
        return (None if v.get("result", {}).get("isError", False) else text), text

    def initialize(self):
        self.call("initialize", {"protocolVersion": "2025-11-25", "capabilities": {},
                                 "clientInfo": {"name": "import-ai-todo", "version": "1"}})
        self._send({"jsonrpc": "2.0", "method": "notifications/initialized"})

    def close(self):
        try:
            self.p.stdin.close()
        except Exception:
            pass
        self.p.wait(timeout=30)


ID_RE = re.compile(r"# #([0-9.]+) ")
MARKER_RE = re.compile(r"ai-todo:#([0-9.]+)")


def existing_markers(db):
    """Return the set of ai-todo ids already imported (read from the notes)."""
    try:
        conn = sqlite3.connect(f"file:{db}?mode=ro", uri=True)
    except sqlite3.OperationalError:
        return set()
    try:
        rows = conn.execute("SELECT body FROM notes WHERE body LIKE 'ai-todo:#%'").fetchall()
    except sqlite3.OperationalError:
        return set()
    finally:
        conn.close()
    found = set()
    for (body,) in rows:
        m = MARKER_RE.search(body or "")
        if m:
            found.add(m.group(1))
    return found


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--selftest", action="store_true", help="run the parser tests and exit")
    ap.add_argument("--todo-md", help="path to the ai-todo TODO.md")
    ap.add_argument("--db", help="tsumugi database path (use a throwaway copy)")
    ap.add_argument("--root", help="tsumugi project root")
    ap.add_argument("--bin", default="tsumugi", help="tsumugi binary (default: tsumugi)")
    ap.add_argument("--map", help="write the id mapping CSV here")
    ap.add_argument("--parse-only", action="store_true", help="parse and print, do not import")
    ap.add_argument("--all", action="store_true", help="include [x] and archived tasks too")
    args = ap.parse_args()

    if args.selftest:
        selftest()
        return
    if not args.todo_md:
        ap.error("--todo-md is required (or use --selftest)")

    tasks = parse(open(args.todo_md, encoding="utf-8", errors="replace").read())
    if not args.all:
        tasks = [t for t in tasks if t["section"] == "Tasks" and t["checkbox"] == " "]

    if args.parse_only or not (args.db and args.root):
        for t in tasks:
            print(f"#{t['id']} prio={t['priority']} tags={t['tags']} "
                  f"title={len(t['short_title'])} rest={len(t['title_rest'])} notes={len(t['notes'])}")
        print(f"parsed {len(tasks)} task(s)", file=sys.stderr)
        return

    mcp = Mcp(args.bin, args.db, args.root)
    mcp.initialize()
    seen = existing_markers(args.db)
    rows = []
    errors = 0
    skipped = 0
    for t in tasks:
        if t["id"] in seen:
            print(f"  #{t['id']} already imported; skipping", file=sys.stderr)
            skipped += 1
            continue
        tags = [tag for tag in t["tags"] if not tag.isdigit()]
        first_note = f"ai-todo:#{t['id']}"
        if t["title_rest"]:
            first_note += "\n\n" + t["title_rest"]
        call = {"title": t["short_title"], "note": first_note, "priority": t["priority"]}
        if tags:
            call["tags"] = tags
        text, raw = mcp.tool("add_task", call)
        if text is None:
            print(f"!! add_task failed for #{t['id']}: {raw[:200]}", file=sys.stderr)
            errors += 1
            continue
        m = ID_RE.search(text)
        if not m:
            print(f"!! no new id for #{t['id']}: {text[:120]}", file=sys.stderr)
            errors += 1
            continue
        new_id = m.group(1)
        for note in t["notes"] + t["interleaved"]:
            mcp.tool("add_note", {"task_id": new_id, "note": note})
        rows.append({"ai_todo_id": t["id"], "tsumugi_id": new_id,
                     "orig_title_len": len(t["title"]), "split_title_len": len(t["short_title"]),
                     "rest_len": len(t["title_rest"]), "priority": t["priority"],
                     "tags": "|".join(tags), "notes": len(t["notes"]),
                     "interleaved": len(t["interleaved"])})
        print(f"  #{t['id']} -> #{new_id}")
    mcp.close()

    if args.map:
        with open(args.map, "w", newline="", encoding="utf-8") as fh:
            w = csv.DictWriter(fh, fieldnames=MAP_FIELDS)
            w.writeheader()
            w.writerows(rows)
        print(f"map -> {args.map}")
    print(f"imported {len(rows)} / {len(tasks)} (skipped={skipped}, errors={errors})")


if __name__ == "__main__":
    main()
