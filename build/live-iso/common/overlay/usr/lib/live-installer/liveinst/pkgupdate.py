"""Bring the new system up to the newest packages of its update track DURING the installation (binary packages only).

Why: a new image is built only for a collection of image changes, about once a week (docs/ISO-BUILDS.md). Everything else (every package, the product's
own program) reaches people as a package from the signed binhost, so a freshly installed system must not stay on the image's package set: nobody who
downloads may end up with old software.

What it does (stage `pkgupdate`, after the machine profile, before the boot loader so a newer kernel is the one that gets booted):
  1. probe the binhost (network or not). No network = the install keeps the image's package set and says so at the end (offline install works).
  2. fetch the Gentoo tree snapshot (signature checked by emerge-webrsync) and apply the chosen track (`horcrux-update-policy apply` when the product has it)
  3. `emerge --usepkgonly --getbinpkg --binpkg-respect-use=y` of the packages that carry the Portage configuration (when the profile names them), then @world.
     --usepkgonly = never compiles anything; the binhost's binrepos.conf has verify-signature = true, so an unsigned or altered package is refused.
  4. write the outcome to <target>/var/lib/live-installer/package-update.json and show it on the last screen / in AUTOINSTALL-PACKAGES

A failure never fails the install: the system stays what the image holds, and the last screen says what happened and which version is installed.
Profile keys (all optional):  update_packages = true|false (default true)   update_config_first = ["cat/pkg", ...]   update_version_atoms = ["cat/pkg", ...]
Answer file:  [update] packages = "yes" | "no"   (no = keep the image's packages; the installed system's own updater does it later)
"""
import json
import glob
import os
import re
import shutil
import subprocess
import time
import urllib.request

BINHOST = os.environ.get("LIVEINST_BINHOST", "https://binhost.errant.solutions")
RESULT_REL = "var/lib/live-installer/package-update.json"
PROBE_TIMEOUT = 20
FRESH_TREE_S = 6 * 3600          # a Gentoo tree snapshot younger than this is not fetched again

STATUS_TEXT = {"updated": "updated", "current": "already current", "offline": "NOT updated (no network)", "failed": "NOT updated (error)",
               "skipped": "NOT updated (turned off)", "later": "NOT updated yet (left for the installed system)"}
# emerge lines: ">>> Installing (3 of 17) cat/pkg-1.2::repo", ">>> Emerging binary (3 of 17) ..."
PROGRESS_RE = re.compile(r">>> (?:Installing|Emerging(?: binary)?) \((\d+) of (\d+)\) (\S+)")
BINARY_LINE_RE = re.compile(r"^\[binary\s+[A-Za-z ]*\]\s+(\S+)")
SOURCE_LINE_RE = re.compile(r"^\[ebuild\s+[A-Za-z ]*\]\s+(\S+)")


def wanted(c, profile=None):
    """True unless the answer file / profile turned the update off"""
    v = str(c.get("update_packages", "") or "").strip().lower()
    if v in ("no", "false", "0", "off"):
        return False
    if v in ("yes", "true", "1", "on"):
        return True
    return bool((profile or {}).get("update_packages", True))


def from_answers(c, a):
    u = a.get("update", {}) or {}
    v = u.get("packages", "")
    c["update_packages"] = ("yes" if v is True else "no" if v is False else str(v)).strip().lower() if v != "" else ""


def problem(c):
    v = str(c.get("update_packages", "") or "").lower()
    return None if v in ("", "yes", "no") else f"update packages {v!r}: yes or no"


def binhost_reachable(url=None, timeout=PROBE_TIMEOUT):
    """(ok, detail): the binhost answers (its public signing key is the smallest file that must exist)"""
    url = (url or BINHOST).rstrip("/") + "/ctg-binhost.asc"
    try:
        req = urllib.request.Request(url, method="HEAD", headers={"User-Agent": "live-installer"})
        with urllib.request.urlopen(req, timeout=timeout) as r:
            return (200 <= r.status < 300), f"HTTP {r.status}"
    except Exception as e:   # noqa: DNS, timeout, TLS, HTTP error: all mean "not usable now"
        return False, f"{type(e).__name__}: {e}"


