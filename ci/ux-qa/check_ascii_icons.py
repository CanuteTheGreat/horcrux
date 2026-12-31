#!/usr/bin/env python3
"""Fail when the UI uses ASCII "[OK]" / "[X]" text markers as status icons (owner-findings class: placeholder glyphs)."""
import pathlib
import re
import sys

PAT = re.compile(r"\[(OK|X|WARN|FAIL)\]")


def scan(root):
    hits = []
    for p in sorted(pathlib.Path(root).rglob("*.rs")):
        for n, line in enumerate(p.read_text(errors="replace").splitlines(), 1):
            if PAT.search(line):
                hits.append(f"{p}:{n}: {line.strip()[:100]}")
    return hits


if __name__ == "__main__":
    # the web UI is four crates (docs/design/ui-crate-split.md): scan them all
    roots = sys.argv[1:] or ["horcrux-api/horcrux-ui/src", "horcrux-api/horcrux-ui/crates"]
    hits = [h for r in roots for h in scan(r)]
    print("\n".join(hits) or "ok: no ASCII status markers")
    sys.exit(1 if hits else 0)
