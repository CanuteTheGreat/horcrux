#!/usr/bin/env python3
"""Real-phone lane for Android apps (HXPL_APP=horcrux|ssherpa|etphonehome|justthetip; default horcrux).

Per app (apps.py): the repo and branch, the packages it may touch on the phone, the paths that trigger a run, the build
script that runs on the build host, the scenarios of a main run and of a release run (Play universal APK), and a driver
module (drv_<app>.py) for what is on the other side of the phone. ONE phone lock (with-ssherpa-phone) and ONE
Phone.snapshot/restore/verify serve all of them. Below, the Horcrux Console as the example:


The same checks as hx_console_android_e2e.py (plus the soak: rotations, display-size changes, print
round trips) on the dedicated test phone (Samsung SM-N986U on the lane host USB), after every change to the
app or the console on main and before each release with the app exactly as users get it (Play's universal
APK). Where things run:

  rw-man-02 (build host)   builds the APKs, the node binary and the test images (build.sh), runs the Horcrux
                           test node in a throwaway container (node-host.sh). Nothing there is exposed.
  the lane host              only installs and drives the phone: takes the phone lock (with-ssherpa-phone),
                           opens an ssh tunnel to the node and a socat bridge that accepts ONLY the phone's
                           address, runs the e2e/soak scripts, puts the phone back as it was.
  phone (Wi-Fi, home LAN)  https://<lane host's LAN address>:<port> -> socat -> ssh tunnel -> the node.
                           All traffic is TCP: the console media goes over TURN over TLS on that one port.

Waiting is not failing: a phone that is busy (lock held), missing or unpowered, a build that is still
running, a node that did not start, an adb hiccup: all of that ends as outcome "waiting" or "inconclusive"
and is retried by the next timer tick; the commit status stays "pending". Only a check of the e2e/soak that
ran and failed ("FAIL ..." lines) is outcome "fail" (commit status "failure").

  lane.py tick                      timer entry: newest relevant main commit and newest Play version not yet tested
  lane.py run --sha SHA             one main commit (build on rw-man, then the phone)
  lane.py run --play-vc N           Play's universal APK of versionCode N (release gate)
  lane.py run --bundle DIR ...      a bundle already on the node host (analysis runs)
  lane.py status                    last result per target, what waits and why
  lane.py _drive JOBFILE            (internal) runs inside the phone lock
"""
import argparse
import datetime
import fcntl
import glob
import json
import os
import random
import re
import shlex
import string
import subprocess
import sys
import time
import urllib.request

HOME = os.path.expanduser("~")
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
if __name__ == "__main__":
    sys.modules.setdefault("lane", sys.modules["__main__"])     # the drivers `import lane`: one copy of the module, not two
from apps import APPS   # noqa: E402  (per-app config: build, scenarios, packages, triggers)

APP_NAME = os.environ.get("HXPL_APP", "horcrux")
CFG = APPS[APP_NAME]
STATE = os.environ.get("HXPL_STATE", CFG["state"].replace("~", HOME))
WRAPPER = os.environ.get("HXPL_WRAPPER", f"{HOME}/.ctg/scripts/with-ssherpa-phone")   # ONE phone lock for all apps
SERIAL = os.environ.get("HXPL_SERIAL", "R5CR70PMMQR")
NODE_HOST = os.environ.get("HXPL_NODE_HOST", "rw-man-02")                               # the build host
RW = os.environ.get("HXPL_REMOTE_DIR", CFG["remote_dir"])
LAN_IP = os.environ.get("HXPL_LAN_IP", "")      # this host's LAN address the phone connects to; empty: the source address of the route to the phone
BRIDGE_PORT = int(os.environ.get("HXPL_BRIDGE_PORT", "2222"))   # the host's (package-managed) firewall already admits this TCP port from the LAN: never edit the firewall by hand
TUN_PORT = int(os.environ.get("HXPL_TUN_PORT", "18006"))        # loopback on the lane host and on the node host
REPO_URL = os.environ.get("HXPL_REPO_URL", CFG["repo_url"])
FORGEJO_API = "https://git.canutethegreat.com/api/v1/repos/" + CFG["forgejo_repo"]
PKGS = CFG["pkgs"]          # every package of the app the lane may touch (store first, then debug/test variants)
PKG = PKGS[0]
RELEVANT = CFG["relevant"]
# wrapper exit codes: 75 busy (lock held), 76 phone unavailable, 77 guard not running
WAITING_RC = {75: "phone busy (lock held by another job)", 76: "phone missing or unpowered", 77: "phone guard not running"}


class Infra(Exception):
    """The environment is not ready (node, server, bridge): the run is inconclusive and retried, never a code failure."""


def now():
    return datetime.datetime.now().astimezone().isoformat(timespec="seconds")


def sh(cmd, timeout=None, check=False, **kw):
    r = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout, **kw)
    if check and r.returncode:
        raise RuntimeError(f"{cmd[:3]} rc={r.returncode}: {(r.stderr or r.stdout)[-400:]}")
    return r


