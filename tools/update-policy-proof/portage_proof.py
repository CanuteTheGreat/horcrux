#!/usr/bin/python3
"""Real-Portage proof of the update policy (run in a throwaway gentoo/stage3 container: see README.md).

A synthetic overlay `horcrux` carries app-emulation/horcrux-bin in the version forms we publish (daily X.Y.Z_pre<stamp>, the old 0.1.0_p<stamp>,
release candidates, releases) plus a revisioned support package. For each case the starting build is installed with the real `emerge`, the
setting is turned into the Portage mask by the real `horcrux-update-policy apply`, and then a PLAIN `emerge -uDN @world` (what an admin types
by hand) must leave exactly the expected build installed. The expectations below are written by hand from the SPEC, not computed by the tool.
The last part drives the real `horcrux-autoupdate` (cron and manual) through the same Portage.

  python3 portage_proof.py /src/gentoo/sys-apps/horcrux-autoupdate/files [--only NAME]
Prints one line per case and a JSON summary; exit 1 when any case differs.
"""
import json
import os
import re
import shutil
import subprocess
import sys

FILES = sys.argv[1]
POLICY = os.path.join(FILES, "horcrux-update-policy")
AUTOUPDATE = os.path.join(FILES, "horcrux-autoupdate")
REPO = "/var/db/repos/horcrux"
BIN = "app-emulation/horcrux-bin"
CORE = "sys-apps/horcrux-core"
ENV = dict(os.environ, HX_AU_STATE="/tmp/hx-au-state", HX_AU_LOG="/tmp/hx-au-log", HX_AU_LOCK="/tmp/hx-au.lock")
LOG = []


def run(argv, env=None, check=False, timeout=600):
    e = dict(ENV, **(env or {}))
    r = subprocess.run(argv, capture_output=True, text=True, env=e, timeout=timeout)
    if check and r.returncode:
        raise SystemExit(f"FAILED {argv}: {r.stdout[-800:]} {r.stderr[-800:]}")
    return r


def setup_portage():
    os.makedirs(REPO + "/profiles", exist_ok=True)
    os.makedirs(REPO + "/metadata", exist_ok=True)
    open(REPO + "/profiles/repo_name", "w").write("horcrux\n")
    open(REPO + "/metadata/layout.conf", "w").write("masters = gentoo\nthin-manifests = true\nauto-sync = false\n")
    os.makedirs("/etc/portage/repos.conf", exist_ok=True)
    open("/etc/portage/repos.conf/horcrux.conf", "w").write(f"[horcrux]\nlocation = {REPO}\nauto-sync = no\n")
    with open("/etc/portage/make.conf", "a") as f:
        f.write('\nFEATURES="-sandbox -usersandbox -ipc-sandbox -network-sandbox -pid-sandbox -news -parallel-fetch"\n'
                'ACCEPT_KEYWORDS="amd64"\nPORTAGE_ELOG_CLASSES=""\nEMERGE_DEFAULT_OPTS="--ask=n --color=n --nospinner"\n')
    for d in ("/etc/portage/package.mask", "/etc/portage/package.accept_keywords"):
        os.makedirs(d, exist_ok=True)
    os.makedirs("/var/lib/portage", exist_ok=True)
    # Portage reads package.mask/ as a directory of files: ours is horcrux-update-policy


def ebuild(pkg, ver):
    cat, pn = pkg.split("/")
    d = f"{REPO}/{cat}/{pn}"
    os.makedirs(d, exist_ok=True)
    open(f"{d}/{pn}-{ver}.ebuild", "w").write(
        'EAPI=8\nDESCRIPTION="update policy proof"\nHOMEPAGE="https://example.invalid"\nLICENSE="MIT"\nSLOT="0"\nKEYWORDS="amd64"\nS="${WORKDIR}"\n'
        'src_install() { dodir /usr/share/hxtest; echo "${PVR}" > "${ED}/usr/share/hxtest/%s"; }\n' % pn)


def set_overlay(bin_versions, core_versions=("1-r18", "1-r19")):
    shutil.rmtree(REPO + "/app-emulation", ignore_errors=True)
    shutil.rmtree(REPO + "/sys-apps", ignore_errors=True)
    for v in bin_versions:
        ebuild(BIN, v)
    for v in core_versions:
        ebuild(CORE, v)
    for p in ("sys-apps/horcrux-repo-config", "sys-apps/horcrux-autoupdate"):
        ebuild(p, "1")


def installed(pn="horcrux-bin"):
    try:
        return open(f"/usr/share/hxtest/{pn}").read().strip()
    except OSError:
        return None