def emerge_args(extra=()):
    """the one place that decides how packages are installed: binary only (no compiling), signature-checked index, USE-matching, no questions.
    --rebuilt-binaries=n: --usepkgonly turns on "replace an installed package by a binary of the SAME version that was only rebuilt" (BUILD_TIME
    newer). The official binhost rebuilds packages all the time, so on a fresh image that meant 204 to 214 reinstalls of glibc, perl, bash,
    openssl ... (run 64429: 5 hours on a small ARM guest) for no change a user could see. Version, slot and USE changes are still merged."""
    return ["--update", "--newuse", "--changed-use", "--deep", "--with-bdeps=n", "--usepkgonly", "--rebuilt-binaries=n", "--getbinpkg", "--binpkg-respect-use=y",
            "--quiet-build=y", "--ask=n", "--color=n", "--nospinner", "--keep-going=n", *extra]


def parse_plan(text):
    """emerge -p output -> (binary cpvs, source cpvs). Any source line means the plan is not binary-only (cannot happen with --usepkgonly; checked anyway)."""
    binary, source = [], []
    for ln in text.splitlines():
        m = BINARY_LINE_RE.match(ln)
        if m:
            binary.append(m.group(1))
            continue
        m = SOURCE_LINE_RE.match(ln)
        if m:
            source.append(m.group(1))
    return binary, source


def progress_of(line):
    """(done, total, cpv) from an emerge progress line, else None"""
    m = PROGRESS_RE.search(line)
    return (int(m.group(1)), int(m.group(2)), m.group(3)) if m else None


def reason_of(text, limit=300):
    """the plain reason out of a failed emerge: the lines that say why, not the merge list"""
    keep = [l.strip() for l in text.splitlines() if re.search(r"!!!|ERROR|error:|masked|no binary|cannot|could not|conflict|signature|GPG|BAD", l, re.I)
            and not l.startswith(("[binary", "[ebuild"))]
    msg = " | ".join(dict.fromkeys(keep))[:limit] or (text.strip().splitlines() or ["no output"])[-1][:limit]
    return msg


def image_info(root="/"):
    """(version, build date) of the image the installer runs from (os-release VERSION_ID / BUILD_ID)"""
    for p in ("etc/os-release", "usr/lib/os-release"):
        try:
            with open(os.path.join(root, p)) as f:
                kv = dict(l.rstrip("\n").split("=", 1) for l in f if "=" in l)
        except OSError:
            continue
        g = lambda k: kv.get(k, "").strip().strip('"')
        return g("VERSION_ID") or g("VERSION"), g("BUILD_ID")
    return "", ""


def result_text(r):
    """one honest sentence for the last screen"""
    st = r.get("status", "skipped")
    ver = r.get("installed_version") or "unknown"
    img = r.get("image_build") or "unknown date"
    if st == "updated":
        return (f"Updated to the newest {r.get('track') or 'stable'} packages during the install ({r.get('packages', 0)} binary packages, signatures checked). "
                f"Installed: {ver}.")
    if st == "current":
        return f"The packages were already the newest {r.get('track') or 'stable'} ones. Installed: {ver}."
    why = {"offline": "there was no network", "failed": "the update did not work", "skipped": "the update was turned off for this install",
           "later": "the download was skipped" + (f" ({r['reason']})" if r.get("reason") else "")}.get(st, st)
    tail = f" Reason: {r['reason']}." if r.get("reason") and st == "failed" else ""
    if st == "later":
        return (f"NOT updated yet: {why}. This system has the packages of the installation image ({img}), installed: {ver}. The installed system "
                f"fetches the newest packages by itself as soon as it has a network (nothing is lost; to do it at once: run the updater).")
    return (f"NOT updated: {why}. This system has the packages of the installation image ({img}), installed: {ver}.{tail} "
            f"It updates itself from the binhost as soon as it is online (or run the updater by hand once)."
            + (f" The hardware packages for this machine ({r['machine_skipped']}) were not installed either; the first update adds them." if r.get("machine_skipped") else ""))