def ssh(cmd, timeout=None, check=False, **kw):
    return sh(["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=15", "-o", "ServerAliveInterval=30", NODE_HOST, cmd],
              timeout=timeout, check=check, **kw)


def jload(path, default):
    try:
        return json.load(open(path))
    except (OSError, ValueError):
        return default


def jsave(path, obj):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    tmp = path + ".tmp"
    json.dump(obj, open(tmp, "w"), indent=1)
    os.replace(tmp, path)


def log_line(msg):
    os.makedirs(STATE, exist_ok=True)
    with open(f"{STATE}/lane.log", "a") as f:
        f.write(f"{now()} {msg}\n")
    print(msg, flush=True)


# ------------------------------------------------------------------ classification (unit-tested)
def classify(rc, output, fail_rcs=()):
    """One scenario's verdict. 'pass'; 'fail' only when a check of the scripts ran and failed (a line
    starting with FAIL); everything else that ends non-zero (adb or ssh trouble, a tool that did not start,
    a timeout) is 'inconclusive': it says nothing about the code and is retried."""
    if rc == 0:
        return "pass", []
    fails = [l.strip() for l in output.splitlines() if l.startswith("FAIL ")]
    if not fails and rc in fail_rcs:      # a scenario script whose exit code means "the app failed the check" (not env trouble)
        tail = [l.strip() for l in output.splitlines() if l.strip()][-1:] or [""]
        fails = [f"FAIL scenario exited {rc}: {tail[0][:200]}"]
    # the e2e raises SystemExit("FAIL ...") for a missing screen element: that is a finding. Exceptions that
    # are only transport trouble print INFRA or a Python traceback without FAIL.
    return ("fail", fails) if fails else ("inconclusive", [])


def combine(outcomes):
    """Outcome of a whole run from its scenarios."""
    if any(o == "fail" for o in outcomes):
        return "fail"
    if any(o == "inconclusive" for o in outcomes):
        return "inconclusive"
    return "pass"


def relevant(paths):
    return any(re.search(p, f) for f in paths for p in RELEVANT)


def forgejo_state(outcome):
    """The commit status for an outcome. Waiting and inconclusive are never failure/error."""
    return {"pass": "success", "fail": "failure"}.get(outcome, "pending")


def wrapper_outcome(rc):
    """What the wrapper's exit code means for the lane (None: it ran the command)."""
    return ("waiting", WAITING_RC[rc]) if rc in WAITING_RC else None


# ------------------------------------------------------------------ git / status plumbing
def repo_dir():
    d = f"{STATE}/repo"
    if not os.path.isfile(f"{d}/HEAD"):          # a bare clone
        os.makedirs(STATE, exist_ok=True)
        sh(["rm", "-rf", d + ".tmp"])
        sh(["git", "clone", "-q", "--bare", REPO_URL, d + ".tmp"], check=True)
        os.rename(d + ".tmp", d)
    return d


def git(*a, check=True):
    return sh(["git", "--git-dir", repo_dir(), *a], check=check)


def main_sha():
    br = CFG["branch"]
    git("fetch", "-q", "origin", f"+refs/heads/{br}:refs/heads/{br}")
    return git("rev-parse", br).stdout.strip()


def changed_files(a, b):
    return git("diff", "--name-only", a, b).stdout.split()


def post_status(sha, outcome, desc, target=""):
    try:
        tok = next(l.split("=", 1)[1].strip().strip("\"'") for l in open(f"{HOME}/.ctg/state/forgejo.env")
                   if re.match(r"^(export )?FORGEJO_TOKEN=", l.replace("export ", "")))
    except (OSError, StopIteration):
        return
    body = json.dumps({"state": forgejo_state(outcome), "context": CFG["status_context"], "description": desc[:140], "target_url": target}).encode()
    req = urllib.request.Request(f"{FORGEJO_API}/statuses/{sha}", data=body, method="POST",
                                 headers={"Authorization": f"token {tok}", "Content-Type": "application/json"})
    try:
        urllib.request.urlopen(req, timeout=30).read()
    except Exception as e:      # a status is a courtesy, never a reason to fail
        log_line(f"status post failed: {e}")


# ------------------------------------------------------------------ build on the node host
def img_key(sha):
    """Cache key of the build inputs that change rarely (Horcrux: test images). Apps without such inputs: a constant."""
    paths = CFG.get("key_paths") or []
    if not paths:
        return "none"
    import hashlib
    parts = [git("rev-parse", f"{sha}:{p}").stdout.strip() for p in paths]
    return hashlib.sha256("".join(parts).encode()).hexdigest()[:16]


