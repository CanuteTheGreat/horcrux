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


def script(only=None):
    """one detached shell script: tree, config packages, three binary passes (a new slot appears only after the first).
    only=(package atoms): a scenario that tests ONE package updates just that (tree, the repo config, then the named packages, binary, no --deep):
    what an update of that package does on an installed host, in minutes instead of the whole world."""
    cfg = " ".join(CONFIG_FIRST[:1] if only else CONFIG_FIRST)
    mark = lambda w: f"echo \"== $(date +%T) {w}\"; "          # where the time went (run 67193 had no timestamps at all)
    if only:
        # what horcrux-autoupdate does for a package of the OVERLAY (sys-apps/horcrux-*: the binhost lanes carry almost none of them, run of
        # 2026-12-30: no horcrux-netguard-1-r3 in the amd64/systemd index): binary when there is one, else the ebuild (it installs files, no compile)
        em = EMERGE.replace(" --deep", "").replace("--usepkgonly", "--usepkg")
        pk = " ".join(only)
        return (mark("tree") + "(emerge --sync -q gentoo || emerge-webrsync -q || true); (emaint sync -r horcrux || true); " + mark("config packages") +
                f"for p in {cfg}; do portageq has_version / $p && {em} --oneshot $p; done; "
                + mark("named packages") + f"{em} --oneshot {pk}; rc=$?; " + mark("end") + "exit $rc")
    return (UNCLAIM + mark("tree") + "(emerge --sync -q gentoo || emerge-webrsync -q || true); " + mark("config packages") +
            f"for p in {cfg}; do portageq has_version / $p && {EMERGE} --oneshot $p; done; "
            + mark("world pass 1") + f"{EMERGE} @world; " + mark("world pass 2") + f"{EMERGE} @world; " + mark("world pass 3") + f"{EMERGE} @world; " + mark("end"))


def bring_up_to_date(m, n, timeout=3600, stall=900, cap_factor=4, only=None):
    """run it detached (an updated openssh may restart sshd under a plain session) and poll with fresh sessions.

    The wait is by PROGRESS, not by the clock alone (run 67193: 481 binary merges, two machine builds by design (zfs, mutter) and a dry-run
    pass were still going at 3600 s on a loaded CI host; the log was growing, nothing hung). `timeout` is the normal time; after it the update
    is given more time only while its log keeps growing (a silent log for `stall` seconds = a hang, red at once), at most `cap_factor` times
    `timeout`. The red line says which of the three it was: a hang, the cap, or an update that had not finished."""
    import base64
    b64 = base64.b64encode(script(only).encode()).decode()          # no quoting trouble: the script goes over as a file
    n.execute(f"rm -f {DONE}; echo {b64} | base64 -d > /var/tmp/vmtest-update.sh; nohup sh -c 'sh /var/tmp/vmtest-update.sh > {LOG} 2>&1; echo $? > {DONE}' >/dev/null 2>&1 &", 60)
    t0 = time.time()
    end, cap = t0 + n.T(timeout), t0 + n.T(timeout) * cap_factor
    rc = out = None
    last_size, last_growth, why = -1, time.time(), ""
    while True:
        now = time.time()
        if now >= end:
            if now >= cap:
                why = f"still going after the cap of {int(cap - t0)} s"
                break
            if now - last_growth > stall:
                why = f"HANG: the log did not grow for {int(now - last_growth)} s"
                break
        time.sleep(15)
        r, o = n.execute(f"cat {DONE} 2>/dev/null && tail -5 {LOG}", 60)
        if r == 0 and o.strip():
            rc, out = o.split()[0], o
            break
        r, sz = n.execute(f"stat -c %s {LOG} 2>/dev/null", 30)
        if r == 0 and sz.strip().isdigit() and int(sz) != last_size:
            last_size, last_growth = int(sz), time.time()
    if rc == "0":
        detail = "binary packages only, nothing compiled"
    elif rc is None:
        # what the hour was spent on: counts from the log, the last package, the cause if the log has one
        full = save_log(m, n)
        src = re.findall(r"^>>> Emerging \(\d+ of \d+\) (\S+?)(?:::\S+)?\s*$", full, re.M)
        nbin = len(re.findall(r"^>>> Emerging binary \(", full, re.M))
        last = re.findall(r"^>>> (?:Emerging|Installing)[^\n]*$", full, re.M)
        detail = (f"no result in {int(time.time() - t0)} s ({why}); {nbin} binary merges, source builds: {', '.join(src[:8]) or 'none'}; "
                  f"last: {last[-1][:90] if last else 'none'}; {explain(full) or 'no recognised cause'} [full log: {n.name}-newest-packages.log]")
    else:
        full = save_log(m, n)
        detail = f"{explain(full) or 'no recognised cause'} [rc={rc}; full log: {n.name}-newest-packages.log] " + (out or "")[-120:].replace("\n", " | ")
    m.check(f"{n.name}:newest-packages", rc == "0", detail)
    for unit in ("horcrux-api",):          # the daemon that was started from the image's package must run the new one
        if n.unit_active(unit):
            n.restart_unit(unit)
            n.wait_for_unit(unit, 300)


def _last_resolution(log):
    """the text of the LAST dependency calculation: three passes run one after the other and only the last one decides the result"""
    i = log.rfind("Calculating dependencies")
    return log[i:] if i >= 0 else log


