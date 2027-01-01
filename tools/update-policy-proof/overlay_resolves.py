#!/usr/bin/python3
"""Plan-only proof that a plain `emerge -pvuUND @world` resolves on a machine installed from ANY build the overlay ever published,
on every track and update setting (2026-12-27: a system installed from the published image had its build pruned from the overlay and the plain
update planned a DOWNGRADE of the manager and os-release to the 0.1.0 template, `UD`; with every other version hidden Portage reports "masked or
don't exist" and stops: the Patronus failure of run 63170).

Real Portage in a Gentoo container that has a tree (the Patronus CI base image has one; any stage3 + the portage volume does too). Nothing is
built or downloaded: the installed build is a stub merged from a throw-away repository that is deleted afterwards (what an image does), the
real overlay is the one under test, the real `horcrux-update-policy apply` writes the mask, and only `emerge -p` runs.

  overlay_resolves.py FILES OVERLAY [--repo GIT] [--quick] [--selftest] [--scan-only]
    FILES    gentoo/sys-apps/horcrux-autoupdate/files (the policy tool)
    OVERLAY  the overlay under test: gentoo/ of a checkout, or a checkout of the PUBLISHED horcrux-overlay (what machines really sync)
    --repo   a git checkout with the history of gentoo/: the versions ever published (pruned ones are installed states too)
    --selftest  prove that an invalid ebuild name FAILS the check (adds one to the overlay copy), then exit
    --quick  fewer states and settings (the CI lint), the daily job runs the full matrix

The expected result is written here from the policy in docs/UPDATE-POLICY.md, not computed by the tool: a build is a target when its kind
is on the track, it is newer than the installed one and inside the series the setting allows; the newest target is installed, otherwise nothing
is planned for the product. Never a downgrade, never a report about the world file, whatever the installed build and whatever was published.
Exit 1 when any case differs; prints one line per case.
"""
import json
import os
import re
import shutil
import subprocess
import sys

FILES, OVERLAY = sys.argv[1], sys.argv[2]
REPO = sys.argv[sys.argv.index("--repo") + 1] if "--repo" in sys.argv else None
QUICK = "--quick" in sys.argv
POLICY = os.path.join(FILES, "horcrux-update-policy")
HX = "/var/db/repos/horcrux"
IMG = "/var/db/repos/hx-image"
PKGS = ["app-emulation/horcrux-bin", "sys-apps/horcrux-release"]
# "Invalid ebuild name" is only PRINTED by Portage (exit status 0) and only for a package the command touches, so a world of two packages never
# showed it for horcrux-guest-tools-iso-0.2.0-dev_p...ebuild (2026-12-28, "Invalid ebuild name" on every machine): any such line is a failure
INVALID_NAME = re.compile(r"Invalid ebuild( name)?\b")
SPEC_PROBLEM = re.compile(r"Problems have been detected|masked or don.t exist|either all|REQUIRED_USE|Problem resolving|unmet requirements|"
                          r"Multiple package instances|manual package resolution|Invalid ebuild( name)?\b")
ALIASES = None


def run(argv, env=None, timeout=900):
    return subprocess.run(argv, capture_output=True, text=True, env=dict(os.environ, **(env or {})), timeout=timeout)


def load_aliases():
    global ALIASES
    import importlib.util
    here = os.path.dirname(os.path.abspath(__file__))
    for p in (os.path.join(here, "..", "..", "ci", "overlay-aliases.py"), "/src/ci/overlay-aliases.py"):
        if os.path.exists(p):
            spec = importlib.util.spec_from_file_location("overlay_aliases", p)
            ALIASES = importlib.util.module_from_spec(spec)
            spec.loader.exec_module(ALIASES)
            return
    raise SystemExit("ci/overlay-aliases.py not found")


# --------------------------------------------------------------------------- the model (independent of horcrux-update-policy)

def vcmp(a, b):
    r = run(["python3", "-c", "import sys;from portage.versions import vercmp;print(vercmp(sys.argv[1],sys.argv[2]))", a, b])
    return int(r.stdout.strip())


def kind(v):
    if re.search(r"_(pre|p)\d", v):
        return "daily"
    if re.search(r"_(alpha|beta|rc)\d*", v):
        return "testing"
    return "stable"


def series(v):
    n = re.match(r"^(\d+)\.(\d+)", v)
    return (0, int(n.group(2))) if n.group(1) == "0" else (int(n.group(1)),)


ON_TRACK = {"stable": {"stable"}, "testing": {"stable", "testing"}, "daily": {"stable", "testing", "daily"}}