def ensure_bundle(sha):
    """Build (once per commit) on the node host. Returns the remote bundle dir, or raises RuntimeError."""
    s12 = sha[:12]
    out = f"{RW}/bundles/{s12}"
    if ssh(f"test -f {out}/DONE").returncode == 0:
        return out
    log_line(f"build {s12} on {NODE_HOST}")
    ssh(f"mkdir -p {RW}/src/{s12}" + (f" {os.path.dirname(CFG['build_lock'])}" if CFG.get("build_lock") else ""), check=True)
    arch = subprocess.Popen(["git", "--git-dir", repo_dir(), "archive", sha], stdout=subprocess.PIPE)
    r = subprocess.run(["ssh", "-o", "BatchMode=yes", NODE_HOST, f"rm -rf {RW}/src/{s12}/* && tar -x -C {RW}/src/{s12}"],
                       stdin=arch.stdout, capture_output=True, text=True)
    arch.wait()
    if r.returncode or arch.returncode:
        raise RuntimeError(f"could not ship the source: {r.stderr[-200:]}")
    # the lane's own scripts (not the app commit's: older commits do not have them)
    here = os.path.dirname(os.path.abspath(__file__))
    r = subprocess.run(["scp", "-q", "-o", "BatchMode=yes", *[f"{here}/{f}" for f in CFG["ship"]], f"{NODE_HOST}:{RW}/"],
                       capture_output=True, text=True)
    if r.returncode:
        raise RuntimeError(f"could not ship the lane scripts: {r.stderr[-200:]}")
    # detached on the host, polled here: an ssh drop never kills a half-done build
    lock = f"flock {CFG['build_lock']} " if CFG.get("build_lock") else ""     # one gradle/SDK cache shared by the Android apps: one build at a time
    unit = f"nohup {lock}bash {RW}/build.sh {RW} {s12} {img_key(sha)} > {RW}/build-{s12}.log 2>&1; echo $? > {RW}/build-{s12}.rc"
    ssh(f"rm -f {RW}/build-{s12}.rc; (setsid bash -c {shlex.quote(unit)} </dev/null >/dev/null 2>&1 &)", check=True)
    deadline = time.time() + int(os.environ.get("HXPL_BUILD_TIMEOUT", "10800"))
    while time.time() < deadline:
        time.sleep(30)
        r = ssh(f"cat {RW}/build-{s12}.rc 2>/dev/null", timeout=60)
        if r.returncode == 0 and r.stdout.strip():
            if r.stdout.strip() == "0" and ssh(f"test -f {out}/DONE").returncode == 0:
                return out
            tail = ssh(f"tail -5 {RW}/build-{s12}.log").stdout
            raise RuntimeError(f"build failed (rc {r.stdout.strip()}): {tail[-300:]}")
    raise RuntimeError("build did not finish in time")


# ------------------------------------------------------------------ the phone side (runs inside the lock)
SETTINGS = [("system", k) for k in ("screen_brightness", "screen_brightness_mode", "accelerometer_rotation", "user_rotation",
                                    "screen_off_timeout", "font_scale")] + \
           [("secure", "immersive_mode_confirmations")] + \
           [("global", k) for k in ("stay_on_while_plugged_in", "window_animation_scale", "transition_animation_scale", "animator_duration_scale",
                                    "airplane_mode_on", "wifi_on")]
SCRATCH_DIRS = ("/sdcard", "/data/local/tmp")     # whatever a run adds at the top level of these is removed again


