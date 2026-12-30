#!/usr/bin/env python3
"""A shell fake in a Rust test must not find its own directory, its own name or a state file through a program.

Run 70257 (2026-12-30): `echo "$(basename "$0") $*" >> "$(dirname "$0")/calls"` logged " link set ..." without the program name
when the basename could not be started; `[ "$*" = "$(cat fail)" ]` took "nothing to fail" the same way, and the test saw a wrong
answer instead of an error. ${0##*/}, ${0%/*} and `read` are shell builtins: they cannot be refused.

  ci/check-test-fakes.py             check every .rs file under crates/, horcrux-api/, horcrux-cli/
  ci/check-test-fakes.py --selftest
"""
import pathlib
import re
import sys

ROOTS = ("crates", "horcrux-api", "horcrux-cli")
# a command substitution (or backticks) around dirname, basename or cat of a named file, in a file that holds a shell script
BAD = re.compile(r'(?:\$\(|`)\s*(?:dirname|basename)\b|(?:\$\(|`)\s*cat\s+[^)\s<|]')
# the generated scripts of the product itself (not fakes) may use them; list the file and say why
ALLOWED = {}


def findings(text):
    if not re.search(r'#!/bin/(?:ba)?sh', text) and '"$0"' not in text:
        return []
    out = []
    for n, line in enumerate(text.splitlines(), 1):
        if BAD.search(line) and not line.lstrip().startswith("//"):
            out.append((n, line.strip()[:140]))
    return out


def selftest():
    bad = 'let s = "#!/bin/sh\\necho \\"$(basename \\"$0\\") $*\\" >> \\"$(dirname \\"$0\\")/calls\\"\\n";'
    good = 'let s = "#!/bin/sh\\nn=${0##*/}\\nd=${0%/*}\\necho \\"$n $*\\" >> \\"$d/calls\\"\\n";'
    cat = 'let s = r#"#!/bin/sh\n[ "$*" = "$(cat "$d/fail")" ]"#;'
    assert findings(bad), "basename/dirname not found"
    assert findings(cat), "cat of a file not found"
    assert not findings(good), "builtin form flagged"
    assert not findings('fn f() { let x = format!("$(dirname {})", p); }'), "a file without a shell script is not checked"
    print("check-test-fakes self-test ok")


def main():
    if "--selftest" in sys.argv:
        return selftest()
    bad = 0
    for root in ROOTS:
        for p in sorted(pathlib.Path(root).rglob("*.rs")):
            if "target" in p.parts or str(p) in ALLOWED:
                continue
            for n, line in findings(p.read_text(errors="replace")):
                print(f"{p}:{n}: shell fake runs a program to find its own directory/name/state: {line}")
                bad = 1
    if bad:
        print("use ${0##*/}, ${0%/*} and `read -r v < file` (builtins): a refused fork must not become an empty answer", file=sys.stderr)
        sys.exit(1)
    print("no shell fake depends on dirname/basename/cat")


main()