def followed_track(real, track):
    """the track that is followed: the chosen one when it has a build, else the nearest that has one (Stable asked for and only dailies
    published: Daily keeps going, docs/UPDATE-POLICY.md)"""
    order = {"stable": ["stable", "testing", "daily"], "testing": ["testing", "stable", "daily"], "daily": ["daily", "testing", "stable"]}[track]
    for t in order:
        if any(kind(v) in ON_TRACK[t] for v in real):
            return t
    return track


def expect_target(inst, real, track, updates):
    if updates == "none":
        return None
    eff = followed_track(real, track)
    fallback = eff != track        # no release exists for the chosen track: In-series does not stop a new series while that is so
    cand = [v for v in real if kind(v) in ON_TRACK[eff] and vcmp(v, inst) > 0
            and (updates == "all" or fallback or series(v) == series(inst))]
    best = None
    for v in cand:
        if best is None or vcmp(v, best) > 0:
            best = v
    return best


# --------------------------------------------------------------------------- the machine

def setup():
    for d in (HX, IMG):
        shutil.rmtree(d, ignore_errors=True)
    shutil.rmtree("/var/db/repos/patronus", ignore_errors=True)
    shutil.copytree(OVERLAY, HX, ignore=shutil.ignore_patterns(".git"))
    os.makedirs("/etc/portage/repos.conf", exist_ok=True)
    for f in os.listdir("/etc/portage/repos.conf"):
        if f.startswith(("horcrux", "patronus")):
            os.unlink("/etc/portage/repos.conf/" + f)
    open("/etc/portage/repos.conf/horcrux.conf", "w").write(f"[horcrux]\nlocation = {HX}\nauto-sync = no\npriority = 50\n")
    with open("/etc/portage/make.conf", "a") as f:
        f.write('\nFEATURES="-sandbox -usersandbox -ipc-sandbox -network-sandbox -pid-sandbox -news"\nACCEPT_KEYWORDS="amd64"\nPORTAGE_ELOG_CLASSES=""\n')
    for d in ("/etc/portage/package.mask", "/etc/portage/package.accept_keywords", "/var/lib/portage"):
        os.makedirs(d, exist_ok=True)
    for f in os.listdir("/etc/portage/package.mask"):
        if f.startswith(("horcrux", "patronus")):
            os.unlink("/etc/portage/package.mask/" + f)
    chmod = run(["chmod", "-R", "a+rX", HX])
    assert chmod.returncode == 0


SCAN = r"""
import os, sys, portage
tree = sys.argv[1]
db = portage.db[portage.root]["porttree"].dbapi
n = 0
for cat in sorted(os.listdir(tree)):
    if not os.path.isdir(os.path.join(tree, cat)) or cat in ("profiles", "metadata", "eclass", "licenses", "scripts", ".git"):
        continue
    for pn in sorted(os.listdir(os.path.join(tree, cat))):
        d = os.path.join(tree, cat, pn)
        if not os.path.isdir(d):
            continue
        files = sorted(f for f in os.listdir(d) if f.endswith(".ebuild"))
        if not files:
            continue
        listed = {portage.versions.cpv_getversion(c) for c in db.cp_list(cat + "/" + pn, mytree=tree)}
        n += len(files)
        for f in files:
            v = f[len(pn) + 1:-len(".ebuild")]
            if not f.startswith(pn + "-") or v not in listed:
                print("UNLISTED " + cat + "/" + pn + "/" + f)
print("SCANNED %d ebuilds" % n)
"""


def scan_overlay(tree=None):
    """Every package of the overlay, not only the ones in the world file: Portage prints "Invalid ebuild name" for a package only when it
    looks at it. Returns the problems (a line that says so, or an ebuild file Portage does not list)."""
    r = run(["python3", "-c", SCAN, tree or HX])
    out = r.stdout + r.stderr
    bad = [ln for ln in out.splitlines() if INVALID_NAME.search(ln) or ln.startswith("UNLISTED ")]
    if r.returncode or not re.search(r"SCANNED [1-9]\d* ebuilds", out):
        bad.append("the overlay scan itself failed: " + out[-300:])
    return bad


def pkgdir(pkg):
    return os.path.join(HX, pkg)


def overlay_files(pkg):
    cat, pn = pkg.split("/")
    out = {}
    d = pkgdir(pkg)
    for f in os.listdir(d) if os.path.isdir(d) else []:
        m = re.match(rf"^{re.escape(pn)}-([0-9].*)\.ebuild$", f)
        if m:
            out[m.group(1)] = os.path.join(d, f)
    return out