class Phone:
    def __init__(self):
        self.base = ["adb", "-s", SERIAL]

    def adb(self, *a, timeout=60, check=False, binary=False):
        r = subprocess.run(self.base + list(a), capture_output=True, timeout=timeout)
        if check and r.returncode:
            raise RuntimeError(f"adb {' '.join(a[:3])} rc={r.returncode}: {r.stderr.decode(errors='replace')[-200:]}")
        return r.stdout if binary else r.stdout.decode(errors="replace").replace("\r", "")

    def sh(self, cmd, **kw):
        return self.adb("shell", cmd, **kw).strip()

    def snapshot_pkg(self, pkg):
        dump = self.adb("shell", "dumpsys", "package", pkg, timeout=90)
        g = lambda pat: (re.search(pat, dump) or [None, None])[1]
        return {"versionCode": g(r"versionCode=(\d+)"), "versionName": g(r"versionName=(\S+)"),
                "signature": g(r"signatures=PackageSignatures\{[^\[]*?signatures:\[([^\]]*)\]"),
                "installer": g(r"installerPackageName=(\S+)"),
                "paths": [l.split(":", 1)[1] for l in self.adb("shell", "pm", "path", pkg).split() if l.startswith("package:")]}

    def snapshot(self):
        d = {"settings": {}, "taken": now()}
        for ns, k in SETTINGS:
            d["settings"][f"{ns} {k}"] = self.sh(f"settings get {ns} {k}")
        d["night"] = self.sh("cmd uimode night")
        out = self.adb("shell", "wm", "size")
        m = re.search(r"Override size: (\d+x\d+)", out)
        d["wm_size_override"] = m.group(1) if m else None
        out = self.adb("shell", "wm", "density")
        m = re.search(r"Override density: (\d+)", out)
        d["wm_density_override"] = m.group(1) if m else None
        d["packages3"] = sorted(self.adb("shell", "pm", "list", "packages", "-3").split())
        d["disabled"] = sorted(self.adb("shell", "pm", "list", "packages", "-d").split())
        d["apps"] = {p: self.snapshot_pkg(p) for p in PKGS}
        d["app"] = d["apps"][PKG]
        d["awake"] = "mWakefulness=Awake" in self.adb("shell", "dumpsys", "power", timeout=60)
        d["scratch"] = {x: sorted(self.adb("shell", "ls", "-A", x).split()) for x in SCRATCH_DIRS}
        d["forward"] = sorted(self.adb("forward", "--list").split("\n"))
        d["reverse"] = sorted(self.adb("reverse", "--list").split("\n"))
        return d

    def pull_store_apk(self, snap):
        """Every installed package of the app (store version and debug variants), pulled once per versionCode+signature:
        the way back after the test builds. Returns {pkg: [apk files]}."""
        out = {}
        for pkg, a in (snap.get("apps") or {PKG: snap["app"]}).items():
            if not a["paths"]:
                continue
            d = f"{STATE}/store-apk/{a['versionCode']}-{(a['signature'] or 'x')[:12]}" if pkg == PKG else \
                f"{STATE}/store-apk/{pkg}-{a['versionCode']}-{(a['signature'] or 'x')[:12]}"
            if not os.path.isfile(f"{d}/DONE"):
                os.makedirs(d, exist_ok=True)
                for i, p in enumerate(a["paths"]):
                    self.adb("pull", p, f"{d}/{i:02d}-{os.path.basename(p)}", timeout=300, check=True)
                open(f"{d}/DONE", "w").write(now())
            out[pkg] = sorted(f"{d}/{f}" for f in os.listdir(d) if f.endswith(".apk"))
        return out

    def install(self, apks, installer=None):
        """adb install sometimes hangs (the streamed install never ends): cap it and try once more after an adb reconnect."""
        last = ""
        for attempt in (1, 2):
            try:
                inst = ["-i", installer] if installer else []     # a Play-distributed build checks that Play installed it
                if len(apks) == 1:
                    r = self.adb("install", "-r", "-g", "-t", *inst, apks[0], timeout=180)
                else:
                    r = self.adb("install-multiple", "-r", "-g", "-t", *inst, *apks, timeout=180)
            except subprocess.TimeoutExpired:
                r = "timeout"
                subprocess.run(["adb", "-s", SERIAL, "reconnect"], capture_output=True, timeout=30)
                time.sleep(5)
            if "Success" in r:
                return
            last = r
        raise RuntimeError(f"install failed: {last[-200:]}")

    def restore(self, snap, store_apks):
        """store_apks: {pkg: [apk files]} (an old-style plain list means the main package)."""
        notes = []
        if isinstance(store_apks, list) or store_apks is None:
            store_apks = {PKG: store_apks or []}
        apps = snap.get("apps") or {PKG: snap["app"]}
        # packages the owner had disabled stay disabled: an app update can switch a disabled system app (YouTube, Maps) back on while a
        # long run is in progress (seen after a Horcrux run); and one that is disabled now but was not before is enabled again
        now_off = {l for l in self.adb("shell", "pm", "list", "packages", "-d").split() if l.startswith("package:")}
        was_off = set(snap.get("disabled") or [])
        for line in sorted(now_off - was_off):
            self.adb("shell", "pm", "enable", "--user", "0", line[8:])
        for line in sorted(was_off - now_off):
            self.adb("shell", "pm", "disable-user", "--user", "0", line[8:])
        for pkg in PKGS:
            self.adb("shell", "am", "force-stop", pkg)
            self.adb("uninstall", pkg)
        self.adb("shell", "rm", "-f", "/sdcard/hxa-ui.xml")
        for pkg in PKGS:          # the store version first, then the debug variants that were there
            a = apps.get(pkg)
            if not a or not a["versionCode"]:
                continue
            files = store_apks.get(pkg)
            if not files:
                notes.append(f"no saved apk for {pkg}")
                continue
            args = ["-r", "-t", "-i", "com.android.vending"] if a.get("installer") == "com.android.vending" else ["-r", "-t"]
            cmd = ["install"] + args + files[:1] if len(files) == 1 else ["install-multiple"] + args + files
            r = self.adb(*cmd, timeout=300)
            if "Success" not in r:
                notes.append(f"reinstall of {pkg} failed: {r[-160:]}")
        for key, val in snap["settings"].items():
            ns, k = key.split(" ", 1)
            if k in ("airplane_mode_on", "wifi_on"):
                continue
            if val in ("null", ""):
                self.adb("shell", "settings", "delete", ns, k)
            else:
                self.adb("shell", "settings", "put", ns, k, val)
        # radios: a plain `settings put` does not switch them
        if snap["settings"].get("global airplane_mode_on") in ("0", "null", ""):
            if self.sh("settings get global airplane_mode_on") == "1":
                self.adb("shell", "cmd", "connectivity", "airplane-mode", "disable")
        if snap["settings"].get("global wifi_on") == "1":
            self.adb("shell", "svc", "wifi", "enable")
        self.adb("shell", "wm", "size", snap["wm_size_override"] or "reset")
        # Samsung rescales the density when the size changes and `wm density reset` does not take it back:
        # set the density the phone had (its physical one when it had no override)
        dens = snap["wm_density_override"] or (re.search(r"Physical density: (\d+)", self.adb("shell", "wm", "density")) or [None, None])[1]
        if dens:
            self.adb("shell", "wm", "density", dens)
        n = snap["night"].split(":")[-1].strip().lower()
        self.adb("shell", "cmd", "uimode", "night", "auto" if "auto" in n else ("yes" if n.startswith("yes") else "no"))
        # files and port forwards the run added (exact names that were not there before; nothing else is touched)
        for d, before in (snap.get("scratch") or {}).items():
            for name in self.adb("shell", "ls", "-A", d).split():
                if name not in before and "/" not in name:
                    self.adb("shell", "rm", "-rf", f"{d}/{name}")
        for kind, flag in (("forward", "--remove"), ("reverse", "--remove")):
            before = set(snap.get(kind) or [])
            for line in self.adb(kind, "--list").split("\n"):
                parts = line.split()
                if line and line not in before and len(parts) == 3:
                    self.adb(kind, flag, parts[1])
        if not snap["awake"] and "mWakefulness=Awake" in self.adb("shell", "dumpsys", "power", timeout=60):
            self.adb("shell", "input", "keyevent", "KEYCODE_SLEEP")
        return notes

    def verify(self, before):
        """True only when everything we recorded is as found."""
        now_ = self.snapshot()
        diffs = []
        for k in ("settings", "wm_size_override", "wm_density_override", "packages3", "night", "forward", "reverse", "disabled"):
            if k in before and now_[k] != before[k]:
                diffs.append(f"{k}: {before[k]} -> {now_[k]}")
        for pkg, a in (before.get("apps") or {PKG: before["app"]}).items():
            for k in ("versionCode", "versionName", "signature", "installer"):
                if now_["apps"][pkg][k] != a[k]:
                    diffs.append(f"{pkg} {k}: {a[k]} -> {now_['apps'][pkg][k]}")
        for d, names in (before.get("scratch") or {}).items():
            extra = sorted(set(now_["scratch"][d]) - set(names))
            if extra:
                diffs.append(f"new files in {d}: {extra[:8]}")
        if now_["awake"] != before["awake"]:
            diffs.append(f"screen awake: {before['awake']} -> {now_['awake']}")
        return not diffs, diffs