def unclaim(inst):
    """a file two packages list in their CONTENTS belongs to the one that owns it now: baselayout's upgrade UNMERGED the old baselayout's entry for
    /usr/lib/os-release and took the file away from sys-apps/horcrux-release (found by the install test, which reports a missing owned file).
    Before the update the old owner's entry is dropped from its database. Profile key update_unclaim = [["usr/lib/os-release", "sys-apps/baselayout", "sys-apps/horcrux-release"]]."""
    db = os.path.join(inst.target, "var/db/pkg")
    for rel, old, new in (inst.p.get("update_unclaim") or []):
        want = re.compile(r"^(obj|sym) /" + re.escape(rel) + r"( |$)")
        new_has = any(want.match(l) for f in glob.glob(os.path.join(db, new.split("/")[0], new.split("/")[1] + "-[0-9]*", "CONTENTS")) for l in _lines(f))
        if not new_has:
            continue
        for f in glob.glob(os.path.join(db, old.split("/")[0], old.split("/")[1] + "-[0-9]*", "CONTENTS")):
            ls = _lines(f)
            keep = [l for l in ls if not want.match(l)]
            if len(keep) != len(ls):
                with open(f, "w") as fh:
                    fh.writelines(keep)
                inst.log(f"package update: /{rel} belongs to {new}: removed from the database entry of {old} (its upgrade would delete the file)")


def _lines(path):
    try:
        with open(path, errors="replace") as fh:
            return fh.readlines()
    except OSError:
        return []


def done_rows(c):
    r = c.get("_pkg_update")
    rows = [("Packages", result_text(r))] if r else []
    if c.get("_profile_deferred"):
        rows.append(("Machine profile", "Its packages were already on the image, so nothing was downloaded during the install. The installed system "
                                        "fetches the Gentoo tree and updates the packages by itself at its first start, as soon as it has a network."))
    return rows


def done_warning(c):
    """a line for the warning style on the last screen when the system did NOT get the newest packages"""
    r = c.get("_pkg_update")
    return result_text(r) if r and r.get("status") in ("offline", "failed", "later") else ""


def plan(c, profile=None):
    if not wanted(c, profile):
        return ["Keep the packages of the installation image (package update during install turned off)"]
    return ["With a network: update the new system to the newest packages of its track (binary packages only, signatures checked, nothing is compiled); "
            "without: keep the image's packages and say so at the end"]


def _chroot(inst, cmd, line_cb=None, env=None):
    return inst.run(cmd, chroot=True, check=False, line_cb=line_cb, env=env)


class Later(Exception):
    """the person skipped an optional download: the installed system does it"""


def target_mirrors(inst):
    """GENTOO_MIRRORS of the new system's make.conf first, then the built-in list"""
    cfg = ""
    try:
        m = re.search(r'^\s*GENTOO_MIRRORS\s*=\s*["\']([^"\']*)["\']', open(os.path.join(inst.target, "etc/portage/make.conf")).read(), re.M)
        cfg = m.group(1) if m else ""
    except OSError:
        pass
    from . import dlwait
    return dlwait.engine().gentoo_mirrors(cfg)


