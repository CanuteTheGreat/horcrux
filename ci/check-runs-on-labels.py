#!/usr/bin/env python3
"""Every `runs-on:` label of every workflow must be a label some runner carries (ci/runner-labels.txt).

Why (2026-12-28): a new workflow with `runs-on: ubuntu-latest` (a label no runner has) sat `waiting` for hours and blocked a finished
landing. Forgejo gives no error for it: the job just never starts. This lint turns it into a red Check job on the branch push.
ci/runner-labels.txt is the list of labels that exist (one per line, `#` comments, a trailing `# gated` comment marks a runner that is
often offline but real). It is GENERATED from the instance runner list:  FORGEJO_TOKEN=... ci/check-runs-on-labels.py --refresh
(admin API /admin/actions/runners; keeps the gated entries). Adding a label = register the runner first, then refresh in the same branch.
A `${{ matrix.key }}` runs-on is resolved through every `key:` value in the same file; one that cannot be resolved is red.
Usage: ci/check-runs-on-labels.py [--refresh] [FILE...]   (default .forgejo/workflows/*.yml|yaml)"""
import glob, json, os, re, sys, urllib.request

ROOT = os.environ.get("RUNS_ON_ROOT") or os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
LIST = "ci/runner-labels.txt"


def known(root=ROOT):
    out = {}
    for ln in open(os.path.join(root, LIST)):
        s = ln.split("#", 1)[0].strip()
        if s:
            out[s] = "gated" in ln
    return out


def items(val):
    val = val.split(" #", 1)[0].strip()
    val = val.strip("[]")
    return [x.strip().strip("'\"") for x in val.split(",") if x.strip().strip("'\"")]


def key_values(text, key):
    vals, lines = [], text.splitlines()
    for ln in lines:  # flow mappings: - { group: a, lane: x }
        vals += [v.strip("'\"") for v in re.findall(r"[{,]\s*%s:\s*([^,}\s]+)" % re.escape(key), ln)]
    for i, ln in enumerate(lines):
        m = re.match(r"^(\s*)(?:- )?%s:\s*(.*)$" % re.escape(key), ln)
        if not m:
            continue
        if m.group(2).split(" #", 1)[0].strip():
            vals += items(m.group(2))
        else:
            ind = len(m.group(1))
            for nxt in lines[i + 1:]:
                mm = re.match(r"^(\s*)- (.+)$", nxt)
                if not mm or len(mm.group(1)) < ind:
                    break
                vals += items(mm.group(2))
    return vals


def runs_on(text):
    """[(line number, [labels or '?expr'])]"""
    out, lines = [], text.splitlines()
    for i, ln in enumerate(lines):
        m = re.match(r"^\s*runs-on:\s*(.*)$", ln)
        if not m:
            continue
        v = m.group(1).split(" #", 1)[0].strip()
        labels = []
        if not v:
            for nxt in lines[i + 1:]:
                mm = re.match(r"^\s*- (.+)$", nxt)
                if not mm:
                    break
                labels += items(mm.group(1))
        elif "${{" in v:
            ex = re.search(r"\$\{\{\s*(.*?)\s*\}\}", v).group(1)
            mk = re.fullmatch(r"matrix\.([\w-]+)", ex)
            if mk:
                vals = key_values(text, mk.group(1))
                labels = vals or ["?" + ex]
            else:
                # a quoted string compared with == / != (github.event_name == 'schedule') is a test, not a label; the others are the choices
                labels = [m.group(2) for m in re.finditer(r"(==|!=)?\s*'([^']+)'", ex) if not m.group(1)] or ["?" + ex]
        else:
            labels = items(v)
        out.append((i + 1, labels))
    return out


def check(files, root=ROOT):
    kn, bad, n = known(root), [], 0
    for f in files:
        for ln, labels in runs_on(open(f).read()):
            for lb in labels:
                n += 1
                rel = os.path.relpath(f, root)
                if lb.startswith("?"):
                    bad.append("%s:%d: runs-on %s cannot be resolved to literal labels (use a literal label or a matrix key with literal values)" % (rel, ln, lb[1:]))
                elif lb not in kn:
                    bad.append("%s:%d: runs-on label %r is carried by no runner: the job would wait forever (labels that exist: %s)" % (rel, ln, lb, " ".join(sorted(kn))))
    return bad, n


def refresh(root=ROOT):
    tok = os.environ.get("FORGEJO_TOKEN")
    if not tok:
        for l in open(os.path.expanduser("~/.ctg/state/forgejo.env")):
            if l.startswith("FORGEJO_TOKEN="):
                tok = l.split("=", 1)[1].strip().strip('"')
    req = urllib.request.Request("https://git.canutethegreat.com/api/v1/admin/actions/runners?limit=500", headers={"Authorization": "token " + tok})
    d = json.load(urllib.request.urlopen(req, timeout=30))
    d = d.get("runners", d) if isinstance(d, dict) else d
    live = sorted({(l["name"] if isinstance(l, dict) else l) for r in d for l in r.get("labels", [])})
    old = known(root) if os.path.exists(os.path.join(root, LIST)) else {}
    gated = sorted(k for k, g in old.items() if g and k not in live)
    with open(os.path.join(root, LIST), "w") as fh:
        fh.write("# Labels some Forgejo runner carries. GENERATED: FORGEJO_TOKEN=... ci/check-runs-on-labels.py --refresh (instance runner list)\n"
                 "# ci/check-runs-on-labels.py fails a workflow whose runs-on label is not here (it would wait forever).\n")
        fh.write("".join(l + "\n" for l in live))
        fh.write("".join("%s  # gated: runner is often offline (owner machine / cloud lane), kept by hand\n" % l for l in gated))
    print("labels: %d live + %d gated" % (len(live), len(gated)))


def main(argv):
    if argv[:1] == ["--refresh"]:
        return refresh() or 0
    files = argv or sorted(f for p in ("*.yml", "*.yaml") for f in glob.glob(os.path.join(ROOT, ".forgejo/workflows", p)))
    bad, n = check(files)
    for b in bad:
        print("::error::" + b)
    print("runs-on labels: %d checked in %d workflow(s), %d problem(s)" % (n, len(files), len(bad)))
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