def lan_ip_for(ip):
    """The address of this host on the network that reaches the phone."""
    if LAN_IP:
        return LAN_IP
    r = subprocess.run(["ip", "-4", "route", "get", ip], capture_output=True, text=True)
    m = re.search(r"\bsrc (\d+\.\d+\.\d+\.\d+)", r.stdout)
    if not m:
        raise RuntimeError(f"no route from this host to the phone ({ip}): {r.stdout.strip()[:100]}")
    return m.group(1)


def phone_ip(phone):
    m = re.search(r"inet (\d+\.\d+\.\d+\.\d+)/", phone.adb("shell", "ip", "-4", "addr", "show", "wlan0"))
    return m.group(1) if m else None


def run_scenario(name, cmd, env, outdir, timeout, fail_rcs=()):
    os.makedirs(outdir, exist_ok=True)
    logp = f"{outdir}/{name}.log"
    t0 = time.time()
    # the log grows while the scenario runs (an analysis run is watched from outside)
    with open(logp, "w") as lf:
        p = subprocess.Popen(cmd, env=env, stdout=lf, stderr=subprocess.STDOUT, text=True)
        try:
            rc = p.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            p.kill()
            p.wait()
            rc = 124
            lf.write("\nINFRA scenario timed out\n")
    out = open(logp, errors="replace").read()
    verdict, fails = classify(rc, out, fail_rcs)
    res = {"rc": rc, "verdict": verdict, "fails": fails, "seconds": round(time.time() - t0), "log": logp}
    for l in out.splitlines():
        if l.startswith("LATENCY "):
            res["latency"] = l[8:]
        if l.startswith("SOAK-RESULT "):
            res["soak"] = json.loads(l[12:])
        if l.startswith("RESULTS "):
            res["results"] = l[8:]
        m = re.match(r"ok - .*node: path (\w+)", l) or re.match(r"ok - .*session on the (\w+) path", l)
        if m:
            res["node_path"] = m.group(1)
    open(f"{outdir}/{name}.verdict.json", "w").write(json.dumps(res))
    return res



def driver_module():
    import importlib
    return importlib.import_module(CFG["driver"])


