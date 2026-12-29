#!/usr/bin/env python3
"""Require every passing libtest execution from x86 run 65904 (6476fbcb).

The reference is one job and name per pass, including repeated feature runs.
For intentional renames, review the corresponding changes to test-names.txt.
"""
import collections
import json
import os
from pathlib import Path
import re
import subprocess
import sys

BASE = Path(__file__).with_name("test-names.txt")


def fetch(path):
    # Don't forward the job token to an artifact store on redirect.
    return subprocess.check_output([
        "curl", "-fsSL", "--max-time", "90", "--retry", "3",
        "-H", "Authorization: token " + os.environ["TOKEN"],
        os.environ["API"] + "/actions/" + path,
    ]).decode(errors="replace")


def passed(log):
    # FFmpeg stderr can share the end of a libtest line. The runner also
    # masks "admin" inside identifiers. Match the full name before the status.
    names = [name.replace("***", "admin") for name in
             re.findall(r"\btest (\S+) \.\.\. ok", log)]
    count = sum(map(int, re.findall(r"test result: ok\. (\d+) passed", log)))
    if len(names) != count:
        sys.exit(f"libtest output incomplete: {len(names)} names for {count} passes")
    return names


def main():
    jobs = json.loads(fetch(f"runs/{os.environ['GITHUB_RUN_ID']}/jobs?limit=100"))
    selected = {}
    for job in jobs:
        name = job["name"]
        if name.startswith("Unit tests ("):
            name = "unit"
        elif name.startswith("Test shard "):
            name = name.removeprefix("Test shard ")
        else:
            continue
        selected[name] = max(selected.get(name, 0), job["id"])
    if set(selected) != {"unit", "it", "s1", "s2", "s3", "s4", "x86"}:
        sys.exit(f"unexpected test jobs: {selected}")
    actual = collections.Counter()
    for name, job in selected.items():
        names = passed(fetch(f"jobs/{job}/logs"))
        print(name, len(names))
        actual.update(f"{name} {test}" for test in names)
    expected = collections.Counter(BASE.read_text().splitlines())
    if not expected:
        sys.exit("empty test reference")
    print(f"{expected.total()} reference executions, {actual.total()} passed")
    missing = expected - actual
    if missing:
        sys.exit("Missing passing executions:\n" + "\n".join(sorted(missing.elements())))


if __name__ == "__main__":
    main()
