"""Reject new direct fetches in CI/build/test code. Use ci/fetch-verified.py,
or document an exception immediately above it with # download-allow: reason.
Compare command counts per path so moving a line does not require a waiver.
"""
from collections import Counter
from pathlib import Path
import re
import subprocess
import sys

FETCH = re.compile(r'(?<![\w./-])(?:curl|wget)\s+(?=[^#]*(?:https?://|\$| -[oO]|\s-[^ ]*[oO]))|\b(?:urlopen|urlretrieve|requests\.get|Invoke-WebRequest)\s*[( ]|^\s*ADD\s+https?://', re.I)
ALLOW = re.compile(r'^\s*#\s*download-allow:\s*(\w.*)$')


def git(*args):
    return subprocess.check_output(['git', *args])


def commands(source):
    lines = source.replace('\\\n', ' ').splitlines()
    for i, line in enumerate(lines):
        if line.lstrip().startswith('#') or not FETCH.search(line):
            continue
        reason = ALLOW.match(lines[i-1]) if i else None
        if reason and len(reason[1].strip()) >= 8:
            continue
        yield i + 1, line.strip()


def main(base):
    failed = False
    for raw in git('diff', '--name-only', '-z', '--diff-filter=ACMRT', base, '--').split(b'\0'):
        if not raw:
            continue
        path = Path(raw.decode())
        if path.is_symlink() or not path.is_file():
            continue
        if not (path.suffix in {'.sh', '.bash', '.py', '.yml', '.yaml', '.ps1', '.mk', '.dockerfile'} or
                path.name.startswith(('Dockerfile', 'Containerfile', 'Makefile')) or
                set(path.parts) & {'ci', 'tests', 'scripts', 'build'} and not path.suffix):
            continue
        old = subprocess.run(['git', 'show', f'{base}:{path}'], capture_output=True)
        known = Counter(line for _, line in commands(old.stdout.decode(errors='replace')))
        for number, line in commands(path.read_text(errors='replace')):
            known[line] -= 1
            if known[line] < 0:
                print(f'{path}:{number}: direct download. Use ci/fetch-verified.py or precede with # download-allow: reason')
                failed = True
    return int(failed)


if __name__ == '__main__':
    sys.exit(main(sys.argv[1]))
