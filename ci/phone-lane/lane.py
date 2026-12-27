#!/usr/bin/env python3
"""Real-phone lane for the Horcrux Console Android app.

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
STATE = os.environ.get("HXPL_STATE", f"{HOME}/.ctg/state/hx-phone-lane")
WRAPPER = os.environ.get("HXPL_WRAPPER", f"{HOME}/.ctg/scripts/with-ssherpa-phone")
SERIAL = os.environ.get("HXPL_SERIAL", "R5CR70PMMQR")
NODE_HOST = os.environ.get("HXPL_NODE_HOST", "rw-man-02")
RW = os.environ.get("HXPL_REMOTE_DIR", "/var/lib/agent-work/canutethegreat/hxphone")
LAN_IP = os.environ.get("HXPL_LAN_IP", "")      # this host's LAN address the phone connects to; empty: the source address of the route to the phone
BRIDGE_PORT = int(os.environ.get("HXPL_BRIDGE_PORT", "2222"))   # the host's (package-managed) firewall already admits this TCP port from the LAN: never edit the firewall by hand
TUN_PORT = int(os.environ.get("HXPL_TUN_PORT", "18006"))        # loopback on the lane host and on the node host
REPO_URL = os.environ.get("HXPL_REPO_URL", "https://git.canutethegreat.com/CanuteTheGreat/horcrux.git")
FORGEJO_API = "https://git.canutethegreat.com/api/v1/repos/CanuteTheGreat/horcrux"
PKG = "solutions.errant.horcrux"
RELEVANT = [r"^horcrux-mobile-android/", r"^crates/horcrux-console-client/", r"^crates/horcrux-console-ffi/",
            r"^horcrux-api/tests/hx_console_android_", r"^crates/horcrux-guest-tools/", r"^ci/linux-test-image\.py$",
            r"^ci/build-guest-tools-", r"^crates/horcrux-vm/src/console/", r"^ci/mobile-console-guest\.sh$",
            r"^ci/phone-lane/", r"^\.forgejo/workflows/console-android"]
# wrapper exit codes: 75 busy (lock held), 76 phone unavailable, 77 guard not running
WAITING_RC = {75: "phone busy (lock held by another job)", 76: "phone missing or unpowered", 77: "phone guard not running"}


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
def classify(rc, output):
    """One scenario's verdict. 'pass'; 'fail' only when a check of the scripts ran and failed (a line
    starting with FAIL); everything else that ends non-zero (adb or ssh trouble, a tool that did not start,
    a timeout) is 'inconclusive': it says nothing about the code and is retried."""
    if rc == 0:
        return "pass", []
    fails = [l.strip() for l in output.splitlines() if l.startswith("FAIL ")]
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
    git("fetch", "-q", "origin", "+refs/heads/main:refs/heads/main")
    return git("rev-parse", "main").stdout.strip()


def changed_files(a, b):
    return git("diff", "--name-only", a, b).stdout.split()


def post_status(sha, outcome, desc, target=""):
    try:
        tok = next(l.split("=", 1)[1].strip().strip("\"'") for l in open(f"{HOME}/.ctg/state/forgejo.env")
                   if re.match(r"^(export )?FORGEJO_TOKEN=", l.replace("export ", "")))
    except (OSError, StopIteration):
        return
    body = json.dumps({"state": forgejo_state(outcome), "context": "phone-lane", "description": desc[:140], "target_url": target}).encode()
    req = urllib.request.Request(f"{FORGEJO_API}/statuses/{sha}", data=body, method="POST",
                                 headers={"Authorization": f"token {tok}", "Content-Type": "application/json"})
    try:
        urllib.request.urlopen(req, timeout=30).read()
    except Exception as e:      # a status is a courtesy, never a reason to fail
        log_line(f"status post failed: {e}")


# ------------------------------------------------------------------ build on the node host
def img_key(sha):
    parts = [git("rev-parse", f"{sha}:{p}").stdout.strip() for p in
             ("crates/horcrux-guest-tools", "ci/linux-test-image.py", "ci/mobile-console-guest.sh", "ci/build-guest-tools-pkgs.sh",
              "ci/build-guest-tools-iso.sh", "ci/install-rust.sh", "rust-toolchain.toml")]
    import hashlib
    return hashlib.sha256("".join(parts).encode()).hexdigest()[:16]


def ensure_bundle(sha):
    """Build (once per commit) on the node host. Returns the remote bundle dir, or raises RuntimeError."""
    s12 = sha[:12]
    out = f"{RW}/bundles/{s12}"
    if ssh(f"test -f {out}/DONE").returncode == 0:
        return out
    log_line(f"build {s12} on {NODE_HOST}")
    ssh(f"mkdir -p {RW}/src/{s12}", check=True)
    arch = subprocess.Popen(["git", "--git-dir", repo_dir(), "archive", sha], stdout=subprocess.PIPE)
    r = subprocess.run(["ssh", "-o", "BatchMode=yes", NODE_HOST, f"rm -rf {RW}/src/{s12}/* && tar -x -C {RW}/src/{s12}"],
                       stdin=arch.stdout, capture_output=True, text=True)
    arch.wait()
    if r.returncode or arch.returncode:
        raise RuntimeError(f"could not ship the source: {r.stderr[-200:]}")
    # the lane's own scripts (not the app commit's: older commits do not have them)
    here = os.path.dirname(os.path.abspath(__file__))
    r = subprocess.run(["scp", "-q", "-o", "BatchMode=yes", f"{here}/build.sh", f"{here}/node-host.sh", f"{NODE_HOST}:{RW}/"],
                       capture_output=True, text=True)
    if r.returncode:
        raise RuntimeError(f"could not ship the lane scripts: {r.stderr[-200:]}")
    # detached on the host, polled here: an ssh drop never kills a half-done build
    unit = f"nohup bash {RW}/build.sh {RW} {s12} {img_key(sha)} > {RW}/build-{s12}.log 2>&1; echo $? > {RW}/build-{s12}.rc"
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
           [("global", k) for k in ("stay_on_while_plugged_in", "window_animation_scale", "transition_animation_scale", "animator_duration_scale")]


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
        dump = self.adb("shell", "dumpsys", "package", PKG, timeout=90)
        g = lambda pat: (re.search(pat, dump) or [None, None])[1]
        d["app"] = {"versionCode": g(r"versionCode=(\d+)"), "versionName": g(r"versionName=(\S+)"),
                    "signature": g(r"signatures=PackageSignatures\{[^\[]*?signatures:\[([^\]]*)\]"),
                    "installer": g(r"installerPackageName=(\S+)"),
                    "paths": [l.split(":", 1)[1] for l in self.adb("shell", "pm", "path", PKG).split() if l.startswith("package:")]}
        d["awake"] = "mWakefulness=Awake" in self.adb("shell", "dumpsys", "power", timeout=60)
        return d

    def pull_store_apk(self, snap):
        """The installed store version, pulled once per versionCode: the way back after the test builds."""
        a = snap["app"]
        if not a["paths"]:
            return None
        d = f"{STATE}/store-apk/{a['versionCode']}-{(a['signature'] or 'x')[:12]}"
        if not os.path.isfile(f"{d}/DONE"):
            os.makedirs(d, exist_ok=True)
            for i, p in enumerate(a["paths"]):
                self.adb("pull", p, f"{d}/{i:02d}-{os.path.basename(p)}", timeout=300, check=True)
            open(f"{d}/DONE", "w").write(now())
        return sorted(f"{d}/{f}" for f in os.listdir(d) if f.endswith(".apk"))

    def install(self, apks):
        if len(apks) == 1:
            r = self.adb("install", "-r", "-g", apks[0], timeout=300)
        else:
            r = self.adb("install-multiple", "-r", "-g", *apks, timeout=300)
        if "Success" not in r:
            raise RuntimeError(f"install failed: {r[-200:]}")

    def restore(self, snap, store_apks):
        notes = []
        self.adb("shell", "am", "force-stop", PKG)
        self.adb("shell", "rm", "-f", "/sdcard/hxa-ui.xml")
        self.adb("uninstall", PKG)
        a = snap["app"]
        if a["versionCode"]:
            if not store_apks:
                notes.append("no store apk saved")
            else:
                args = ["-r", "-i", "com.android.vending"] if a.get("installer") == "com.android.vending" else ["-r"]
                cmd = ["install"] + args + store_apks[:1] if len(store_apks) == 1 else ["install-multiple"] + args + store_apks
                r = self.adb(*cmd, timeout=300)
                if "Success" not in r:
                    notes.append(f"store reinstall failed: {r[-160:]}")
        for key, val in snap["settings"].items():
            ns, k = key.split(" ", 1)
            if val in ("null", ""):
                self.adb("shell", "settings", "delete", ns, k)
            else:
                self.adb("shell", "settings", "put", ns, k, val)
        self.adb("shell", "wm", "size", snap["wm_size_override"] or "reset")
        # Samsung rescales the density when the size changes and `wm density reset` does not take it back:
        # set the density the phone had (its physical one when it had no override)
        dens = snap["wm_density_override"] or (re.search(r"Physical density: (\d+)", self.adb("shell", "wm", "density")) or [None, None])[1]
        if dens:
            self.adb("shell", "wm", "density", dens)
        n = snap["night"].split(":")[-1].strip().lower()
        self.adb("shell", "cmd", "uimode", "night", "auto" if "auto" in n else ("yes" if n.startswith("yes") else "no"))
        if not snap["awake"] and "mWakefulness=Awake" in self.adb("shell", "dumpsys", "power", timeout=60):
            self.adb("shell", "input", "keyevent", "KEYCODE_SLEEP")
        return notes

    def verify(self, before):
        """True only when everything we recorded is as found."""
        now_ = self.snapshot()
        diffs = []
        for k in ("settings", "wm_size_override", "wm_density_override", "packages3", "night"):
            if now_[k] != before[k]:
                diffs.append(f"{k}: {before[k]} -> {now_[k]}")
        for k in ("versionCode", "versionName", "signature", "installer"):
            if now_["app"][k] != before["app"][k]:
                diffs.append(f"app {k}: {before['app'][k]} -> {now_['app'][k]}")
        if now_["awake"] != before["awake"]:
            diffs.append(f"screen awake: {before['awake']} -> {now_['awake']}")
        return not diffs, diffs


def prepare_node(pw):
    """The node's console relay is off by default and the lane's phone reaches the node over TCP only (an ssh
    tunnel): switch the relay on and force it, so the media goes over TURN over TLS on the one HTTPS port."""
    import ssl
    ctx = ssl.create_default_context()
    ctx.check_hostname = False
    ctx.verify_mode = ssl.CERT_NONE

    def call(method, path, body=None, tok=None):
        rq = urllib.request.Request(f"https://127.0.0.1:{TUN_PORT}/api{path}", method=method,
                                    data=json.dumps(body).encode() if body is not None else None,
                                    headers={"Content-Type": "application/json", **({"Authorization": "Bearer " + tok} if tok else {})})
        with urllib.request.urlopen(rq, context=ctx, timeout=60) as r:
            return json.loads(r.read() or b"null")
    t = call("POST", "/auth/login", {"username": "admin", "password": pw})
    tok = t.get("ticket") or t.get("token")
    st = call("GET", "/console/settings", tok=tok)
    st["wan"]["enabled"] = True
    st["wan"]["force_relay"] = True
    call("PUT", "/console/settings", st, tok=tok)
    relay = call("GET", "/console/relay", tok=tok)
    if not relay.get("running"):
        raise RuntimeError(f"the node's relay is not running: {relay}")
    return relay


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


def run_scenario(name, cmd, env, outdir, timeout):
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
    verdict, fails = classify(rc, out)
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



def drive(jobfile):
    """Inside the phone lock. Never raises past the restore: the phone is put back whatever happened."""
    job = json.load(open(jobfile))
    out = job["outdir"]
    os.makedirs(out, exist_ok=True)
    phone = Phone()
    result = {"scenarios": {}, "notes": []}
    tun = bridge = None
    snap = store = None
    try:
        snap = phone.snapshot()
        json.dump(snap, open(f"{out}/phone-before.json", "w"), indent=1)
        store = phone.pull_store_apk(snap)
        pw = "".join(random.choice(string.ascii_letters + string.digits) for _ in range(20))
        remote = job["bundle"]
        env_up = f"HXPL_ADMIN_PASSWORD={pw} HXPL_NODE_PORT={TUN_PORT}"
        r = ssh(f"{env_up} bash {RW}/node-host.sh up {remote}", timeout=600)
        if r.returncode:
            result.update(outcome="inconclusive", reason=f"node did not start: {(r.stderr or r.stdout)[-300:]}")
            return result
        cand = ssh(f"bash {RW}/node-host.sh ip", timeout=60).stdout.strip()
        tun = subprocess.Popen(["ssh", "-N", "-o", "ExitOnForwardFailure=yes", "-o", "ServerAliveInterval=15", "-L",
                                f"127.0.0.1:{TUN_PORT}:127.0.0.1:{TUN_PORT}", NODE_HOST])
        ip = phone_ip(phone)
        lan = lan_ip_for(ip)
        if not ip:
            result.update(outcome="inconclusive", reason="phone has no Wi-Fi address")
            return result
        bridge = subprocess.Popen(["socat", f"TCP-LISTEN:{BRIDGE_PORT},bind={lan},range={ip}/32,reuseaddr,fork",
                                   f"TCP:127.0.0.1:{TUN_PORT}"])
        time.sleep(3)
        ok = False
        for _ in range(30):
            if "200" in phone.sh(f"curl -sk -m 8 -o /dev/null -w '%{{http_code}}' https://{lan}:{BRIDGE_PORT}/api/health"):
                ok = True
                break
            time.sleep(2)
        if not ok:
            result.update(outcome="inconclusive", reason="the phone cannot reach the node through the bridge")
            return result
        result["relay"] = prepare_node(pw)
        result["bridge"] = {"phone": ip, "via": f"{lan}:{BRIDGE_PORT} -> ssh {NODE_HOST} -> container", "transport": "TCP only (TURN over TLS)"}
        base_env = dict(os.environ, ANDROID_SERIAL=SERIAL, HXA_ADB="adb", HXA_NODE=f"https://127.0.0.1:{TUN_PORT}",
                        HXA_DEVICE_NODE=f"https://{lan}:{BRIDGE_PORT}", HXA_CANDIDATE=cand, HXA_EXPECT_PATH="relay",
                        HXA_USER="admin", HXA_PASSWORD=pw, HXA_NODE_EXEC=f"ssh {NODE_HOST} docker exec -i hxphone-node",
                        HXC_ALPINE_ISO="/data/images/alpine-virt.iso", HXC_ALPINE_BOOT_SECS="45",
                        HXA_TOOLS_ISO="/data/guest-tools/horcrux-guest-tools.iso", HXA_LINUX_IMAGE="/data/images/debian-test.qcow2")
        src = job["code_dir"]
        # Native display size for the run: with Samsung's size override (1080x2316 on 1440x3088) the phone scales
        # every injected touch by 0.75 (InputDispatcher: "Delivering touch to 'Letterbox' *(0.75)"), so adb taps
        # miss their buttons. The override is put back with the other settings afterwards.
        phone.adb("shell", "wm", "size", "reset")
        phone.adb("shell", "wm", "density", "reset")
        for sc in job["scenarios"]:
            kind, apk = sc["kind"], sc["apk"]
            phone.adb("uninstall", PKG)
            phone.install([apk])
            phone.adb("shell", "dumpsys", "package", PKG)
            e = dict(base_env, HXA_OUT=f"{out}/{sc['name']}")
            if kind == "e2e-release":
                e["HXA_RELEASE"] = "1"
                cmd = [sys.executable, "-u", f"{HERE}/e2e_shim.py", f"{src}/horcrux-api/tests/hx_console_android_e2e.py"]
            elif kind == "e2e-debug":
                cmd = [sys.executable, "-u", f"{HERE}/e2e_shim.py", f"{src}/horcrux-api/tests/hx_console_android_e2e.py"]
            else:
                e.update(SOAK_ROTATIONS=str(sc.get("rotations", 20)), SOAK_RESIZES=str(sc.get("resizes", 10)),
                         SOAK_PRINTS=str(sc.get("prints", 10)), SOAK_SHOTS=sc.get("shots", "all"))
                cmd = [sys.executable, "-u", f"{HERE}/phone_soak.py"]
            log_line(f"scenario {sc['name']} ({kind}) with {os.path.basename(apk)}")
            result["scenarios"][sc["name"]] = run_scenario(sc["name"], cmd, e, out, sc.get("timeout", 3600))
            if result["scenarios"][sc["name"]]["verdict"] == "inconclusive":
                result["notes"].append(f"{sc['name']} inconclusive: not counted as a code result")
        result["outcome"] = combine([s["verdict"] for s in result["scenarios"].values()])
    except Exception as e:
        result.setdefault("outcome", "inconclusive")
        result["reason"] = f"{type(e).__name__}: {e}"
    finally:
        for p in (bridge, tun):
            if p:
                p.terminate()
        os.environ.pop("HXPL_ADMIN_PASSWORD", None)
        ssh(f"HXPL_API_LOG={RW}/last-node-api.log bash {RW}/node-host.sh down", timeout=120)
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
            job["bundle"] = ensure_bundle(sha)
            code = f"{STATE}/code/{sha[:12]}"
            if not os.path.isdir(code):
                os.makedirs(code)
                p = subprocess.Popen(["git", "--git-dir", repo_dir(), "archive", sha], stdout=subprocess.PIPE)
                subprocess.run(["tar", "-x", "-C", code], stdin=p.stdout, check=True)
            job["code_dir"] = code
        # 2. the APKs onto the lane host
        apks = {}
        for sc in job["scenarios"]:
            if sc.get("apk_file"):
                sc["apk"] = sc["apk_file"]
            else:
                name = sc["apk_remote"]
                dst = f"{job['outdir']}/{name}"
                sh(["scp", "-q", f"{NODE_HOST}:{job['bundle']}/{name}", dst], check=True)
                sc["apk"] = dst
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


def scenarios_for_main(soak_small=True):
    s = [{"name": "e2e-debug", "kind": "e2e-debug", "apk_remote": "app-debug-hooks.apk", "timeout": 3600},
         {"name": "e2e-release", "kind": "e2e-release", "apk_remote": "app-release.apk", "timeout": 3600}]
    s.append({"name": "soak", "kind": "soak", "apk_remote": "app-debug-hooks.apk", "rotations": 3, "resizes": 2, "prints": 2,
              "shots": "fail", "timeout": 3600})
    return s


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
    for tr in ("internal", "alpha"):
        r = sh(["node", f"{HERE}/play-fetch.js", "latest", tr])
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
                r = sh(["node", f"{HERE}/play-fetch.js", "download", str(vc), apk])
                if r.returncode:
                    log_line(f"play download {vc}: {r.stderr[-200:]}")
                    continue
            job["node_sha"] = main_sha()
            job["scenarios"] = [{"name": "e2e-play-universal", "kind": "e2e-release", "apk_file": apk, "timeout": 3600}]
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
            sh(["node", f"{HERE}/play-fetch.js", "download", str(args.play_vc), apk], check=True)
        job.update(kind="release", play_vc=args.play_vc, node_sha=main_sha(),
                   scenarios=[{"name": "e2e-play-universal", "kind": "e2e-release", "apk_file": apk, "timeout": 3600}])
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
    a = snap["app"]
    d = f"{STATE}/store-apk/{a['versionCode']}-{(a['signature'] or 'x')[:12]}"
    store = sorted(glob.glob(f"{d}/*.apk"))
    notes = ph.restore(snap, store)
    time.sleep(2)
    ok, diffs = ph.verify(snap)
    print(json.dumps({"notes": notes, "phone_left_as_found": ok, "diffs": diffs}))
    return 0 if ok else 1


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
    q = sub.add_parser("_restore")      # put the phone back from a run's phone-before.json (after a killed run)
    q.add_argument("rundir")
    a = ap.parse_args()
    return {"tick": cmd_tick, "run": cmd_run, "status": cmd_status, "_drive": cmd_drive, "_restore": cmd_restore}[a.cmd](a)


if __name__ == "__main__":
    sys.exit(main())