def drive(jobfile):
    """Inside the phone lock. Never raises past the restore: the phone is put back whatever happened.
    The app-specific part (a test node / server and the way to reach it, the scenario command lines) is the driver
    module named in the app's config: up(ctx) -> env, command(ctx, sc, env) -> argv, down(ctx)."""
    job = json.load(open(jobfile))
    out = job["outdir"]
    os.makedirs(out, exist_ok=True)
    phone = Phone()
    result = {"scenarios": {}, "notes": []}
    snap = store = None
    drv = driver_module()
    ctx = {"job": job, "phone": phone, "out": out, "result": result, "lane": sys.modules[__name__]}
    try:
        snap = phone.snapshot()
        json.dump(snap, open(f"{out}/phone-before.json", "w"), indent=1)
        store = phone.pull_store_apk(snap)
        result["store_apks"] = {p: [os.path.basename(f) for f in fs] for p, fs in store.items()}
        base_env = drv.up(ctx)
        # Native display size for the run: with Samsung's size override (1080x2316 on 1440x3088) the phone scales
        # every injected touch by 0.75 (InputDispatcher: "Delivering touch to 'Letterbox' *(0.75)"), so adb taps
        # miss their buttons. The override is put back with the other settings afterwards.
        phone.adb("shell", "wm", "size", "reset")
        phone.adb("shell", "wm", "density", "reset")
        for sc in job["scenarios"]:
            for p in sc.get("uninstall", [PKG]):
                phone.adb("uninstall", p)
            for apk in sc["apks"]:
                phone.install([apk], sc.get("installer"))
            phone.adb("shell", "dumpsys", "package", PKG)
            e = dict(os.environ, **base_env, HXA_OUT=f"{out}/{sc['name']}", PL_OUT=f"{out}/{sc['name']}", ANDROID_SERIAL=SERIAL,
                     PL_SRC=job["code_dir"], PL_LANE=HERE, PL_PKG=PKG)
            e.update(sc.get("env") or {})
            cmd, e = drv.command(ctx, sc, e)
            log_line(f"scenario {sc['name']} ({sc['kind']}) with {', '.join(os.path.basename(a) for a in sc['apks'])}")
            result["scenarios"][sc["name"]] = run_scenario(sc["name"], cmd, e, out, sc.get("timeout", 3600), tuple(sc.get("fail_rcs", ())))
            if result["scenarios"][sc["name"]]["verdict"] == "inconclusive":
                result["notes"].append(f"{sc['name']} inconclusive: not counted as a code result")
            if hasattr(drv, "after_scenario"):
                drv.after_scenario(ctx, sc)
        result["outcome"] = combine([s["verdict"] for s in result["scenarios"].values()])
    except Infra as e:
        result.update(outcome="inconclusive", reason=str(e))
    except Exception as e:
        result.setdefault("outcome", "inconclusive")
        result["reason"] = f"{type(e).__name__}: {e}"
    finally:
        try:
            drv.down(ctx)
        except Exception as e:
            result["notes"].append(f"driver teardown: {type(e).__name__}: {e}")
        if snap is not None:
            try:
                result["notes"] += phone.restore(snap, store)
                time.sleep(2)
                ok, diffs = phone.verify(snap)
                result["phone_left_as_found"] = ok
                result["phone_diffs"] = diffs
            except Exception as e:
                result["phone_left_as_found"] = False
                result["phone_diffs"] = [f"restore failed: {e}"]
    return result


# ------------------------------------------------------------------ orchestration
def prune_host():
    """The build host's disk is shared: keep only the newest bundle (and its source if a build died) of the lane."""
    try:
        ssh(f"cd {RW}/bundles 2>/dev/null && for d in $(ls -1t | tail -n +2); do rm -rf \"$d\"; done; "
            f"cd {RW}/src 2>/dev/null && for d in $(ls -1t | tail -n +2); do rm -rf \"$d\"; done; true", timeout=300)
    except Exception as e:
        log_line(f"prune_host: {e}")


def as_list(x):
    return [] if x is None else (x if isinstance(x, list) else [x])


def finish(rid, job, res):
    prune_host()
    res.update(id=rid, kind=job["kind"], sha=job.get("sha"), play_vc=job.get("play_vc"), finished=now())
    jsave(f"{STATE}/results/{rid}.json", res)
    with open(f"{STATE}/runs.jsonl", "a") as f:
        f.write(json.dumps({k: res.get(k) for k in ("id", "kind", "sha", "play_vc", "outcome", "reason", "phone_left_as_found", "finished")}) + "\n")
    log_line(f"run {rid}: {res.get('outcome')} {res.get('reason', '')}")
    if job.get("sha"):
        post_status(job["sha"], res["outcome"], {"pass": "phone lane: all checks passed on the real phone",
                                                  "fail": "phone lane: a check failed on the real phone"}.get(res["outcome"],
                                                  f"phone lane waiting: {res.get('reason', 'will retry')}"))
    return res