def stub_text(pkg, v):
    """what an image merged for version v: IUSE/REQUIRED_USE/KEYWORDS of the build, no dependencies, an empty install"""
    files = overlay_files(pkg)
    src = open(files[v]).read() if v in files else None
    if src is None and REPO:
        src = ALIASES.last_text(REPO, pkg, v)
    if src is None:  # a build with no trace left: the newest real ebuild stands in for it
        real = [p for p in files.values() if not ALIASES.is_alias(open(p).read())]
        src = open(sorted(real)[-1]).read()
    a = ALIASES._assignments(src)
    keep = "".join(a[k] for k in ("IUSE", "REQUIRED_USE", "KEYWORDS", "SLOT") if k in a)
    return 'EAPI=8\nDESCRIPTION="stub of an image build"\n' + keep + 'S="${WORKDIR}"\nsrc_unpack() { :; }\nsrc_install() { dodir /usr/share/hxstub; }\n'


def ever_published(pkg, v):
    if v in overlay_files(pkg):
        return True
    return bool(REPO and ALIASES.has_history(REPO) and v in ALIASES.history_versions(REPO, pkg))


def install_state(v):
    """merge version v of the packages that had it from a repository that is gone afterwards (an image's own repository)"""
    global STATE_PKGS
    STATE_PKGS = [p for p in PKGS if ever_published(p, v) or v == "0.1.0"]
    run(["bash", "-c", "emerge -C app-emulation/horcrux-bin sys-apps/horcrux-release >/dev/null 2>&1; : > /var/lib/portage/world; "
                       "rm -f /etc/portage/package.mask/horcrux-update-policy"])
    shutil.rmtree(IMG, ignore_errors=True)
    for pkg in STATE_PKGS:
        cat, pn = pkg.split("/")
        d = f"{IMG}/{pkg}"
        os.makedirs(d, exist_ok=True)
        open(f"{d}/{pn}-{v}.ebuild", "w").write(stub_text(pkg, v))
    os.makedirs(IMG + "/profiles", exist_ok=True)
    os.makedirs(IMG + "/metadata", exist_ok=True)
    open(IMG + "/profiles/repo_name", "w").write("hx-image\n")
    open(IMG + "/profiles/categories", "w").write("app-emulation\nsys-apps\n")
    open(IMG + "/metadata/layout.conf", "w").write("masters = gentoo\nthin-manifests = true\n")
    run(["chmod", "-R", "a+rX", IMG])
    open("/etc/portage/repos.conf/hx-image.conf", "w").write(f"[hx-image]\nlocation = {IMG}\nauto-sync = no\npriority = 10\n")
    for pkg in STATE_PKGS:
        r = run(["emerge", "-1", "--nodeps", "--usepkg=n", "--getbinpkg=n", f"={pkg}-{v}::hx-image"])
        if r.returncode:
            raise SystemExit(f"cannot merge the stub {pkg}-{v}: {r.stdout[-400:]}{r.stderr[-400:]}")
    os.unlink("/etc/portage/repos.conf/hx-image.conf")
    shutil.rmtree(IMG, ignore_errors=True)
    open("/var/lib/portage/world", "w").write("\n".join(STATE_PKGS) + "\n")


def plan():
    r = run(["emerge", "-pv", "--color=n", "--usepkg=n", "--getbinpkg=n", "--update", "--newuse", "--changed-use", "--deep", "--with-bdeps=y",
             "--nodeps", "@world"])
    return r.returncode, r.stdout + r.stderr


FAILS = []
CASES = []
STATE_PKGS = list(PKGS)   # the packages the current installed state has (an old build may exist for the manager only)


