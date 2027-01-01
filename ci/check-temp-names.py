#!/usr/bin/env python3
"""Refuse the old habit of making temporary names from the process id, the clock or the shared /tmp.

  std::process::id()   as_nanos()   subsec_nanos()   env::temp_dir()

In product code (crates/*/src, horcrux-*/src) these produced names that two requests could share (same
nanosecond, two threads of one process), that another local user could predict and plant a link at, and that
a "remove the old one first" then deleted although it was somebody else's. Use `horcrux_private_tmp`
(create_new + O_NOFOLLOW, 0600/0700, counter + random, in our own directory, write_atomic for replaces).

A use that is really about something else (a process id to compare with /proc, a clock reading for a metric)
stays, with a comment on the same line or one of the two lines above:

    // temp-name-ok: <why this is not a file or folder name>

The reason must be at least 12 characters. Test code (tests/ folders, tests.rs, *_tests.rs, #[cfg(test)] modules)
is not checked.

  ci/check-temp-names.py [--root DIR] [--list]      exit 1 when a use has no allow comment
  ci/check-temp-names.py --self-test
"""
import os
import re
import sys

PATTERN = re.compile(r"process::id\(\)|\bas_nanos\(\)|\bsubsec_nanos\(\)|\bas_micros\(\)|\btimestamp_nanos(_opt)?\(\)|\btimestamp_subsec_(micros|nanos)\(\)|\btemp_dir\(\)")
ALLOW = re.compile(r"temp-name-ok:[ \t]*(\S[^\n]{11,})")
SKIP_DIRS = {"target", "node_modules", ".git", "tests", "benches", "examples"}


def product_files(root):
    tops = []
    for top in ("crates", "."):
        base = os.path.join(root, top)
        if not os.path.isdir(base):
            continue
        for name in sorted(os.listdir(base)):
            if top == "." and not name.startswith("horcrux-"):
                continue
            src = os.path.join(base, name, "src")
            if os.path.isdir(src):
                tops.append(src)
    for src in tops:
        for d, dirs, files in os.walk(src):
            dirs[:] = [x for x in dirs if x not in SKIP_DIRS]
            for f in files:
                if f.endswith(".rs") and f != "tests.rs" and not f.endswith("_tests.rs") and not f.endswith("_test.rs"):
                    yield os.path.join(d, f)


def code_lines(text):
    """(number, line) of the lines outside #[cfg(test)] modules; a module ends at the closing brace of its indent."""
    lines = text.split("\n")
    i = 0
    while i < len(lines):
        m = re.match(r"(\s*)#\[cfg\(test\)\]\s*$", lines[i])
        if m:
            indent = m.group(1)
            j = i + 1
            # the item after the attribute: skip to its end
            if j < len(lines) and re.match(r"\s*(pub\s+)?mod\s+\w+\s*;", lines[j]):
                i = j + 1
                continue
            while j < len(lines) and not re.match(re.escape(indent) + r"\}", lines[j]):
                j += 1
            i = j + 1
            continue
        yield i + 1, lines[i]
        i += 1


def scan(text):
    """[(line number, line, reason-or-None)] for every use in non-test code."""
    lines = text.split("\n")
    bad = []
    for n, line in code_lines(text):
        code = line.split("//")[0]
        if not PATTERN.search(code):
            continue
        ctx = "\n".join(lines[max(0, n - 3): n])
        if not ALLOW.search(ctx):
            bad.append((n, line.strip()))
    return bad


def main(argv):
    if "--self-test" in argv:
        return self_test()
    root = "."
    if "--root" in argv:
        root = argv[argv.index("--root") + 1]
    hits = []
    for path in product_files(root):
        with open(path, encoding="utf-8", errors="replace") as fh:
            for n, line in scan(fh.read()):
                hits.append(f"{os.path.relpath(path, root)}:{n}: {line}")
    if hits:
        print(format_failure(hits), file=sys.stderr)
        return 1
    print("check-temp-names: ok")
    return 0


def format_failure(hits):
    """Explanation first, then EVERY hit as file:line as the very last lines (a CI log shows the tail)."""
    return (
        "check-temp-names: FAILED\n"
        "Make temporary files and folders with horcrux_private_tmp (unique, private, ours), or, if the use is not a\n"
        "name, add `// temp-name-ok: <reason, 12+ characters>` on the line or just above it. See ci/check-temp-names.py.\n"
        f"\n{len(hits)} use(s) of process::id()/as_nanos()/subsec_nanos()/timestamp_nanos()/temp_dir() in product code:\n"
        + "\n".join(hits)
    )


def self_test():
    assert scan("fn a() { let p = std::process::id(); }"), "bare use must fail"
    assert scan("let t = now.as_nanos();"), "as_nanos must fail"
    assert scan("let d = std::env::temp_dir();"), "temp_dir must fail"
    assert not scan("// temp-name-ok: pid compared with /proc entries\nlet p = std::process::id();")
    assert not scan("let p = std::process::id(); // temp-name-ok: only compared with /proc entries")
    assert scan("// temp-name-ok: x\nlet p = std::process::id();"), "a reason of 1 character is no reason"
    assert scan("// temp-name-ok:\nlet p = std::process::id();"), "an empty reason is no reason"
    assert scan("// temp-name-ok: this comment is far away\n\n\n\nlet p = std::process::id();"), "allow must be near"
    assert not scan("// mention process::id() in a comment\nfn a() {}"), "comments do not count"
    tm = "fn a() {}\n#[cfg(test)]\nmod tests {\n    fn t() { let p = std::process::id(); }\n}\n"
    assert not scan(tm), "test module is skipped"
    assert scan(tm + "fn b() { let p = std::process::id(); }\n"), "code after a test module is checked"
    out = format_failure(["a/b.rs:3: x", "c/d.rs:9: y"])
    assert out.splitlines()[-2:] == ["a/b.rs:3: x", "c/d.rs:9: y"], "hits must be the last lines"
    print("check-temp-names: self-test ok")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