def run_job(job):
    rid = f"{time.strftime('%Y%m%d-%H%M%S')}-{job['kind']}-{(job.get('sha') or str(job.get('play_vc')))[:12]}"
    job["outdir"] = f"{STATE}/runs/{rid}"
    os.makedirs(job["outdir"], exist_ok=True)
    job["started"] = now()
    # 1. build on rw-man (needs no phone)
    try:
        if job.get("bundle_remote"):
            job["bundle"] = job["bundle_remote"]
            job.setdefault("code_dir", HERE + "/../..")
        else:
            sha = job["sha"] if job.get("sha") else job["node_sha"]
            if job.get("sha") or CFG.get("release_needs_bundle", True):
                job["bundle"] = ensure_bundle(sha)
            code = f"{STATE}/code/{sha[:12]}"
            if not os.path.isdir(code):
                os.makedirs(code + ".tmp", exist_ok=True)
                p = subprocess.Popen(["git", "--git-dir", repo_dir(), "archive", sha], stdout=subprocess.PIPE)
                subprocess.run(["tar", "-x", "-C", code + ".tmp"], stdin=p.stdout, check=True)
                os.rename(code + ".tmp", code)
            job["code_dir"] = code
        # 2. the APKs onto the lane host
        for sc in job["scenarios"]:
            sc["apks"] = []
            for f in as_list(sc.get("apk_file")):
                sc["apks"].append(f)
            for name in as_list(sc.get("apk_remote")):
                dst = f"{job['outdir']}/{name}"
                sh(["scp", "-q", f"{NODE_HOST}:{job['bundle']}/{name}", dst], check=True)
                sc["apks"].append(dst)
    except Exception as e:
        return finish(rid, job, {"outcome": "waiting", "reason": f"build/fetch not ready: {e}", "scenarios": {}})
    jf = f"{job['outdir']}/job.json"
    json.dump(job, open(jf, "w"), indent=1)
    # 2. the phone, under the lock; waiting is not failing
    log_line(f"phone for {rid}")
    r = subprocess.run([WRAPPER, "--wait", os.environ.get("HXPL_LOCK_WAIT", "30"), "--", sys.executable, os.path.abspath(__file__), "_drive", jf],
                       capture_output=True, text=True)
    w = wrapper_outcome(r.returncode)
    if w:
        return finish(rid, job, {"outcome": w[0], "reason": w[1], "scenarios": {}})
    res = jload(f"{job['outdir']}/drive-result.json", None)
    if res is None:
        res = {"outcome": "inconclusive", "reason": f"driver ended rc={r.returncode}: {(r.stderr or r.stdout)[-300:]}", "scenarios": {}}
    return finish(rid, job, res)


def scenarios_for_main():
    return json.loads(json.dumps(CFG["scenarios_main"]))


def scenarios_for_release(apk):
    return [dict(sc, apk_file=apk) for sc in json.loads(json.dumps(CFG["scenarios_release"]))]


def play_env():
    return dict(os.environ, PKG=CFG["play_pkg"])


def cmd_tick(args):
    os.makedirs(STATE, exist_ok=True)
    lock = open(f"{STATE}/lane.lock", "w")
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        print("lane already running")
        return 0
    st = jload(f"{STATE}/targets.json", {})
    status = jload(f"{STATE}/status.json", {})
    work = []
    head = main_sha()
    last = st.get("main_tested")
    if last != head and (last is None or relevant(changed_files(last, head))):
        work.append({"kind": "main", "sha": head, "scenarios": scenarios_for_main()})
    elif last != head:
        st["main_tested"] = head          # nothing relevant changed: move the marker, no run
    vcs = []
    for tr in CFG["tracks"]:
        r = sh(["node", f"{HERE}/play-fetch.js", "latest", tr], env=play_env())
        if r.returncode == 0 and r.stdout.strip() not in ("", "null"):
            vcs.append(json.loads(r.stdout)["versionCode"])
    if vcs and max(vcs) > st.get("release_tested", 0) and st.get("release_first_seen") is not None:
        work.append({"kind": "release", "play_vc": max(vcs)})
    if st.get("release_first_seen") is None:   # first start: today's store versions are the baseline, not an event
        st["release_first_seen"] = now()
        st["release_tested"] = max(vcs) if vcs else 0
    for job in work:
        if job["kind"] == "release":
            vc = job["play_vc"]
            apk = f"{STATE}/play/{vc}.apk"
            os.makedirs(os.path.dirname(apk), exist_ok=True)
            if not os.path.isfile(apk):
                r = sh(["node", f"{HERE}/play-fetch.js", "download", str(vc), apk], env=play_env())
                if r.returncode:
                    log_line(f"play download {vc}: {r.stderr[-200:]}")
                    continue
            job["node_sha"] = main_sha()
            job["scenarios"] = scenarios_for_release(apk)
        res = run_job(job)
        status[job["kind"]] = {k: res.get(k) for k in ("id", "outcome", "reason", "finished", "sha", "play_vc")}
        if res.get("outcome") in ("pass", "fail"):
            st["main_tested" if job["kind"] == "main" else "release_tested"] = job.get("sha") or job["play_vc"]
        elif res.get("outcome") == "inconclusive":
            st["inconclusive_" + job["kind"]] = st.get("inconclusive_" + job["kind"], 0) + 1
            if st["inconclusive_" + job["kind"]] >= 3:      # give up on this target, never as a failure
                st["main_tested" if job["kind"] == "main" else "release_tested"] = job.get("sha") or job["play_vc"]
                st["inconclusive_" + job["kind"]] = 0
    jsave(f"{STATE}/targets.json", st)
    jsave(f"{STATE}/status.json", status)
    return 0