def _chroot_net(inst, kind, cmd, line_cb=None, env=None, stream=True, what=None, unknown="fatal", ok_text=(), cleanup=None):
    """_chroot for a command that downloads (kind: 'webrsync' | 'pretend' | 'emerge'): a missing network, a server that answers 5xx or hangs and a
    file that arrives cut short are waited out with growing pauses and the next mirror, shown on the progress line, with no time limit; the person
    may skip (Later) or cancel (InstallError). Returns the exit status of the last try; inst._dl_error holds the engine's message when it gave up.
    stream: every line goes to line_cb at once (a long install shows its progress); False: only the last try's lines, after it (a plan is parsed)."""
    from . import dlwait, system
    E = dlwait.engine()
    what = what or {"webrsync": "Gentoo tree snapshot", "pretend": "binary package index", "emerge": "binary packages"}[kind]
    last = {"rc": 0, "text": ""}
    inst._dl_error = ""

    def attempt(m):
        buf = []

        def cb(l):
            buf.append(l)
            if stream:
                (line_cb or inst.log)(l)
        inst.watch_idle = (E.DL_IDLE_S if not os.environ.get("HORCRUX_DL_IDLE") else float(os.environ["HORCRUX_DL_IDLE"]),
                           [os.path.join(inst.target, d) for d in ("var/cache/distfiles", "var/cache/binpkgs", "var/cache/binhost", "var/tmp")])
        try:
            rc = inst.run(cmd, chroot=True, check=False, line_cb=cb, env={**(env or {}), **({"GENTOO_MIRRORS": m} if m else {})})
        finally:
            inst.watch_idle = None
        text = "".join(buf)
        if rc in (-9, 137):
            text += "\nno data for a long time: the server hangs (timed out)\n"
        last["rc"], last["text"] = rc, text
        for l in text.splitlines():
            if l.startswith("DOWNLOAD-WAIT"):
                dlwait.show(inst, 88, l)
        if kind == "pretend":
            return not E.BINHOST_FETCH_FAIL.search(text), text
        return rc == 0 or any(t in text for t in ok_text), text
    try:
        E.retry_download(what, attempt, target_mirrors(inst) if kind != "pretend" else (), False, lambda s: (inst.log(s), dlwait.show(inst, 88, s)),
                         cleanup=cleanup, unknown=unknown)
    except E.DownloadSkipped:
        raise Later(what)
    except E.DownloadCancelled as e:
        raise system.InstallError("installation cancelled while waiting for the network: " + str(e))
    except E.DownloadError as e:
        if not (e.kind == "failed" and unknown == "fatal"):         # a real error of emerge keeps its own words (reason_of)
            inst._dl_error = str(e)
        if last["rc"] == 0:
            last["rc"] = 1
    if not stream and line_cb:
        for l in last["text"].splitlines(True):
            line_cb(l)
    return last["rc"]


def default_route_wait(inst, probe_fn):
    """(ok, detail) of the binhost probe. Without a default route it gives the network ROUTE_GRACE_S seconds (DHCP may still be starting) and then
    says offline, as before (an offline install is supported). WITH a route the address is simply not answering (a bad minute on the line, a mirror
    that is down): it waits with growing pauses and no time limit; the person may skip (Later) or cancel."""
    from . import dlwait, system
    E = dlwait.engine()
    ok, detail = probe_fn()
    if ok:
        return ok, detail
    t0, state = E._now(), {"d": detail}

    def attempt(_m):
        if not dlwait.default_route() and E._now() - t0 > dlwait.ROUTE_GRACE_S:
            raise _Offline()
        ok2, d2 = probe_fn()
        state["d"] = d2
        return ok2, f"{d2} ({BINHOST})"
    try:
        E.retry_download("package update: the binhost", attempt, (), False, lambda s: (inst.log(s), dlwait.show(inst, 88, s)), address=BINHOST + "/ctg-binhost.asc",
                         unknown="network")
    except _Offline:
        return False, state["d"]
    except E.DownloadSkipped:
        raise Later("the binhost")
    except E.DownloadCancelled as e:
        raise system.InstallError("installation cancelled while waiting for the network: " + str(e))
    return True, ""


class _Offline(Exception):
    pass


