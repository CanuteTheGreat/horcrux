#!/usr/bin/env python3
"""The alarm for the agents (never the owner): an installed system must be able to get what main has, as a package.

  ci/payload-alarm.py [--limit-h 36] [--product horcrux|patronus ...] [--json]

Exit 1 (the scheduled workflow payload-alarm.yml turns red, which the CI red tracker hands to the agents) when, for a product:
  1. BEHIND: the newest published package is more than --limit-h (36) hours behind main with relevant changes: the oldest commit on main that
     touches what the package ships (the product's path list) and is newer than the published package is older than the limit;
  2. MISSING: a package that main needs in a test (an overlay package named by tools/vmtest, a workflow or a ci script, whose newest ebuild on main
     is older than --grace-h (3) hours) is not in the published overlay.
Products: horcrux (horcrux-bin: payload versions, ci/payload-paths.txt, horcrux-overlay) and patronus (net-firewall/patronus: its payload
versions record `# payload-src: <sha>`, its path list is read from Patronus' own ci/payload-publish.sh, patronus-overlay).
Anything unreachable is an ERROR line and red too: an alarm that cannot look must not stay green.
"""
import argparse
import calendar
import json
import os
import re
import subprocess
import sys
import tempfile
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
FORGEJO = "https://git.canutethegreat.com/CanuteTheGreat"
GITHUB = "https://github.com/CanuteTheGreat"
STAMP = re.compile(r"-([0-9][0-9.]*)_(?:pre|p)(\d{12})(?:-r\d+)?\.ebuild$")


def sh(*cmd, cwd=None, check=True):
    r = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True)
    if check and r.returncode != 0:
        raise RuntimeError("%s: %s" % (" ".join(cmd[:4]), (r.stderr or r.stdout).strip()[-300:]))
    return r.stdout


def stamp_epoch(stamp):
    return calendar.timegm(time.strptime(stamp, "%Y%m%d%H%M"))


def behind(baseline_epoch, commits, now, limit_h):
    """commits = [(epoch, sha)] on main that touch the product. Returns (is_red, oldest_unpublished_age_h, sha) for the oldest one newer than the baseline."""
    newer = sorted(c for c in commits if c[0] > baseline_epoch)
    if not newer:
        return False, 0.0, None
    age = (now - newer[0][0]) / 3600.0
    return age > limit_h, age, newer[0][1]


def overlay_tree(url, work):
    d = os.path.join(work, re.sub(r"\W", "_", url))
    sh("git", "init", "-q", d)
    sh("git", "fetch", "-q", "--depth", "1", url, "main", cwd=d)
    return d


def overlay_files(d):
    return sh("git", "ls-tree", "-r", "--name-only", "FETCH_HEAD", cwd=d).split("\n")


def newest_stamp(files, pkg):
    best = None
    for f in files:
        if f.startswith(pkg + "/") and STAMP.search(f):
            m = STAMP.search(f)
            if best is None or m.group(2) > best[1]:
                best = (f, m.group(2))
    return best


def clone_main(name, work, since_epoch):
    """main since two days before the baseline (shallow: seconds, not the whole history); the oldest commit it holds is only a boundary, never counted"""
    d = os.path.join(work, name)
    sh("git", "clone", "-q", "--no-checkout", "--single-branch", "--no-tags", "--shallow-since=@%d" % (since_epoch - 2 * 86400), "%s/%s.git" % (FORGEJO, name), d)
    return d


def product_specs_horcrux(repo):
    return [l.strip() for l in open(os.path.join(ROOT, "ci/payload-paths.txt")) if l.strip() and not l.lstrip().startswith("#")]


def product_specs_patronus(repo):
    txt = sh("git", "show", "origin/main:ci/payload-publish.sh", cwd=repo)
    m = re.search(r"^PRODUCT_PATHS=\(([^)]*)\)", txt, re.M)
    if not m:
        raise RuntimeError("no PRODUCT_PATHS in Patronus' ci/payload-publish.sh")
    return m.group(1).split()


def commits_touching(repo, specs, since_epoch):
    out = sh("git", "log", "origin/main", "--format=%ct %H", "--since=@%d" % since_epoch, "--", *specs, cwd=repo)
    return [(int(a), b) for a, b in (l.split() for l in out.splitlines() if l.strip())]