def cmd_run(args):
    os.makedirs(STATE, exist_ok=True)
    job = {"kind": "adhoc"}
    if args.sha:
        sha = git("rev-parse", args.sha).stdout.strip()
        job.update(kind="main", sha=sha, scenarios=scenarios_for_main())
    elif args.play_vc:
        apk = f"{STATE}/play/{args.play_vc}.apk"
        os.makedirs(os.path.dirname(apk), exist_ok=True)
        if not os.path.isfile(apk):
            sh(["node", f"{HERE}/play-fetch.js", "download", str(args.play_vc), apk], check=True, env=play_env())
        job.update(kind="release", play_vc=args.play_vc, node_sha=main_sha(),
                   scenarios=scenarios_for_release(apk))
    elif args.bundle:
        job.update(bundle_remote=args.bundle, scenarios=[])
        for spec in args.scenario:      # name:kind:apk_remote[:key=val,...]
            n, k, a, *rest = spec.split(":")
            sc = {"name": n, "kind": k, "apk_remote": a, "timeout": 7200}
            for kv in (rest[0].split(",") if rest else []):
                key, val = kv.split("=")
                sc[key] = int(val) if val.isdigit() else val
            job["scenarios"].append(sc)
    res = run_job(job)
    print(json.dumps({k: res.get(k) for k in ("id", "outcome", "reason", "phone_left_as_found", "phone_diffs")}, indent=1))
    return 0 if res.get("outcome") in ("pass", "waiting") else 1


def cmd_status(args):
    print(json.dumps({"targets": jload(f"{STATE}/targets.json", {}), "last": jload(f"{STATE}/status.json", {})}, indent=1))
    return 0


def cmd_drive(args):
    import signal
    # a TERM (an operator stopping a run) must still run drive()'s finally: the phone is put back
    signal.signal(signal.SIGTERM, lambda *_: (_ for _ in ()).throw(SystemExit(143)))
    job = json.load(open(args.jobfile))
    res = drive(args.jobfile)
    json.dump(res, open(f"{job['outdir']}/drive-result.json", "w"), indent=1)
    return 0


def cmd_restore(args):
    snap = json.load(open(f"{args.rundir}/phone-before.json"))
    ph = Phone()
    store = {}
    for pkg, a in (snap.get("apps") or {PKG: snap["app"]}).items():
        d = f"{STATE}/store-apk/{a['versionCode']}-{(a['signature'] or 'x')[:12]}" if pkg == PKG else \
            f"{STATE}/store-apk/{pkg}-{a['versionCode']}-{(a['signature'] or 'x')[:12]}"
        store[pkg] = sorted(glob.glob(f"{d}/*.apk"))
    notes = ph.restore(snap, store)
    time.sleep(2)
    ok, diffs = ph.verify(snap)
    print(json.dumps({"notes": notes, "phone_left_as_found": ok, "diffs": diffs}))
    return 0 if ok else 1


def cmd_cleanup_host(args):
    """Delete this app's build caches, sources and bundles on the build host (exact directory of the app; the shared
    sdk/gradle dir only with --shared)."""
    dirs = [RW] + ([CFG["shared_dir"]] if args.shared and CFG.get("shared_dir") else [])
    for d in dirs:
        assert d.startswith("/var/lib/agent-work/canutethegreat/") and len(d) > 40, d
        r = ssh(f"du -sh {d} 2>/dev/null; docker run --rm -v {d}:/t busybox sh -c 'rm -rf /t/* /t/.[!.]*' ; rmdir {d} 2>/dev/null; true", timeout=900)
        print(d, r.stdout.strip())
    return 0


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("tick")
    sub.add_parser("status")
    r = sub.add_parser("run")
    r.add_argument("--sha")
    r.add_argument("--play-vc", type=int)
    r.add_argument("--bundle")
    r.add_argument("--scenario", action="append", default=[])
    d = sub.add_parser("_drive")
    d.add_argument("jobfile")
    c = sub.add_parser("cleanup-host")
    c.add_argument("--shared", action="store_true")
    q = sub.add_parser("_restore")      # put the phone back from a run's phone-before.json (after a killed run)
    q.add_argument("rundir")
    a = ap.parse_args()
    return {"tick": cmd_tick, "run": cmd_run, "status": cmd_status, "_drive": cmd_drive, "_restore": cmd_restore, "cleanup-host": cmd_cleanup_host}[a.cmd](a)


if __name__ == "__main__":
    sys.exit(main())