def explain(log, limit=330):
    """Why a binary-only update stopped, in one line: the package that has no matching binary, the cause, and what pulled it in.

    Causes (Portage's own words, read from the log):
      USE      the binary of that version exists but was built with other USE ("Change USE: +X", "use flag configuration mismatch"):
               the binhost lane builds the wrong USE for this edition
      NO-BINARY  no binary of that package at all for this version yet ("there are no binary packages to satisfy"): the tree is ahead of the binhost
      BLOCKED / CIRCLE / SLOT  the plan itself is impossible (a blocker, a dependency circle, two versions of one slot)
    Returns None when the log has no recognisable reason (the caller then says so and keeps the log)."""
    t = _last_resolution(log)
    chain = re.findall(r'\(dependency required by "([^"]+)"', t)
    chain = [re.sub(r"::\S+", "", c).strip() for c in chain]
    who = ""
    if chain:
        top = [c for c in chain if c not in ("@world", "@selected")]
        who = " <- ".join(top[:3]) + (" <- ..." if len(top) > 3 else "")
        who = f"; pulled in by {who}" if who else ""
    m = re.search(r'there are no ebuilds built with USE flags to satisfy "([^"]+)"', t)
    if m:
        pk = re.search(r"^- (\S+?)::\S+ \(Change USE: ([^)]*)\)", t, re.M)
        if pk:
            return _cut(f"USE: {pk.group(1)} has no binary with this machine's USE (the stores' build needs {pk.group(2)}); wanted as {m.group(1)}{who}", limit)
        return _cut(f"USE: no binary with this machine's USE for {m.group(1)}{who}", limit)
    m = re.search(r'All binary packages that could satisfy "([^"]+)" have been masked\.(.*?)(?:\n\n|\Z)', t, re.S)
    if m:
        why = re.search(r"^- (\S+?)::\S+ \(masked by: ([^)]*)\)", m.group(2), re.M)
        if why:
            c = "USE" if "use flag" in why.group(2) else "MASKED"
            return _cut(f"{c}: {why.group(1)} binary is masked by {why.group(2)}{who}", limit)
        return _cut(f"MASKED: every binary of {m.group(1)} is masked{who}", limit)
    m = re.search(r'there are no binary packages to satisfy "([^"]+)"', t)
    if m:
        return _cut(f"NO-BINARY: the binhost has no binary for {m.group(1)} yet (the tree is ahead of it){who}", limit)
    m = re.search(r"^!!! The ebuild selected to satisfy \"([^\"]+)\" has unmet requirements", t, re.M)
    if m:
        return _cut(f"USE: {m.group(1)} needs other USE than this machine has{who}", limit)
    if re.search(r"circular dependenc", t, re.I):
        return _cut("CIRCLE: a dependency circle in the plan: " + (re.search(r"\(([^()\n]*)\)[^\n]*circular", t, re.I) or re.search(r"(\S+/\S+)", t)).group(1), limit)
    if "Multiple package instances within a single package slot" in t:
        return _cut("SLOT: two versions of one package slot were pulled into the plan" + who, limit)
    m = re.search(r"^\[blocks \w+\s*\] (\S+) \(\"([^\"]+)\" is (?:soft |hard )?blocking ([^)]+)\)", t, re.M)
    if m:
        return _cut(f"BLOCKED: {m.group(2)} blocks {m.group(3)}", limit)
    return None


def explain_update(log, limit=330):
    """Why the NORMAL update (`emerge -uUND @world`, packages allowed) failed, and what it built from source on the way.

    A person with an old install sees this as a long compile followed by an error: name the package that failed (phase) and the
    packages that were compiled because no binary matched.  Falls back to explain() for a refused plan."""
    built = []
    for pk in re.findall(r"^>>> Emerging \(\d+ of \d+\) (\S+?)(?:::\S+)?\s*$", log, re.M):
        if pk not in built:
            built.append(pk)
    compiled = built  # a binary merge prints '>>> Emerging binary (n of m)', which does not match above
    failed = re.findall(r"\* ERROR: (\S+?)(?:::\S+)? failed \((\w+) phase\)", log)
    msg = None
    if failed:
        pk, phase = failed[-1]
        extra = ""
        cf = re.search(r"^.*(?:configure|meson).*?(?:ERROR|Dependency[^\n]*not found)[^\n]*$", log, re.M)
        if cf:
            extra = ": " + cf.group(0).strip()[:110]
        msg = f"COMPILE-FAILED: {pk} failed in {phase} (built from source, no matching binary){extra}"
    else:
        msg = explain(log)
    if msg is None:
        return None
    if compiled:
        msg += f"; compiled from source: {', '.join(compiled[:6])}" + (" ..." if len(compiled) > 6 else "")
    return _cut(msg, limit)


def _cut(text, limit):
    return text if len(text) <= limit else text[: limit - 3] + "..."


def save_log(m, n):
    """the whole update log next to result.json (the run's artifact): the red line only has room for the last few lines"""
    import os
    try:
        dst = os.path.join(m.out, f"{n.name}-newest-packages.log")
        n.get_file(LOG, dst)
        return open(dst, errors="replace").read()
    except Exception as e:           # evidence only, never the reason for a red
        return f"(log not saved: {e})"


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
