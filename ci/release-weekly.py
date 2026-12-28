#!/usr/bin/env python3
"""Weekly release job (Tuesday 08:17 Pacific): cut a release when there is something to release, otherwise skip with a reason.

  ci/release-weekly.py plan  [--json]     decide, change nothing, print the decision and the short list of changes
  ci/release-weekly.py cut   [--push]     decide; when GO run ci/release.sh X.Y.Z, move main to the next X.Y.Z-dev, optionally push main + tag
Options: --ignore-time (not Tuesday 08:xx Pacific), --force-version X.Y.Z (agents only), --gates FILE (default ci/release-gates.json),
         --repo-slug OWNER/NAME (default CanuteTheGreat/horcrux), --workflow ci.yml, --no-ci-check / --no-iso-check (offline tests).

Decision, in order (every failing gate is listed, not only the first):
  time         Tuesday, 08:xx America/Los_Angeles (the workflow fires at both 15:17 and 16:17 UTC; DST decides which one counts)
  main         HEAD is origin/main; its <workflow> run is green (needs FORGEJO_TOKEN); the last nightly ISO of every image is green
  first        until a release newer than the baseline tag exists: every gate of ci/release-gates.json (the web UI v2 lanes) holds on origin/main
  changes      at least one user-visible commit since the last release tag (what ci/changelog.py would list, minus documentation-only)
  level        minor when a commit says `Release: minor` / `[minor]`, has a `!:` subject, or docs/release-notes/next.md has a line `level: minor`;
               otherwise patch. The version comes from Cargo.toml: main always carries the NEXT patch as X.Y.Z-dev, so a patch release is X.Y.Z.
               (a minor release is X.(Y+1).0 from the last tag; the first release of the scheme is the dev base, 0.2.0.)
Product-neutral: only the gates file, the slug and the changelog/release scripts are Horcrux specific. Patronus can reuse it with its own files.
Exit: 0 = GO (plan) / released (cut); 10 = SKIP with a reason (normal, not an error); 2 = error.
"""
import argparse, datetime as dt, importlib.util, json, os, re, subprocess, sys, urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
SKIP_EXIT = 10


def sh(*a, check=True, **kw):
    r = subprocess.run(a, capture_output=True, text=True, **kw)
    if check and r.returncode:
        sys.exit("error: %s: %s" % (" ".join(a), r.stderr.strip()))
    return r.stdout


def load(name, fn):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, fn))
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


def pacific_now(now=None):
    from zoneinfo import ZoneInfo
    now = now or dt.datetime.now(dt.timezone.utc)
    return now.astimezone(ZoneInfo("America/Los_Angeles"))


def time_gate(ignore, now=None):
    p = pacific_now(now)
    ok = p.weekday() == 1 and p.hour == 8
    return None if ok or ignore else "not the release window (Tuesday 08:xx Pacific; it is %s)" % p.strftime("%A %H:%M %Z")


def last_release(rk, baseline):
    tags = [t[1:] for t in sh("git", "tag", "--merged", "origin/main").split() if re.fullmatch(r"v\d+\.\d+\.\d+", t)]
    return max(tags, key=lambda v: [int(x) for x in v.split(".")]) if tags else baseline.lstrip("v")


def gate_file(ref, path):
    r = subprocess.run(["git", "show", "%s:%s" % (ref, path)], capture_output=True, text=True)
    return r.stdout if r.returncode == 0 else None


def check_gates(gates, ref="origin/main"):
    missing = []
    for g in gates:
        txt = gate_file(ref, g["path"])
        if txt is None:
            missing.append("%s (file %s is not on main)" % (g["name"], g["path"]))
        elif g.get("forbid") and g["forbid"] in txt:
            missing.append("%s (%s is still the empty stub)" % (g["name"], g["path"]))
        elif g.get("require") and g["require"] not in txt:
            missing.append("%s (%s lacks its content)" % (g["name"], g["path"]))
    return missing


def ci_state(slug, sha, workflow):
    tok = os.environ.get("FORGEJO_TOKEN")
    if not tok:
        return "unknown (no FORGEJO_TOKEN)"
    req = urllib.request.Request("https://git.canutethegreat.com/api/v1/repos/%s/actions/runs?head_sha=%s" % (slug, sha),
                                 headers={"Authorization": "token " + tok})
    try:
        runs = json.load(urllib.request.urlopen(req, timeout=30)).get("workflow_runs", [])
    except Exception as e:  # network or auth: do not guess green
        return "unknown (%s)" % e
    runs = [r for r in runs if r.get("workflow_id") == workflow and r.get("status") != "cancelled"]
    return runs[0]["status"] if runs else "none"


def user_visible(changelog, rng):
    """Entries ci/changelog.py would list for the range, without documentation-only ones."""
    ent = changelog.entries(rng, changelog.leak_scanner())
    return {k: v for k, v in ent.items() if k != "Documentation"}


def wants_minor(rng):
    msgs = sh("git", "log", "--no-merges", "--format=%s%n%b%x1e", rng)
    if re.search(r"(?im)^release:\s*minor\b|\[minor\]|^[^\n]*!:", msgs):
        return "a commit asks for a minor release"
    notes = gate_file("origin/main", "docs/release-notes/next.md") or ""
    if re.search(r"(?im)^level:\s*minor\b", notes):
        return "docs/release-notes/next.md says level: minor"
    return None


