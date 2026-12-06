#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Write the CHANGELOG section for the crate version to RELEASE_NOTES.md.

Used by .github/workflows/release.yml so a GitHub Release body is the matching
CHANGELOG section (Breaking first), never hand-copied.
"""
import re
import sys


def version_from_manifest(path="Cargo.toml"):
    text = open(path, encoding="utf-8").read()
    return re.search(r'^version\s*=\s*"([^"]+)"', text, re.M).group(1)


def main():
    version = sys.argv[1] if len(sys.argv) > 1 else version_from_manifest()
    text = open("CHANGELOG.md", encoding="utf-8").read()

    marker = f"## [{version}]"
    start = text.find(marker)
    if start == -1:
        sys.exit(f"error: {marker!r} not found in CHANGELOG.md")

    body = text[start:]
    end = body.find("\n## [", 1)
    if end != -1:
        body = body[:end]

    with open("RELEASE_NOTES.md", "w", encoding="utf-8") as fh:
        fh.write(body.rstrip() + "\n")
    print(f"wrote RELEASE_NOTES.md for {version} ({len(body)} bytes)")


if __name__ == "__main__":
    main()