def check_horcrux(work, limit_h, grace_h, now):
    red, notes = [], []
    ov = overlay_tree(GITHUB + "/horcrux-overlay.git", work)
    files = overlay_files(ov)
    best = newest_stamp(files, "app-emulation/horcrux-bin")
    if not best:
        return ["horcrux: the published overlay has no horcrux-bin at all"], notes
    base_epoch = stamp_epoch(best[1])
    repo = clone_main("horcrux", work, base_epoch)
    specs = product_specs_horcrux(repo)
    cs = commits_touching(repo, specs, base_epoch)
    is_red, age, sha = behind(base_epoch, cs, now, limit_h)
    notes.append("horcrux: published horcrux-bin %s (stamp %s); %d relevant commit(s) on main since; oldest %.1f h old" % (os.path.basename(best[0])[len("horcrux-bin-"):-7], best[1], len([c for c in cs if c[0] > base_epoch]), age))
    if is_red:
        red.append("horcrux: BEHIND: the newest published horcrux-bin (%s) is %.1f h behind main (limit %d h): %s changed what the package ships and is not in it (payload-daily.yml should have published; see its last runs)" % (best[1], age, limit_h, sha[:10]))
    # MISSING: overlay packages that tests of main name (git grep over the few test directories; nothing else is checked out)
    out = sh("git", "grep", "-h", "-o", "-E", r"(sys-apps|app-emulation|app-containers|acct-user|acct-group|net-misc|app-admin)/[A-Za-z0-9_+-]*horcrux[A-Za-z0-9_+-]*",
             "origin/main", "--", "tools/vmtest", ".forgejo/workflows", "ci", cwd=repo, check=False)
    need = sorted(set(out.split()))
    overlay = set(files)
    checked = 0
    for pkg in need:
        names = sh("git", "ls-tree", "--name-only", "origin/main", "gentoo/%s/" % pkg, cwd=repo, check=False).split()
        pn = os.path.basename(pkg)
        vers = [os.path.basename(n)[len(pn) + 1:-7] for n in names if os.path.basename(n).startswith(pn + "-") and n.endswith(".ebuild")]
        vers = [v for v in vers if re.match(r"^\d", v)]
        if not vers:
            continue
        checked += 1
        try:   # the repository's own version ordering (ci/relkit.py); the newest one is never an alias
            newest_v = sh("python3", "-I", os.path.join(ROOT, "ci/relkit.py"), "order", *vers).split()[-1]
        except RuntimeError:
            newest_v = sorted(vers)[-1]
        newest = "%s-%s.ebuild" % (pn, newest_v)
        if "%s/%s" % (pkg, newest) in overlay:
            continue
        t = sh("git", "log", "-1", "--format=%ct", "origin/main", "--", "gentoo/%s/%s" % (pkg, newest), cwd=repo).strip()
        age = (now - int(t)) / 3600.0 if t else 0
        if age > grace_h:
            red.append("horcrux: MISSING: tests of main name %s and main has %s since %.1f h, but horcrux-overlay on GitHub does not carry it" % (pkg, newest, age))
    notes.append("horcrux: %d overlay package(s) named by the tests of main checked against horcrux-overlay" % checked)
    return red, notes


def check_patronus(work, limit_h, grace_h, now):
    red, notes = [], []
    ov = overlay_tree(GITHUB + "/patronus-overlay.git", work)
    files = overlay_files(ov)
    best = newest_stamp(files, "net-firewall/patronus")
    if not best:
        return ["patronus: the published overlay has no net-firewall/patronus payload version"], notes
    src = sh("git", "show", "FETCH_HEAD:" + best[0], cwd=ov)
    m = re.search(r"^# payload-src: ([0-9a-f]{40})", src, re.M)
    if not m:
        return ["patronus: %s records no `# payload-src:` commit" % best[0]], notes
    probe = os.path.join(work, "patronus-probe")
    sh("git", "clone", "-q", "--no-checkout", "--filter=blob:none", "--depth", "400", "%s/patronus.git" % FORGEJO, probe)
    try:
        base_epoch = int(sh("git", "log", "-1", "--format=%ct", m.group(1), cwd=probe).strip())
    except RuntimeError:
        return ["patronus: payload source %s is not among the newest 400 commits of Patronus' main" % m.group(1)[:10]], notes
    repo = clone_main("patronus", work, base_epoch)
    specs = product_specs_patronus(repo)
    cs = commits_touching(repo, specs, base_epoch)
    is_red, age, sha = behind(base_epoch, cs, now, limit_h)
    notes.append("patronus: published %s (source %s); %d relevant commit(s) since; oldest %.1f h old" % (os.path.basename(best[0]), m.group(1)[:10], len([c for c in cs if c[0] > base_epoch]), age))
    if is_red:
        red.append("patronus: BEHIND: the newest published net-firewall/patronus (source %s) is %.1f h behind main (limit %d h): %s changed what it ships and is not in it (payload-nightly.yml)" % (m.group(1)[:10], age, limit_h, sha[:10]))
    return red, notes


PRODUCTS = {"horcrux": check_horcrux, "patronus": check_patronus}


def main(argv):
    ap = argparse.ArgumentParser()
    ap.add_argument("--limit-h", type=float, default=36)
    ap.add_argument("--grace-h", type=float, default=3)
    ap.add_argument("--product", action="append", choices=sorted(PRODUCTS))
    ap.add_argument("--json", action="store_true")
    a = ap.parse_args(argv)
    now = time.time()
    red, notes = [], []
    with tempfile.TemporaryDirectory(prefix="payload-alarm.") as work:
        for p in a.product or sorted(PRODUCTS):
            try:
                r, n = PRODUCTS[p](work, a.limit_h, a.grace_h, now)
            except Exception as e:   # an alarm that cannot look is red
                r, n = ["%s: ERROR: could not look: %s" % (p, e)], []
            red += r
            notes += n
    for n in notes:
        print("ok   " if not any(n.split(":")[0] == r.split(":")[0] for r in red) else "info ", n)
    for r in red:
        print("RED  ", r)
    if a.json:
        print(json.dumps({"red": red, "notes": notes}))
    return 1 if red else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
