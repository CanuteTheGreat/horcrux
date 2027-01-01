"""Lexical Rust guard. No type resolution, macro expansion, control-flow
analysis or calls through helpers. Nested async bodies have their own awaits.
This cannot follow callbacks, loop back-edges or indirect reads such as
Action.dispatch. For a proven safe exception, put a standalone comment
immediately above the read, e.g. // allow-async-read: owned by the app root
"""
import re
import sys
from pathlib import Path

TOKEN = re.compile(
    r'''//[^\n]*|/\*.*?\*/|r(\#*)".*?"\1|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])'|'''
    r'\basync\s+(?:move\s+)?(?:fn\s+\w+[^{;]*)?\{|[{}]|'
    r'\.\s*(?:await\b|(?:get_value|with_value|update_value|get_untracked|with_untracked)\s*\()',
    re.S,
)


def findings(source):
    depth = 0
    blocks = []
    lines = source.splitlines()
    for match in TOKEN.finditer(source):
        token = match[0]
        if token.startswith("async"):
            depth += 1
            blocks.append([depth, False])
        elif token == "{":
            depth += 1
        elif token == "}":
            if blocks and blocks[-1][0] == depth:
                blocks.pop()
            depth -= 1
        elif blocks and token.startswith("."):
            if token.endswith("await"):
                blocks[-1][1] = True
            elif blocks[-1][1]:
                line = source.count("\n", 0, match.start()) + 1
                if line < 2 or not re.fullmatch(r"\s*// allow-async-read: \S.*", lines[line - 2]):
                    yield line, lines[line - 1].strip()


if __name__ == "__main__":
    failed = False
    for root in ("src", "crates"):
        for path in sorted((Path("horcrux-api/horcrux-ui") / root).rglob("*.rs")):
            for number, code in findings(path.read_text()):
                print(f"{path}:{number}: use try_ after await: {code}")
                failed = True
    sys.exit(failed)