def clean():
    for f in ("/etc/portage/package.mask/horcrux-update-policy", "/etc/portage/package.mask/horcrux-channel"):
        try:
            os.unlink(f)
        except OSError:
            pass
    run(["bash", "-c", "emerge -C app-emulation/horcrux-bin sys-apps/horcrux-core >/dev/null 2>&1; rm -rf /usr/share/hxtest; : > /var/lib/portage/world"])


def put_installed(ver, core=None):
    clean()
    run(["emerge", "-1", "--nodeps", "--usepkg=n", f"={BIN}-{ver}"], check=True)
    if core:
        run(["emerge", "-1", "--nodeps", "--usepkg=n", f"={CORE}-{core}"], check=True)
    open("/var/lib/portage/world", "w").write(BIN + "\n" + (CORE + "\n" if core else ""))


def apply(track, updates, manual=False):
    r = run([POLICY, "apply"] + (["--manual"] if manual else []), env={"HX_UP_POLICY_JSON": json.dumps({"track": track, "updates": updates})})
    if r.returncode:
        raise SystemExit("apply failed: " + r.stderr + r.stdout)
    return open("/etc/portage/package.mask/horcrux-update-policy").read()


def world_update():
    # @selected = the world file (what the admin chose). @system is left out of the proof only because the stage3's own toolchain would be rebuilt
    r = run(["emerge", "--update", "--deep", "--newuse", "--usepkg=n", "@selected"])
    return r.returncode, (r.stdout + r.stderr)[-600:]


RESULTS = []


def case(name, installed_ver, track, updates, expect, core=None, expect_core=None, manual=False):
    put_installed(installed_ver, core)
    apply(track, updates, manual)
    rc, out = world_update()
    got = installed()
    ok = got == expect
    if expect_core is not None:
        ok = ok and installed("horcrux-core") == expect_core
        got = f"{got} core={installed('horcrux-core')}"
    RESULTS.append({"case": name, "from": installed_ver, "track": track, "updates": updates + (" (manual)" if manual else ""), "expect": expect, "got": got, "ok": ok})
    print(("ok   " if ok else "FAIL ") + f"{name}: {installed_ver} track={track} updates={updates}{' manual' if manual else ''} -> {got} (want {expect})", flush=True)
    if not ok:
        print("     emerge rc=%s %s" % (rc, out.replace("\n", " | ")[-300:]), flush=True)


A = ["0.1.0_p202611262351", "0.2.0_pre202612230000", "0.2.0", "0.2.1_pre202612280000", "0.2.4", "0.3.0_rc1", "0.3.0", "0.3.1", "0.3.2_pre202701100000", "0.4.0_rc1"]
B = ["1.9.0", "1.9.3", "2.0.0_rc1", "2.0.0", "2.0.1_pre202702010000"]
C = ["0.2.0_pre202612230000", "0.2.1_pre202612280000"]  # no release yet


