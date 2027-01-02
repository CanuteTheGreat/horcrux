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


STAMP = re.compile(r"^\d{4}-\d\d-\d\dT[\d:.]+Z ?")


def passed(log):
    # FFmpeg stderr can share the end of a libtest line. The runner also
    # masks "admin" inside identifiers. Match the full name before the status.
    # A program that a test runs may print between "test NAME ..." and the
    # "ok" (run 76720: mount), which then stands alone on a later line of the
    # same test: before the next test or the summary of the binary.
    names = []
    starts = list(re.finditer(r"\btest (\S+) \.\.\.(?= |$)", log, re.M))
    for i, m in enumerate(starts):
        end = starts[i + 1].start() if i + 1 < len(starts) else len(log)
        rest = log[m.end():end].split("test result:", 1)[0]
        lines = rest.split("\n")
        alone = [STAMP.sub("", line).strip() for line in lines[1:]]
        done = next((x for x in alone if x in ("ok", "FAILED")), None)
        if lines[0].startswith(" ok") or (
                not re.match(r" (FAILED|ignored)", lines[0]) and done == "ok"):
            names.append(m.group(1).replace("***", "admin"))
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