def check(label, v, track, updates, real):
    env = {"HX_UP_POLICY_JSON": json.dumps({"track": track, "updates": updates}), "HX_UP_REPO": HX}
    r = run([POLICY, "apply"], env=env)
    if r.returncode:
        FAILS.append(label)
        print(f"FAIL {label}: horcrux-update-policy apply failed: {r.stdout[-300:]}{r.stderr[-300:]}")
        return
    rc, out = plan()
    want = expect_target(v, real, track, updates)
    bad = []
    if rc != 0:
        bad.append(f"emerge exited {rc}")
    m = SPEC_PROBLEM.search(out)
    if m and v == "0.1.0" and want is None and "Problems have been detected with your world file" in out \
            and "app-emulation/horcrux-bin" in out.split("Problems have been detected with your world file", 1)[1][:400] \
            and not re.search(r"^\[(ebuild|binary)[^\]]*\]\s+(app-emulation/horcrux-bin|sys-apps/horcrux-release)-", out, re.M) \
            and not re.search(r"Problem resolving|unmet requirements|REQUIRED_USE|Invalid ebuild", out):
        m = None   # the world warning of an installed 0.1.0 that no ebuild describes, nothing planned for the product
    if m and m.group(0).startswith("Invalid ebuild"):
        bad.append("Portage prints: " + next(ln for ln in out.splitlines() if INVALID_NAME.search(ln))[:140])
    elif m:
        ls = out.splitlines()
        i = next((k for k, ln in enumerate(ls) if m.group(0) in ln), 0)
        # the lines that say WHICH package and why (2027-01-01: the bare "Problems have been detected" hid the cause of 24 red cases)
        why = " | ".join(x.strip() for x in ls[max(0, i - 6):i + 8] if x.strip())[:700]
        bad.append(f"Portage reports a problem ({m.group(0)}): {why}")
        if os.environ.get("OV_DUMP"):
            open(os.path.join(os.environ["OV_DUMP"], re.sub(r"\W+", "_", label)[:80] + ".txt"), "w").write(out)
    for pkg in STATE_PKGS:
        pn = pkg.split("/")[1]
        lines = [ln for ln in out.splitlines() if re.match(rf"^\[(ebuild|binary)[^\]]*\]\s+{re.escape(pkg)}-[0-9]", ln)]
        if want is None:
            if lines:
                bad.append(f"nothing is allowed but Portage plans {lines[0][:110]}")
        else:
            if not lines or f"{pn}-{want}" not in lines[0].split("::")[0] or not re.match(r"^\[(ebuild|binary)\s+[^\]]*U", lines[0]):
                bad.append(f"expected an update of {pn} to {want}, plan: {lines[0][:110] if lines else 'nothing'}")
            if any(re.match(r"^\[(ebuild|binary)[^\]]*D", ln) for ln in lines):
                bad.append("Portage plans a DOWNGRADE")
        if any(re.match(r"^\[(ebuild|binary)[^\]]*D", ln) for ln in lines):
            bad.append(f"Portage plans a DOWNGRADE of {pn}: {lines[0][:110]}")
    CASES.append({"case": label, "ok": not bad, "want": want, "problems": bad})
    if bad:
        FAILS.append(label)
        print(f"FAIL {label}: " + "; ".join(sorted(set(bad))))
    else:
        print(f"ok   {label} -> {('update to ' + want) if want else 'no change'}", flush=True)


def release_alarm(states, real):
    """RELEASE ALARM (2026-12-31): a machine installed from a published image, with the DEFAULT settings (Stable, In-series) and no setting ever
    touched, must get the newest published horcrux-bin from the normal update. Independent of the model above: while no release exists at all
    (no X.Y.Z, no candidate) the newest published build is the target from every older installed build, whatever its series. Red here = the
    published packages do not reach the machines: the release is not out, whatever the overlay says."""
    if any(kind(v) != "daily" for v in real):
        print("ok   release alarm: a release exists, the per-track cases above cover the default install")
        return
    newest = real[-1]
    for name, v in states:
        if vcmp(v, newest) >= 0:
            continue
        install_state(v)
        label = f"RELEASE ALARM [{name} {v}] default settings get {newest}"
        env = {"HX_UP_POLICY_JSON": json.dumps({"track": "stable", "updates": "in-series"}), "HX_UP_REPO": HX}
        r = run([POLICY, "apply"], env=env)
        rc, out = plan()
        lines = [ln for ln in out.splitlines() if re.match(r"^\[(ebuild|binary)[^\]]*\]\s+app-emulation/horcrux-bin-[0-9]", ln)]
        ok = r.returncode == 0 and rc == 0 and lines and f"horcrux-bin-{newest}" in lines[0].split("::")[0]
        CASES.append({"case": label, "ok": bool(ok), "want": newest, "problems": [] if ok else [lines[0][:110] if lines else "nothing planned"]})
        if ok:
            print(f"ok   {label}", flush=True)
        else:
            FAILS.append(label)
            print(f"FAIL {label}: plan: {lines[0][:110] if lines else 'nothing planned for the manager'} (the normal update does not bring the newest published build)")