def matrix():
    set_overlay(A)
    # each policy on each available track (Stable, Testing, Daily), from a release inside series 0.2
    case("stable/none", "0.2.0", "stable", "none", "0.2.0")
    case("stable/in-series", "0.2.0", "stable", "in-series", "0.2.4")
    case("stable/all", "0.2.0", "stable", "all", "0.3.1")
    case("testing/none", "0.2.0", "testing", "none", "0.2.0")
    case("testing/in-series", "0.2.0", "testing", "in-series", "0.2.4")
    case("testing/all", "0.2.0", "testing", "all", "0.4.0_rc1")
    case("daily/none", "0.2.0", "daily", "none", "0.2.0")
    case("daily/in-series", "0.2.0", "daily", "in-series", "0.2.4")
    case("daily/all", "0.2.0", "daily", "all", "0.4.0_rc1")
    # series edge 0.2.4 -> 0.3.0 (before 1.0 the minor number is the series)
    case("edge-0.2.4-in-series-stable", "0.2.4", "stable", "in-series", "0.2.4")
    case("edge-0.2.4-in-series-daily", "0.2.4", "daily", "in-series", "0.2.4")
    case("edge-0.2.4-all", "0.2.4", "stable", "all", "0.3.1")
    case("edge-0.3.0-in-series-stable", "0.3.0", "stable", "in-series", "0.3.1")
    case("edge-0.3.1-in-series-testing", "0.3.1", "testing", "in-series", "0.3.1")   # 0.4.0_rc1 is a new series
    case("edge-0.3.0-in-series-daily", "0.3.0", "daily", "in-series", "0.3.2_pre202701100000")
    # track change never downgrades: a daily build on Stable / Testing stays until the track passes it
    case("nodowngrade-daily-to-stable-all", "0.3.2_pre202701100000", "stable", "all", "0.3.2_pre202701100000")
    case("nodowngrade-daily-to-stable-in-series", "0.3.2_pre202701100000", "stable", "in-series", "0.3.2_pre202701100000")
    case("nodowngrade-daily-to-testing-passes", "0.3.2_pre202701100000", "testing", "all", "0.4.0_rc1")
    case("nodowngrade-rc-to-stable-all", "0.4.0_rc1", "stable", "all", "0.4.0_rc1")
    # the oldest version in use (the old 0.1.0_p<stamp> every machine has today): the migrated setting (Daily, All) behaves as before
    case("oldest-migrated-daily-all", "0.1.0_p202611262351", "daily", "all", "0.4.0_rc1")
    case("oldest-stable-all", "0.1.0_p202611262351", "stable", "all", "0.3.1")
    case("oldest-in-series-no-fixes", "0.1.0_p202611262351", "daily", "in-series", "0.1.0_p202611262351")
    case("oldest-none", "0.1.0_p202611262351", "daily", "none", "0.1.0_p202611262351")
    # None holds the rest of the overlay too; In-series and All update it
    case("none-holds-support-package", "0.2.0", "daily", "none", "0.2.0", core="1-r18", expect_core="1-r18")
    case("in-series-updates-support-package", "0.2.0", "stable", "in-series", "0.2.4", core="1-r18", expect_core="1-r19")
    case("all-updates-support-package", "0.2.0", "stable", "all", "0.3.1", core="1-r18", expect_core="1-r19")
    # a hand-started update under None installs what In-series would, nothing more
    case("manual-under-none", "0.2.0", "stable", "none", "0.2.4", manual=True)
    # major series from 1.0 on: 1.9 -> 2.0
    set_overlay(B)
    case("1.9-in-series-stable", "1.9.0", "stable", "in-series", "1.9.3")
    case("1.9-all-stable", "1.9.0", "stable", "all", "2.0.0")
    case("1.9-in-series-testing", "1.9.0", "testing", "in-series", "1.9.3")
    case("1.9-in-series-daily", "1.9.0", "daily", "in-series", "1.9.3")
    case("1.9-all-daily", "1.9.0", "daily", "all", "2.0.1_pre202702010000")
    case("1.9-none", "1.9.3", "stable", "none", "1.9.3")
    case("2.0-in-series-stays", "2.0.0", "stable", "in-series", "2.0.0")
    # no release yet: Stable is not offered; a machine that asks for it follows Daily and never gets an empty track
    set_overlay(C)
    tr = json.loads(run([POLICY, "tracks", "--json"]).stdout)
    avail = {t["track"]: t["available"] for t in tr}
    ok = avail == {"stable": False, "testing": False, "daily": True}
    RESULTS.append({"case": "tracks-without-release", "expect": "only daily", "got": str(avail), "ok": ok})
    print(("ok   " if ok else "FAIL ") + f"tracks-without-release: {avail}", flush=True)
    case("no-release-stable-follows-daily", "0.2.0_pre202612230000", "stable", "all", "0.2.1_pre202612280000")
    case("no-release-stable-in-series", "0.2.0_pre202612230000", "stable", "in-series", "0.2.1_pre202612280000")


