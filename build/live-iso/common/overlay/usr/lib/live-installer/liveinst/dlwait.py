"""The installer's side of the downloads that do not give up (the engine is horcrux_profile.retry_download).

Every download of the installer goes through one retry loop (growing pauses 5 s .. 5 min, the next mirror each time, the wait shown, no total
time limit while the network is away). The downloads, all of them:

  tree snapshot      emerge --sync / emerge-webrsync          (pkgupdate.py, horcrux_profile.apply)   required for a first start that needs packages
  overlays           emaint sync -r <repo>                    (horcrux_profile.apply)                  required only when the image has no copy
  binary packages    emerge --getbinpkg / --fetchonly         (horcrux_profile.apply, kernel_transaction, pkgupdate.py)
  binhost indexes    Packages of each [binrepo]               (emerge -p, machineprofile.kernel_preflight)
  signing keys       getuto / the binhost key (ctg-binhost.asc) (emerge, pkgupdate.binhost_reachable)
  profile layers     the machine profile bundle (https) and the answer file (https)   (machineprofile.fetch, system.find_answer_file)

The person at the machine can skip what is optional and cancel the rest: request(inst, "skip" | "cancel") creates the control file that the waiting
loop looks at (the GUI button, the text screen key and `touch /run/horcrux-download/skip` all end up here).
"""
import os
import time

CONTROL = "/run/horcrux-download"
ROUTE_GRACE_S = 120           # no default route at all for this long = an offline install (supported: the image's packages are kept)


def engine():
    """horcrux_profile.py loaded once (it owns the retry loop: the same file runs inside the new system)"""
    global _E
    if _E is None:
        from . import machineprofile
        _E = machineprofile._engine()
    return _E


_E = None


def control_dirs(inst=None):
    out = [CONTROL]
    t = getattr(inst, "target", None)
    if t:
        out.append(os.path.join(t, CONTROL.lstrip("/")))
    return out


def request(inst, action):
    """what the screens call: 'skip' (give up this optional download, the installed system does it later) or 'cancel' (stop the installation)"""
    assert action in ("skip", "cancel")
    for d in control_dirs(inst):
        try:
            os.makedirs(d, exist_ok=True)
            open(os.path.join(d, action), "w").close()
        except OSError:
            pass


def clear(inst=None):
    for d in control_dirs(inst):
        for a in ("skip", "cancel"):
            try:
                os.remove(os.path.join(d, a))
            except OSError:
                pass


def default_route():
    """True when the machine has a default route (IPv4 or IPv6): a network is configured, so a failing download is a bad minute on the line"""
    try:
        for l in open("/proc/net/route").read().splitlines()[1:]:
            f = l.split()
            if len(f) > 3 and f[1] == "00000000" and int(f[3], 16) & 2:
                return True
    except (OSError, ValueError):
        pass
    try:
        for l in open("/proc/net/ipv6_route").read().splitlines():
            f = l.split()
            if len(f) > 9 and f[0] == "0" * 32 and f[1] == "00" and not f[9].startswith("lo") and int(f[8], 16) & 1:
                return True
    except (OSError, ValueError):
        pass
    return False


def line_cb(inst, pct, sink=None):
    """a line callback for inst.run: logs the line and shows DOWNLOAD-WAIT lines as the progress text (what it waits for, why, for how long)"""
    def cb(line):
        s = line.rstrip("\n")
        if sink is not None:
            sink.append(line)
        inst.log(s)
        if s.startswith("DOWNLOAD-WAIT"):
            show(inst, pct, s)
    return cb


def show(inst, pct, s):
    note = s[len("DOWNLOAD-WAIT"):].strip()
    try:
        inst.prog(pct, "Waiting for the network: " + note[:160])
    except Exception:       # noqa - a display problem never stops the wait
        pass


def failed_message(lines):
    """the DOWNLOAD-FAILED line the engine printed (what, address, reason, what to do), or ''"""
    for l in reversed(lines):
        if l.startswith("DOWNLOAD-FAILED "):
            return l[len("DOWNLOAD-FAILED "):].strip()
    return ""


def wait_for(inst, what, attempt, pct, address="", required=True, mirrors=(), unknown="network", cleanup=None):
    """retry attempt(mirror) -> (ok, text) on the live system with the installer's log and progress line. Raises the engine's DownloadError."""
    E = engine()
    return E.retry_download(what, attempt, mirrors, required, lambda s: (inst.log(s), show(inst, pct, s) if s.startswith("DOWNLOAD-WAIT") else None),
                            address=address, cleanup=cleanup, unknown=unknown)
