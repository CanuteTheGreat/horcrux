"""The installed system as a user gets it TODAY: published image, then the newest published packages of the track.

Images are built once a week and only when something in the image changed (2026-12-27), so the published ISO can be a week older than the packages.
Every scenario that installs the published ISO therefore brings the installed system up to the newest binary packages before it tests anything
(`unattended_install` arms it, the first `wait_for_unit("horcrux-api")` after the first boot runs it): the same thing the installer's package-update stage
does on a network (liveinst/pkgupdate.py), for an image whose installer predates that stage. Binary packages only, nothing is compiled.

    unattended_install(..., update=False)   test the bare image (the upgrade-path scenario installs an OLD image on purpose and must not touch it)

`needs(m, n, since, what)`: a scenario that needs the product as of commit `since`. The installed horcrux-bin carries its build time in its version
(_pYYYYMMDDHHMM / _preYYYYMMDDHHMM); a package built before the commit's time cannot contain it: RED with "package of commit X did not arrive".
"""
import re
import subprocess
import time

CONFIG_FIRST = ("sys-apps/horcrux-repo-config", "sys-apps/horcrux-core", "sys-apps/horcrux-autoupdate")
EMERGE = ("emerge --update --newuse --changed-use --deep --with-bdeps=n --usepkgonly --rebuilt-binaries=n --getbinpkg --binpkg-respect-use=y "
          "--quiet-build=y --ask=n --color=n --nospinner")
# baselayout's upgrade unmerges its OLD entry for /usr/lib/os-release and takes the file away from sys-apps/horcrux-release, which owns it (found by the
# installer proof, 2026-12-27; the installer's pkgupdate.unclaim does the same before its update): drop the old owner's entry first
UNCLAIM = ("if grep -qs '^obj /usr/lib/os-release ' /var/db/pkg/sys-apps/horcrux-release-*/CONTENTS; then "
           "sed -i '\\#^obj /usr/lib/os-release #d' /var/db/pkg/sys-apps/baselayout-*/CONTENTS; fi; ")
DONE = "/var/tmp/vmtest-update.done"
LOG = "/var/tmp/vmtest-update.log"


def script():
    """one detached shell script: tree, config packages, three binary passes (a new slot appears only after the first)"""
    cfg = " ".join(CONFIG_FIRST)
    return (UNCLAIM + "(emerge-webrsync -q || true); "
            f"for p in {cfg}; do portageq has_version / $p && {EMERGE} --oneshot $p; done; "
            f"{EMERGE} @world; {EMERGE} @world; {EMERGE} @world")


def bring_up_to_date(m, n, timeout=3600):
    """run it detached (an updated openssh may restart sshd under a plain session) and poll with fresh sessions"""
    import base64
    b64 = base64.b64encode(script().encode()).decode()          # no quoting trouble: the script goes over as a file
    n.execute(f"rm -f {DONE}; echo {b64} | base64 -d > /var/tmp/vmtest-update.sh; nohup sh -c 'sh /var/tmp/vmtest-update.sh > {LOG} 2>&1; echo $? > {DONE}' >/dev/null 2>&1 &", 60)
    end = time.time() + n.T(timeout)
    rc = out = None
    while time.time() < end:
        time.sleep(15)
        r, o = n.execute(f"cat {DONE} 2>/dev/null && tail -5 {LOG}", 60)
        if r == 0 and o.strip():
            rc, out = o.split()[0], o
            break
    m.check(f"{n.name}:newest-packages", rc == "0", "binary packages only: " + ((out or "no result in time")[-200:].replace("\n", " | ")))
    for unit in ("horcrux-api",):          # the daemon that was started from the image's package must run the new one
        if n.unit_active(unit):
            n.restart_unit(unit)
            n.wait_for_unit(unit, 300)


def stamp(version):
    """YYYYMMDDHHMM from a horcrux-bin version string, or None"""
    mm = re.search(r"_(?:p|pre)(\d{12})", version or "")
    return mm.group(1) if mm else None


def commit_stamp(commit, run=subprocess.run):
    """the commit's UTC time as YYYYMMDDHHMM (git, the checkout the test runs from)"""
    r = run(["git", "show", "-s", "--format=%cd", "--date=format-local:%Y%m%d%H%M", commit], capture_output=True, text=True,
            env={"TZ": "UTC", "PATH": "/usr/bin:/bin"})
    return (r.stdout or "").strip() if r.returncode == 0 else None


def needs(m, n, since, what, run=subprocess.run):
    _, out = n.execute("portageq best_version / app-emulation/horcrux-bin", 60)
    have = stamp(out)
    want = commit_stamp(since, run)
    if not have or not want:
        m.note(f"{n.name}:product-version", True, f"{what}: version {out.strip()!r} / commit time {want!r} not comparable: not checked")
        return
    ok = have >= want
    m.check(f"{n.name}:product-has-commit-{since[:8]}", ok,
            f"{what}: installed {out.strip()} (built {have}) vs commit {since[:8]} ({want})" if ok else
            f"package of commit {since[:8]} did not arrive: installed {out.strip()} was built {have}, the commit is from {want} ({what})")
    if not ok:
        raise AssertionError(f"package of commit {since[:8]} did not arrive ({what})")
