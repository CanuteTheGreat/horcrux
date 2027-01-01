#!/usr/bin/env python3
"""vm-push-gate.py: a push that only touches workflow files must not start the VM tests (PM 2026-12-31: landing "only retention-days lines in all workflow
files" started every VM workflow on main, about 20 jobs).

usage: vm-push-gate.py --workflow .forgejo/workflows/X.yml          (writes run=true|false and why=... to $GITHUB_OUTPUT, prints the same)
Rules (anything not named here RUNS; every error runs, nothing is ever dropped by a failure of this script):
  not a push, no before/after in the event, a new branch (before = 000...), a commit that is not in the checkout   run
  a changed file (anywhere) that matches this workflow's push `paths`, other than its own file                       run (`*` also matches `/` here: the match is wider than
                                                                                                                      the trigger's, so it can only run too much, never too little)
  THIS workflow's file changed, and not only in what is no input: `retention-days`, `name:` lines (workflow, job, step), comments, blank lines,
  and the gate wiring itself (the `gate` job, `needs: gate`, the `needs.gate.outputs.run` condition)                 run
  otherwise                                                                                                          skip: run=false
The comparison is textual on purpose (no YAML library on the runner): a changed run line, matrix entry, trigger, runs-on, env or `if` is a changed line."""
import fnmatch
import json
import os
import re
import subprocess
import sys

ZERO = "0" * 40


GATE_COND = "!cancelled() && needs.gate.outputs.run != 'false'"


def strip_gate(text):
    """the gate wiring is no input: it decides whether the test runs, not what it runs. Removes the `gate:` job, `needs: gate`, the gate-only `if:` and the gate prefix of a
    wrapped `if: >-` (with its closing parenthesis)"""
    lines, out, i = text.splitlines(), [], 0
    while i < len(lines):
        ln = lines[i]
        if ln == "  gate:":
            i += 1
            while i < len(lines) and not re.match(r"^  \S", lines[i]):
                i += 1
            continue
        if re.match(r"^    needs:\s*gate\s*$", ln) or ln.strip() == "if: ${{ " + GATE_COND + " }}":
            i += 1
            continue
        if re.match(r"^    if:\s*>-?\s*$", ln) and i + 1 < len(lines) and lines[i + 1].strip().startswith(GATE_COND + " && ("):
            out.append(ln)
            j = i + 1
            while j < len(lines) and lines[j].startswith("      ") and lines[j].strip():
                j += 1
            body = lines[i + 1:j]
            body[0] = body[0].replace(GATE_COND + " && (", "", 1)
            body[-1] = body[-1][:-1] if body[-1].endswith(")") else body[-1]
            out.extend(body)
            i = j
            continue
        out.append(ln)
        i += 1
    return "\n".join(out)


def normalize(text):
    out = []
    for line in strip_gate(text).splitlines():
        s = line.strip()
        if not s or s.startswith("#"):
            continue
        if re.match(r"retention-days\s*:", s):
            continue
        m = re.match(r"^(\s*)- name:\s.*$", line)
        if m:
            out.append(m.group(1) + "-")           # the list marker stays: a step without its name is the same step
            continue
        if re.match(r"^\s*name:\s", line):
            continue
        out.append(line.rstrip())
    return "\n".join(out)


def push_paths(text):
    """the list items under `on: push: paths:` (textual)"""
    lines = text.splitlines()
    res, in_push, in_paths, pind = [], False, False, 0
    for ln in lines:
        if ln.strip().startswith("#"):
            continue
        if re.match(r"^  push:\s*$", ln):
            in_push, in_paths = True, False
            continue
        if in_push and re.match(r"^  \S", ln):
            in_push = in_paths = False
        if in_push and re.match(r"^    paths:\s*$", ln):
            in_paths = True
            continue
        if in_paths:
            m = re.match(r"^\s+-\s+['\"]?(.*?)['\"]?\s*(#.*)?$", ln)
            if m and ln.startswith("      "):
                res.append(m.group(1))
            elif ln.strip() and not ln.strip().startswith("#"):
                in_paths = False
    return res


def matches(f, pats):
    for p in pats:
        if p.startswith("!"):
            continue
        if fnmatch.fnmatchcase(f, p.replace("**", "*")) or (p.endswith("/**") and f.startswith(p[:-2])):
            return True
    return False


def git(*a):
    return subprocess.run(["git", *a], capture_output=True, text=True, timeout=120)


def decide(workflow, env=None, show=None):
    env = os.environ if env is None else env
    if env.get("GITHUB_EVENT_NAME") != "push":
        return True, "not a push"
    try:
        ev = json.load(open(env["GITHUB_EVENT_PATH"]))
        before, after = ev["before"], ev["after"]
    except Exception as e:
        return True, f"no before/after in the event ({e.__class__.__name__})"
    if not before or before == ZERO or not after or after == ZERO:
        return True, "a new branch or a deleted one"
    d = git("diff", "--name-only", before, after)
    if d.returncode != 0:
        return True, "the previous commit is not in the checkout"
    changed = [f for f in d.stdout.split("\n") if f]
    if not changed:
        return True, "no changed files seen"
    new_text = open(workflow).read()
    pats = push_paths(new_text)
    if not pats:
        return True, "cannot read this workflow's push paths"
    named = [f for f in changed if f != workflow and matches(f, pats)]
    if named:
        return True, "a changed file matches this workflow's paths: " + ", ".join(named[:3])
    if workflow in changed:
        old = (show or (lambda rev, path: git("show", f"{rev}:{path}").stdout if git("cat-file", "-e", f"{rev}:{path}").returncode == 0 else None))(before, workflow)
        if old is None:
            return True, "this workflow file is new"
        if normalize(old) != normalize(new_text):
            return True, "this workflow file changed in more than retention, names and comments (run lines, matrix, triggers, env, if)"
        return False, f"only workflow files changed, and this one only in retention-days, names or comments ({len(changed)} workflow file(s) in the push)"
    return False, f"none of the {len(changed)} changed file(s) matches this workflow's paths, and its own file is unchanged"


def main():
    wf = sys.argv[sys.argv.index("--workflow") + 1] if "--workflow" in sys.argv else ""
    try:
        run, why = decide(wf)
    except Exception as e:                       # never drop a run because of an error here
        run, why = True, f"gate error, failing open: {e!r}"
    line = f"run={'true' if run else 'false'}\nwhy={why}"
    print(line)
    if os.environ.get("GITHUB_OUTPUT"):
        open(os.environ["GITHUB_OUTPUT"], "a").write(line + "\n")


if __name__ == "__main__":
    main()