def plan(a):
    rk = load("relkit", "relkit.py")
    changelog = load("changelog", "changelog.py")
    gates = json.load(open(a.gates))
    sh("git", "fetch", "-q", "--tags", "origin", "main")
    why = []  # reasons to skip
    t = time_gate(a.ignore_time)
    if t:
        why.append(t)
    head = sh("git", "rev-parse", "origin/main").strip()
    if sh("git", "rev-parse", "HEAD").strip() != head and a.cmd == "cut":
        why.append("HEAD is not origin/main")
    last = last_release(rk, gates.get("baseline_tag", "v0.1.0"))
    first = last == gates.get("baseline_tag", "v0.1.0").lstrip("v")
    cargo = sh("git", "show", "origin/main:Cargo.toml")
    m = rk.WS_RE.search(cargo)
    cargo_ver = m.group(2)
    base = rk.base_of(cargo_ver)
    rng = "v%s..origin/main" % last
    changes = user_visible(changelog, rng)
    n = sum(len(v) for v in changes.values())
    if not n:
        why.append("nothing user-visible changed since v%s" % last)
    if not a.no_ci_check:
        st = ci_state(a.repo_slug, head, a.workflow)
        if st != "success":
            why.append("%s on main (%s) is %s, not success" % (a.workflow, head[:9], st))
    if not a.no_iso_check:
        env = dict(os.environ, GITHUB_REPOSITORY=a.repo_slug)
        r = subprocess.run(["bash", os.path.join(HERE, "iso-nightly-gate.sh"), "release", "--all"], capture_output=True, text=True, env=env)
        if r.returncode:
            why.append("the last nightly ISO build is red for an image (ci/iso-nightly-gate.sh)")
    if first:
        miss = check_gates(gates.get("first_release", []))
        if miss:
            why.append("first release waits for: " + "; ".join(miss))
    minor = wants_minor(rng)
    mj, mi, pa = (int(x) for x in base.split("."))
    if a.force_version:
        version = a.force_version
    elif minor and pa != 0:
        version = "%d.%d.0" % (mj, mi + 1)
    else:
        version = base
    if rk.vercmp(version, last) != 1:
        why.append("version %s is not above the last release %s (Cargo.toml says %s)" % (version, last, cargo_ver))
    notes = []
    for title in [t for t, _ in changelog.SECTIONS] + ["Other changes"]:
        notes += changes.get(title, [])
    return {"go": not why, "skip_reasons": why, "last_release": "v" + last, "version": version, "level": "minor" if (minor and pa != 0) else "patch",
            "level_reason": minor or "patch by default", "first_release": first, "cargo_version": cargo_ver, "main": head,
            "changes": len(notes), "notes": [re.sub(r" \([0-9a-f]{8}\)$", "", x) for x in notes][:20]}


def render(d):
    out = ["%s: %s" % ("GO" if d["go"] else "SKIP", "release v%s (%s: %s)" % (d["version"], d["level"], d["level_reason"]) if d["go"] else "; ".join(d["skip_reasons"])),
           "last release %s, main %s, %d change(s)%s" % (d["last_release"], d["main"][:9], d["changes"], ", first release of the scheme" if d["first_release"] else "")]
    if d["skip_reasons"] and d["go"] is False and len(d["skip_reasons"]) > 1:
        out += ["  - " + x for x in d["skip_reasons"]]
    out += ["", "Changes:"] + (d["notes"] or ["(none)"])
    return "\n".join(out)


def cut(a, d):
    rk = load("relkit", "relkit.py")
    env = dict(os.environ)
    subprocess.run(["bash", os.path.join(HERE, "release.sh"), d["version"]], check=True, env=env)
    nxt = rk.next_dev(d["version"])
    sh("python3", os.path.join(HERE, "relkit.py"), "set-version", nxt)
    sh("git", "add", "Cargo.toml", "Cargo.lock", "horcrux-ios/Config/Version.xcconfig")
    sh("git", "commit", "-q", "-m", "release: main is now %s (dailies after v%s are marked daily and sort below the next release)" % (nxt, d["version"]))
    print("main moved to %s" % nxt)
    if a.push:
        sh("git", "push", "origin", "main", "v" + d["version"])
        print("pushed main and v%s" % d["version"])


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("cmd", choices=["plan", "cut"])
    ap.add_argument("--push", action="store_true")
    ap.add_argument("--json", action="store_true")
    ap.add_argument("--ignore-time", action="store_true")
    ap.add_argument("--force-version")
    ap.add_argument("--gates", default=os.path.join(HERE, "release-gates.json"))
    ap.add_argument("--repo-slug", default="CanuteTheGreat/horcrux")
    ap.add_argument("--workflow", default="ci.yml")
    ap.add_argument("--no-ci-check", action="store_true")
    ap.add_argument("--no-iso-check", action="store_true")
    a = ap.parse_args()
    os.chdir(sh("git", "rev-parse", "--show-toplevel").strip())
    d = plan(a)
    print(json.dumps(d, indent=1) if a.json else render(d))
    if not d["go"]:
        return SKIP_EXIT
    if a.cmd == "cut":
        cut(a, d)
    return 0


if __name__ == "__main__":
    sys.exit(main())