def autoupdate_flows():
    """the real horcrux-autoupdate driving the same Portage: None is silent, a manual run works under None, the gate waits"""
    set_overlay(A)
    os.makedirs("/etc/horcrux", exist_ok=True)
    open("/etc/horcrux/autoupdate.conf", "w").write("SYNC=no\nSNAPSHOT=no\nDEPCLEAN=no\nETC_UPDATE=off\nSKIP_ON_BATTERY=no\nCONFIG_FIRST=no\nPRESERVED_REBUILD=no\n")
    shim = "/tmp/shim"
    os.makedirs(shim, exist_ok=True)
    for t in ("emerge", "emaint"):
        real = subprocess.run(["which", t], capture_output=True, text=True).stdout.strip()
        # the program's `@world` is narrowed to the world file for the same reason as above (nothing else is changed)
        open(f"{shim}/{t}", "w").write(f'#!/bin/sh\necho "{t} $*" >> /tmp/shim-calls\nargs=""\nfor a in "$@"; do [ "$a" = "@world" ] && a=@selected; args="$args $a"; done\nexec {real} $args\n')
        os.chmod(f"{shim}/{t}", 0o755)
    open("/usr/sbin/horcrux-update-policy", "w").write(open(POLICY).read())
    os.chmod("/usr/sbin/horcrux-update-policy", 0o755)
    env_base = {"PATH": shim + ":" + os.environ["PATH"], "HX_AU_STATE": "/tmp/hx-au-state", "HX_AU_CONF": "/etc/horcrux/autoupdate.conf"}

    def reset(ver, last_started=1):
        put_installed(ver)
        shutil.rmtree("/tmp/hx-au-state", ignore_errors=True)
        os.makedirs("/tmp/hx-au-state")
        json.dump({"result": "ok", "started": last_started}, open("/tmp/hx-au-state/status.json", "w"))
        open("/tmp/shim-calls", "w").close()
        try:
            os.unlink("/var/log/emerge.log")
        except OSError:
            pass

    def au(cmd, track, updates, extra=None):
        env = dict(env_base, HX_UP_POLICY_JSON=json.dumps({"track": track, "updates": updates}), **(extra or {}))
        # the program takes its own path for the policy tool
        return run(["python3", AUTOUPDATE, cmd], env=env)

    def rec(name, ok, detail):
        RESULTS.append({"case": name, "ok": ok, "got": detail})
        print(("ok   " if ok else "FAIL ") + f"{name}: {detail}", flush=True)

    # None: the scheduled run contacts nothing (no emerge, no emaint, no sync, no snapshot) and installs nothing
    reset("0.2.0")
    r = au("cron", "stable", "none")
    calls = open("/tmp/shim-calls").read().strip()
    st = json.load(open("/tmp/hx-au-state/status.json"))
    rec("none-cron-is-silent", r.returncode == 0 and calls == "" and installed() == "0.2.0" and st.get("result") == "disabled",
        f"rc={r.returncode} calls={calls!r} installed={installed()} status={st.get('result')}")
    # None: a hand-run world update (no autoupdate at all) after the setting was applied also installs nothing
    # All, scheduled: installs what the track offers
    reset("0.2.0")
    r = au("cron", "stable", "all")
    rec("all-cron-installs-newest-release", installed() == "0.3.1", f"rc={r.returncode} installed={installed()} {r.stderr[-200:]}")
    # the mask now follows the new build (0.3.1): In-series would hold the next series
    mask = open("/etc/portage/package.mask/horcrux-update-policy").read()
    rec("mask-rewritten-after-run", "=app-emulation/horcrux-bin-0.4.0_rc1" in mask and "=app-emulation/horcrux-bin-0.3.0_rc1" in mask, mask.replace("\n", " | ")[-200:])
    # In-series, scheduled
    reset("0.2.0")
    r = au("cron", "stable", "in-series")
    rec("in-series-cron-stays-in-series", installed() == "0.2.4", f"rc={r.returncode} installed={installed()}")
    # Manual run under None: still works, in-series scope, and the mask is back to None afterwards
    reset("0.2.0")
    r = au("run", "stable", "none")
    mask = open("/etc/portage/package.mask/horcrux-update-policy").read()
    rec("manual-run-under-none-works", installed() == "0.2.4" and "updates none" in mask,
        f"rc={r.returncode} installed={installed()} mask_after_has_none={'updates none' in mask}")
    # Cluster gate: another node is updating: the scheduled run waits, installs nothing, does not fail
    reset("0.2.0")
    r = au("cron", "stable", "all", {"HX_UP_PEERS_JSON": json.dumps([{"name": "b", "online": True, "version": "0.2.0", "updating": True}])})
    st = json.load(open("/tmp/hx-au-state/status.json"))
    rec("gate-waits-for-the-other-node", r.returncode == 0 and installed() == "0.2.0" and st.get("started") == 1 and "one node at a time" in r.stderr,
        f"rc={r.returncode} installed={installed()} stderr={r.stderr.strip()[-120:]!r}")
    # Cluster gate: a new series with no declared mixed state waits; with the declaration it goes
    reset("0.2.4")
    peers = json.dumps([{"name": "b", "online": True, "version": "0.2.4", "updating": False}])
    r = au("cron", "stable", "all", {"HX_UP_PEERS_JSON": peers})
    rec("gate-refuses-undeclared-new-series", installed() == "0.2.4" and "not declared" in r.stderr, f"installed={installed()} {r.stderr.strip()[-160:]!r}")
    os.makedirs(REPO + "/profiles", exist_ok=True)
    json.dump({"0.3": {"mixed_with": ["0.2"]}}, open(REPO + "/profiles/horcrux-cluster-compat.json", "w"))
    reset("0.2.4")
    r = au("cron", "stable", "all", {"HX_UP_PEERS_JSON": peers})
    rec("gate-allows-declared-new-series", installed() == "0.3.1", f"installed={installed()} {r.stderr.strip()[-160:]!r}")
    os.unlink(REPO + "/profiles/horcrux-cluster-compat.json")


def main():
    only = sys.argv[sys.argv.index("--only") + 1] if "--only" in sys.argv else None
    setup_portage()
    if only != "flows":
        matrix()
    if only != "matrix":
        autoupdate_flows()
    bad = [r for r in RESULTS if not r["ok"]]
    print(json.dumps({"cases": len(RESULTS), "failed": len(bad), "failures": bad}, indent=1))
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