def _version(inst, atoms):
    out = []
    for a in atoms:
        buf = []
        _chroot(inst, ["portageq", "best_version", "/", a], line_cb=buf.append)
        v = "".join(buf).strip().splitlines()
        v = v[-1].strip() if v else ""
        if v and "/" in v and not v.startswith(("!", "Traceback")):
            out.append(v.split("/", 1)[1])
    return ", ".join(out)


def _write_result(inst, r):
    T = inst.target
    try:
        os.makedirs(os.path.dirname(os.path.join(T, RESULT_REL)), exist_ok=True)
        with open(os.path.join(T, RESULT_REL), "w") as f:
            json.dump(r, f, indent=1, sort_keys=True)
            f.write("\n")
    except OSError as e:
        inst.log(f"warning: could not write {RESULT_REL}: {e}")


def run(inst, probe=None, root="/"):
    """the stage. Never raises for an update problem; returns (and stores in inst.c['_pkg_update'] and in the target) the result dict."""
    c, p = inst.c, inst.p
    track = c.get("update_track") or c.get("update_channel") or "stable"
    img_ver, img_build = image_info(root)
    from . import updpolicy
    track = updpolicy.resolve_track(track, img_ver)
    r = {"status": "skipped", "track": track, "image_version": img_ver, "image_build": img_build, "started": int(time.time()), "packages": 0,
         "installed_version": "", "reason": "", "binhost": BINHOST}
    atoms = list(p.get("update_version_atoms") or [])

    def finish(status, reason=""):
        r.update(status=status, reason=reason, finished=int(time.time()), machine_skipped=getattr(inst, "machine_skipped", ""))
        r["installed_version"] = _version(inst, atoms) if atoms and os.path.isdir(inst.target) else ""
        c["_pkg_update"] = r
        _write_result(inst, r)
        inst.log("package update: " + result_text(r))
        return r

    if not wanted(c, p):
        inst.prog(89, "Package update: turned off")
        return finish("skipped", "turned off")
    inst.prog(88, "Package update: looking for the binhost")
    try:
        if probe is None:
            ok, detail = default_route_wait(inst, binhost_reachable)      # a configured network that does not answer is waited for, not given up on
        else:
            ok, detail = probe()
    except Later as e:
        inst.log(f"package update: skipped while waiting for {e}")
        return finish("later", f"skipped while waiting for {e}")
    if not ok:
        inst.log(f"package update: binhost not reachable ({detail})")
        return finish("offline", detail)
    T = inst.target
    if probe is None:
        # the live clock can be days/months off (no RTC battery, never synced): the tree snapshot is named by DATE and TLS checks need a true clock.
        # rtc.sync steps the live clock from a verified source and writes the hardware clock (it runs again at the end of the install; harmless twice)
        try:
            from . import rtc
            rtc.sync(inst.log)
        except Exception as e:   # noqa: never fail the install over the clock
            inst.log(f"package update: clock check skipped ({e})")
    if os.path.exists("/etc/resolv.conf"):
        try:
            shutil.copy("/etc/resolv.conf", f"{T}/etc/resolv.conf")
        except OSError:
            pass
    # 1. tree snapshot (needed to resolve), signature checked by emerge-webrsync (gemato + the Gentoo release key shipped in the image)
    ts = f"{T}/var/db/repos/gentoo/metadata/timestamp.chk"
    if not (os.path.exists(ts) and time.time() - os.path.getmtime(ts) < FRESH_TREE_S):
        inst.prog(88, "Package update: fetching the package tree")
        # plain emerge-webrsync: Portage's own default is sync-webrsync-verify-signature = yes, verified by gemato against /usr/share/openpgp-keys/gentoo-release.asc
        # (the deprecated FEATURES=webrsync-gpg needs a hand-made PORTAGE_GPG_DIR keyring and failed on Patronus)
        # rsync first: the daily webrsync snapshot is up to two days behind the binhost, and a tree older than the binary packages makes Portage "downgrade"
        # to the newest version it still sees (run 66471: gentoo-kernel-bin 6.18.71_p1 installed from the binhost, 6.18.68 the best version in the snapshot).
        # rsync is verified by gemato against the same release key; where rsync is blocked, the snapshot is the fallback.
        try:
            rc = _chroot(inst, ["emerge", "--sync", "-q", "gentoo"])
            if rc != 0:
                def drop_partial():
                    for g in ("gentoo-*.tar.xz*", "portage-*.tar.xz*", "gentoo-*.tar.bz2*"):
                        for f in glob.glob(os.path.join(T, "var/cache/distfiles", g)):
                            try:
                                os.remove(f)
                            except OSError:
                                pass
                rc = _chroot_net(inst, "webrsync", ["emerge-webrsync", "-q"], what="Gentoo tree snapshot", unknown="probe", cleanup=drop_partial,
                                 ok_text=("local timestamp is newer", "local timestamp is possibly identical"))
        except Later as e:
            inst.log(f"package update: skipped while waiting for the {e}")
            return finish("later", f"skipped while waiting for the {e}")
        if rc != 0 and not os.path.exists(f"{T}/var/db/repos/gentoo/profiles/categories"):
            return finish("failed", (getattr(inst, "_dl_error", "") or "the signed package tree could not be fetched"))
    # 2. the chosen track (Horcrux: a Portage mask written from the track; Patronus has none)
    if os.path.exists(f"{T}/usr/sbin/horcrux-update-policy"):
        rc = _chroot(inst, ["/usr/sbin/horcrux-update-policy", "apply"])
        if rc != 0:
            inst.log("package update: warning: the update track could not be applied; the default track is used")
    unclaim(inst)
    # 3. plan first: with --usepkgonly a missing binary is a resolution error, so nothing is half done
    first = [a for a in (p.get("update_config_first") or [])]
    steps = []
    if first:
        installed = [a for a in first if _chroot(inst, ["portageq", "has_version", "/", a]) == 0]
        if installed:
            steps.append(("configuration packages", ["--oneshot", *installed]))
    steps.append(("all packages", ["@world"]))
    # a new SLOT (python 3.13 -> 3.14 on Patronus) only becomes installable once the first pass changed PYTHON_TARGETS & co: look again, binary only, at most 3 passes
    steps.append(("all packages (second pass)", ["@world"]))
    steps.append(("all packages (third pass)", ["@world"]))
    total_pk, seen = 0, set()
    for name, args in steps:
        buf = []
        try:
            rc = _chroot_net(inst, "pretend", ["emerge", "-p", *emerge_args(), *args], line_cb=buf.append, stream=False, unknown="fatal")
        except Later as e:
            return finish("later", f"skipped while waiting for the {e}")
        text = "".join(buf)
        binary, source = parse_plan(text)
        if rc != 0:
            return finish("failed", f"{name}: " + (getattr(inst, "_dl_error", "") or reason_of(text)))
        if source:
            return finish("failed", f"{name}: would compile {', '.join(source[:3])}; nothing was installed")
        if not binary:
            inst.log(f"package update: {name}: nothing to update")
            continue
        n = len(binary)
        inst.prog(89, f"Package update: {n} packages")

        def line(l, _n=n):
            inst.log(l)
            pg = progress_of(l)
            if pg:
                inst.prog(89, f"Package update ({pg[0]} of {pg[1]}): {pg[2].split('::')[0]}")
        try:
            rc = _chroot_net(inst, "emerge", ["emerge", *emerge_args(), *args], line_cb=line, unknown="fatal")
        except Later as e:
            seen.update(binary[:0])
            return finish("later", f"skipped while waiting for the {e}" + (f"; the packages before it are installed" if seen else ""))
        if rc != 0:
            return finish("failed", f"{name}: " + (getattr(inst, "_dl_error", "") or "the install of the binary packages stopped") + "; the packages before it are installed")
        seen.update(binary)
        total_pk = len(seen)
    r["packages"] = total_pk
    inst.prog(89, "Package update: done")
    return finish("updated" if total_pk else "current")