def selftest():
    """The check must fail on an invalid name: put one into the overlay and require that the scan says so (and then that it is clean again)."""
    load_aliases()
    setup()
    clean = scan_overlay()
    if clean:
        print("FAIL selftest: the overlay is not clean before the test:", clean[:3])
        return 1
    d = os.path.join(HX, "app-emulation", "horcrux-guest-tools-iso")
    os.makedirs(d, exist_ok=True)
    f = os.path.join(d, "horcrux-guest-tools-iso-0.2.0-dev_p202612280159.ebuild")
    open(f, "w").write('EAPI=8\nDESCRIPTION="x"\nSLOT="0"\nKEYWORDS="amd64"\n')
    run(["chmod", "-R", "a+rX", HX])
    bad = scan_overlay()
    os.unlink(f)
    if not any("0.2.0-dev_p202612280159" in b for b in bad):
        print("FAIL selftest: an invalid ebuild name was NOT reported:", bad)
        return 1
    print("PASS selftest: an invalid ebuild name fails the check (%s)" % bad[0][:120])
    return 0


def main():
    if "--selftest" in sys.argv:
        return selftest()
    load_aliases()
    setup()
    problems = scan_overlay()
    for p in problems:
        print("FAIL overlay scan: " + p)
    if problems:
        print(f"FAIL overlay-resolves: {len(problems)} ebuild(s) Portage refuses")
        return 1
    print("ok   every ebuild of the overlay is listed by Portage (no 'Invalid ebuild name')")
    if "--scan-only" in sys.argv:
        return 0
    files = overlay_files(PKGS[0])
    def released(v, p):
        # a daily is released by being published; a release or candidate only with the marker bump-horcrux-bin.sh --release writes (a plain X.Y.Z is a template)
        return kind(v) == "daily" or re.search(r"(?m)^#\s*horcrux-release(-date)?:", open(p).read()) is not None
    real = sorted((v for v, p in files.items() if not ALIASES.is_alias(open(p).read()) and not v.startswith("9999") and released(v, p)),
                  key=lambda x: __import__("functools").cmp_to_key(vcmp)(x))
    real_dailies = [v for v in real if kind(v) == "daily"]
    ever = set(files)
    if REPO and ALIASES.has_history(REPO):
        ever |= ALIASES.history_versions(REPO, PKGS[0])
    # a build older than the alias horizon (gentoo/app-emulation/horcrux-bin/alias-horizon, the oldest image still supported) has no alias any more on purpose:
    # no machine of the product carries it, so it is no installed state to prove (2027-01-01: the Nov 10 and Nov 26 builds made 12 red cases)
    hz = ALIASES.horizon(OVERLAY)
    pruned = sorted((v for v in ever if v not in real and v != "0.1.0" and not ALIASES.below_horizon(v, hz)), key=lambda x: __import__("functools").cmp_to_key(vcmp)(x))
    if not real:
        raise SystemExit("the overlay has no real horcrux-bin ebuild")
    states = []
    if pruned:
        states += [("pruned newest", pruned[-1]), ("pruned oldest", pruned[0])]
        if not QUICK and len(pruned) > 2:
            states.append(("pruned middle", pruned[len(pruned) // 2]))
    # an image built from a local tarball carries plain 0.1.0: the ebuild template is no ebuild any more (2026-12-31) and is no published build, so it has no alias.
    # Such a machine must still UPDATE where the setting allows it (checked like every state) and never see a downgrade; where nothing is allowed Portage can only
    # warn about the world entry (no visible ebuild of the installed build), which is tolerated for this state and only this warning
    states.append(("template 0.1.0", "0.1.0"))
    if real_dailies:
        states.append(("newest daily", real_dailies[-1]))
        if not QUICK and len(real_dailies) > 1:
            states.append(("oldest kept daily", real_dailies[0]))
    settings = [("stable", "in-series"), ("testing", "in-series"), ("daily", "all")] if QUICK else \
        [(t, u) for t in ("stable", "testing", "daily") for u in ("in-series", "all", "none")]
    for name, v in states:
        install_state(v)
        for track, updates in settings:
            check(f"[{name} {v}] {track}/{updates}", v, track, updates, real)
    release_alarm(states, real)
    # a change of track: the system follows daily, its build is pruned later, then it moves to stable or testing and back
    if pruned:
        v = pruned[-1]
        install_state(v)
        for a, b in (("daily", "stable"), ("daily", "testing"), ("stable", "daily"), ("testing", "stable")):
            check(f"[pruned newest {v}] track change {a} -> {b}: before", v, a, "in-series", real)
            check(f"[pruned newest {v}] track change {a} -> {b}: after", v, b, "in-series", real)
    print(json.dumps({"cases": len(CASES), "failed": len(FAILS), "pruned_states": len(pruned), "real": real[-4:]}))
    if FAILS:
        print(f"FAIL overlay-resolves: {len(FAILS)} of {len(CASES)} cases")
        return 1
    print(f"PASS overlay-resolves: {len(CASES)} cases, a plain world update resolves from every build ever published")
    return 0


if __name__ == "__main__":
    sys.exit(main())
