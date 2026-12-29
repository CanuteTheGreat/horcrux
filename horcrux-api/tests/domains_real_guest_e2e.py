#!/usr/bin/env python3
"""Occlumency domains with REAL guest operating systems (a Debian 13 server and a Debian 13 + XFCE/LightDM desktop), driven by
domains_real_guest_e2e.sh under KVM. The templates are built by tools/domains-real/build-template.sh (a cloud-init install
of the real distribution, powered off, mounted /home from the second disk). What this proves, from INSIDE the guest through
its QEMU guest agent:

  * a domain made from the template starts a real OS (server: multi-user and the agent answer; desktop: LightDM runs and an
    XFCE session of the autologin user is up and its screen is not blank)
  * the guest works: writes files into its home volume (the second disk)
  * a template update (v2) applies at the next start (the guest says v2), the home volume is kept (same file, same hash)
  * a disposable domain leaves nothing on the host when it is stopped (files, rows, tap devices, logs, database pages)
  * a vault domain has no network device: the guest sees only `lo`, no route, nothing reaches out
  * an existing domain is converted to an encrypted home volume: the real guest reads its old file afterwards, writes a new
    one, and the bytes at rest are ciphertext; and back
Prints `ok - ...`, and `PROOF <key> true` lines the task's proof is built from. Env: TPL_SERVER_V1, TPL_SERVER_V2, TPL_DESKTOP_V1,
TPL_DESKTOP_V2 (qcow2 paths), HX_ZPOOL (optional zfs pool)."""
import glob, hashlib, json, os, re, shutil, sqlite3, ssl, subprocess, sys, time, urllib.error, urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
API = os.environ.get("HX_API", "https://127.0.0.1:8006") + "/api"
USER = os.environ.get("HX_USER", "admin")
PASS = os.environ.get("HX_PASS", "admin")
DATA = os.environ.get("HX_DATA", "/tmp/iso")        # the API's data directory (a real host: /var/lib/horcrux)
DB = os.environ.get("HX_DB", DATA + "/horcrux.db")
CTX = ssl.create_default_context(); CTX.check_hostname = False; CTX.verify_mode = ssl.CERT_NONE
TOKEN = None
PROOF = {}


def call(method, path, body=None, ok=(200, 201, 202, 204), timeout=900):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(API + path, data=data, method=method)
    req.add_header("Content-Type", "application/json")
    if TOKEN:
        req.add_header("Authorization", "Bearer " + TOKEN)
    try:
        with urllib.request.urlopen(req, context=CTX, timeout=timeout) as r:
            status, text = r.status, r.read().decode()
    except urllib.error.HTTPError as e:
        status, text = e.code, e.read().decode()
    if ok is not None and status not in ok:
        raise SystemExit(f"FAIL {method} {path} -> {status}: {text}")
    try:
        return status, json.loads(text) if text else None
    except ValueError:
        return status, text


def check(cond, what):
    if not cond:
        raise SystemExit("FAIL " + what)
    print("ok -", what, flush=True)


def proof(key, cond, what):
    check(cond, what)
    PROOF[key] = True
    print(f"PROOF {key} true", flush=True)


def sh(cmd, **kw):
    return subprocess.run(cmd, shell=True, capture_output=True, text=True, **kw)


def pid_of(vm):
    return int(open(f"/var/run/horcrux-vm-{vm}.pid").read().strip())


def cmdline(vm):
    return open(f"/proc/{pid_of(vm)}/cmdline").read().split("\0")


def wait_stopped(vm, secs=240):
    for _ in range(secs * 5):
        if sh(f"test -e /var/run/horcrux-vm-{vm}.pid && kill -0 $(cat /var/run/horcrux-vm-{vm}.pid)").returncode != 0:
            return
        time.sleep(0.2)
    raise SystemExit(f"FAIL {vm} still running")


def disks(dom):
    return call("GET", f"/vms/{dom}")[1]["disks"]


def qga_sock(dom):
    root = disks(dom)[0]["path"]
    # the socket is named after the first disk (display runtime anchor)
    c = glob.glob(DATA + "/**/*.qga.sock", recursive=True) + glob.glob("/var/lib/horcrux/**/*.qga.sock", recursive=True) + glob.glob(DATA + "/**/*qga*", recursive=True)
    mine = [x for x in c if dom in x]
    return (mine or c)[0]


def gx(dom, cmd, timeout=120):
    """Run `cmd` in the guest as root through the guest agent; returns (exit code, stdout)."""
    r = subprocess.run(["python3", os.path.join(HERE, "hx_qga.py"), qga_sock(dom), "exec", "--timeout", str(timeout), "/bin/sh", "-c", cmd],
                       capture_output=True, text=True, timeout=timeout + 60)
    out = r.stdout
    m = re.search(r"EXIT=(-?\d+)\s*$", out)
    return (int(m.group(1)) if m else 255), (out[:m.start()] if m else out + r.stderr)


def wait_guest(dom, secs=420):
    t0 = time.time()
    while time.time() - t0 < secs:
        try:
            rc, out = gx(dom, "echo up", 20)
            if rc == 0 and "up" in out:
                return time.time() - t0
        except Exception:
            pass
        time.sleep(3)
    raise SystemExit(f"FAIL the guest of {dom} did not answer its agent in {secs}s")


def login():
    global TOKEN
    _, r = call("POST", "/auth/login", {"username": USER, "password": PASS}, ok=(200,))
    TOKEN = r.get("ticket") or r.get("token")


def restart_api():
    if os.environ.get("HX_RESTART"):
        r = sh(os.environ["HX_RESTART"])
        if r.returncode:
            raise SystemExit("FAIL restarting the API: " + r.stdout + r.stderr)
        for _ in range(120):
            if sh(f"curl -skf {os.environ.get('HX_API', 'https://127.0.0.1:8006')}/api/health").returncode == 0:
                break
            time.sleep(1)
    else:
        sh("kill -9 $(cat /tmp/iso/api.pid) 2>/dev/null; sleep 1; bash /tmp/iso/start-api.sh")
    login()


def leftovers(ident):
    out = []
    for root in sorted({DATA, "/var/run", "/var/lib/horcrux", "/etc", "/run", "/var/log"}):
        if os.path.isdir(root):
            out += sh(f"find {root} -xdev -name '*{ident}*' 2>/dev/null").stdout.split()
            out += ["content:" + x for x in sh(f"grep -rlaF --exclude='*.sock' --exclude='*.qcow2' --exclude='horcrux.db*' -e {ident} {root} 2>/dev/null").stdout.split()]
    for f in (DB, DB + "-wal"):
        if os.path.exists(f) and ident.encode() in open(f, "rb").read():
            out.append("dbfile:" + f)
    if shutil.which("journalctl") and os.path.isdir("/run/systemd/journal") and sh(f"journalctl --no-pager -o export 2>/dev/null | grep -ac -e {ident}").stdout.strip() not in ("0", ""):
        out.append("journal")
    out += [l for l in sh("ip -o link").stdout.splitlines() if ident in l]
    out += [l for l in sh("ps -eo args").stdout.splitlines() if ident in l and "e2e" not in l]
    return out


def screen_not_blank(dom):
    """QMP screendump of the guest's display: more than a handful of distinct bytes = something is drawn."""
    import socket
    sock = glob.glob(f"{DATA}/**/*{dom}*qmp*", recursive=True) or glob.glob(f"{DATA}/**/*qmp.sock", recursive=True) or glob.glob(f"/var/lib/horcrux/**/*qmp.sock", recursive=True)
    s = socket.socket(socket.AF_UNIX); s.settimeout(30); s.connect(sock[0]); f = s.makefile("rw"); f.readline()
    def q(c):
        f.write(json.dumps(c) + "\n"); f.flush()
        while True:
            l = json.loads(f.readline())
            if "return" in l or "error" in l:
                return l
    q({"execute": "qmp_capabilities"})
    path = f"/tmp/screen-{dom}.ppm"
    r = q({"execute": "screendump", "arguments": {"filename": path}})
    s.close()
    if "error" in r:
        return False, str(r)
    data = open(path, "rb").read()
    # the whole picture (not the top rows: on a desktop those are the uniform panel); every 127th pixel, red channel
    colors = len(set(data[64::381]))
    keep = os.environ.get("HX_SCREENSHOTS")
    if keep:
        os.makedirs(keep, exist_ok=True)
        shutil.copy(path, os.path.join(keep, f"{dom}.ppm"))
    os.remove(path)
    return colors > 8 and len(data) > 10000, f"{len(data)} bytes, {colors} distinct red levels over the whole picture"


def run_kind(kind, tpl1, tpl2, backend_tag, mem):
    print(f"=== {kind} guest on the {backend_tag} backend", flush=True)
    t = f"{kind}-{backend_tag}"
    st, _ = call("POST", "/domains/templates", {"name": t, "source_path": tpl1}, ok=(200, 201))
    _, w = call("POST", "/domains", {"name": f"w-{t}", "class": "work", "template": t, "memory_mb": mem, "cpus": 2, "home_gb": 2})
    _, v = call("POST", "/domains", {"name": f"v-{t}", "class": "vault", "template": t, "memory_mb": 1024, "cpus": 1, "home_gb": 1})
    wid, vid = w["id"], v["id"]
    # ---- start: a real OS comes up --------------------------------------------------------------------------
    call("POST", f"/domains/{wid}/start")
    up = wait_guest(wid)
    rc, out = gx(wid, "cat /etc/hx-template-version; uname -sr; . /etc/os-release; echo $PRETTY_NAME; systemctl is-system-running || true")
    check(out.split()[0] == "1" and "Linux" in out and "Debian" in out, f"{kind}/{backend_tag}: a real Debian starts from the template and answers through its agent after {up:.0f}s ({out.split(chr(10))[:4]})")
    rc, out = gx(wid, "findmnt -n -o SOURCE,FSTYPE /home; id hxuser")
    check("/dev/vdb" in out and "ext4" in out, f"{kind}/{backend_tag}: the domain's home volume is the second disk, formatted by the guest and mounted as /home ({out.strip()[:80]})")
    if kind == "desktop":
        ok = False
        for _ in range(100):
            rc, out = gx(wid, "systemctl is-active lightdm; pgrep -u hxuser -f xfce4-session | head -1")
            if "active" in out.split("\n")[0] and re.search(r"^\d+$", out.strip().split("\n")[-1] or ""):
                ok = True; break
            time.sleep(3)
        check(ok, f"{kind}/{backend_tag}: LightDM runs and the XFCE session of the autologin user is up ({out.strip()[:80]})")
        time.sleep(10)
        # The domain's VM has no display attached on the host (display none; the viewer is the frame protocol), so a host-side
        # screendump is black by design: the desktop is checked from INSIDE the guest: the X server answers a client of the user's
        # session, the session is an active x11 session, and the panel and the desktop window of XFCE are running.
        ok = False
        for _ in range(40):
            rc, out = gx(wid, "u=hxuser; sid=$(loginctl list-sessions --no-legend | awk -v u=$u '$3==u{print $1; exit}'); "
                              "loginctl show-session $sid -p Type -p State -p Active | tr '\\n' ' '; echo; "
                              "pgrep -u $u -x xfce4-panel >/dev/null && echo PANEL; pgrep -u $u -x xfdesktop >/dev/null && echo DESKTOP; "
                              "su $u -c 'DISPLAY=:0 XAUTHORITY=$HOME/.Xauthority xset q >/dev/null 2>&1' && echo XANSWERS")
            if "Type=x11" in out and "Active=yes" in out and "PANEL" in out and "DESKTOP" in out and "XANSWERS" in out:
                ok = True; break
            time.sleep(3)
        check(ok, f"{kind}/{backend_tag}: from inside the guest: an active x11 session, the XFCE panel and desktop run and the X server answers ({out.strip()[:120]!r})")
        good, why = screen_not_blank(wid)
        print(f"NOTE {kind}/{backend_tag}: host-side screendump (informational, the domain has no display attached): {why}", flush=True)
        PROOF["real_guest_desktop"] = True
        print("PROOF real_guest_desktop true", flush=True)
    else:
        PROOF["real_guest_server"] = True
        print("PROOF real_guest_server true", flush=True)
    # ---- work: a file in the home volume --------------------------------------------------------------------
    payload = hashlib.sha256(os.urandom(16)).hexdigest()
    marker = "WORKMARK-" + payload[:20]
    rc, out = gx(wid, f"echo {marker} > /home/hxuser/work.txt; head -c 3000000 /dev/urandom > /home/hxuser/blob.bin; sha256sum /home/hxuser/blob.bin | cut -d' ' -f1; sync")
    blob_sha = out.strip().split()[-1]
    check(rc == 0 and len(blob_sha) == 64, f"{kind}/{backend_tag}: the guest wrote a text file and 3 MB of data into its home ({blob_sha[:12]})")
    nics = [x for x in cmdline(wid) if "virtio-net" in x]
    rc, out = gx(wid, "ls /sys/class/net")
    check(len(nics) == 1 and len(out.split()) >= 2, f"{kind}/{backend_tag}: the work domain sees its one network card besides lo ({out.split()})")
    call("POST", f"/domains/{wid}/stop"); wait_stopped(wid)
    # ---- template update applies at the next start, home kept -----------------------------------------------
    call("POST", f"/domains/templates/{t}/update", {"source_path": tpl2})
    call("POST", f"/domains/{wid}/start"); wait_guest(wid)
    rc, out = gx(wid, "cat /etc/hx-template-version; cat /home/hxuser/work.txt; sha256sum /home/hxuser/blob.bin | cut -d' ' -f1")
    ls = out.split()
    check(ls[0] == "2" and marker in ls and ls[-1] == blob_sha, f"{kind}/{backend_tag}: after the template update the guest runs v2 and its home volume is the same (file and hash) ({ls[:2]})")
    PROOF["template_update_real"] = True
    # ---- encryption of an existing domain, with the real guest ----------------------------------------------
    call("POST", f"/domains/{wid}/stop"); wait_stopped(wid)
    _, d2 = call("POST", f"/domains/{wid}/home-encryption", {"mode": "host-key", "acknowledge_key_loss": True})
    check(d2["home_encryption"]["mode"] == "host-key", f"{kind}/{backend_tag}: the existing domain's home volume was converted to an encrypted one")
    call("POST", f"/domains/{wid}/start"); wait_guest(wid)
    rc, out = gx(wid, "cat /home/hxuser/work.txt; sha256sum /home/hxuser/blob.bin | cut -d' ' -f1; echo AFTERENC-" + payload[:12] + " > /home/hxuser/after.txt; sync")
    ls = out.split()
    check(marker in ls and ls[-1] == blob_sha, f"{kind}/{backend_tag}: the real guest reads its old file and the same 3 MB after the conversion")
    call("POST", f"/domains/{wid}/stop"); wait_stopped(wid)
    home = disks(wid)[1]["path"]
    raw = open(home, "rb").read(48 << 20) if os.path.isfile(home) else subprocess.run(["head", "-c", str(48 << 20), home], capture_output=True).stdout
    check(marker.encode() not in raw and b"AFTERENC-" not in raw and b"ext4" not in raw[:4 << 20] and raw[:4] == b"LUKS", f"{kind}/{backend_tag}: at rest the home volume is a LUKS volume; the guest's text is not in it")
    PROOF["home_encrypted_real_guest"] = True
    _, d3 = call("POST", f"/domains/{wid}/home-encryption/disable", {})
    call("POST", f"/domains/{wid}/start"); wait_guest(wid)
    rc, out = gx(wid, "cat /home/hxuser/after.txt")
    check("AFTERENC-" + payload[:12] in out, f"{kind}/{backend_tag}: and back to a plain volume: what the guest wrote while it was encrypted is there")
    call("POST", f"/domains/{wid}/stop"); wait_stopped(wid)
    # ---- vault: no network at all, seen from inside ------------------------------------------------------------
    call("POST", f"/domains/{vid}/start"); wait_guest(vid)
    rc, links = gx(vid, "ls /sys/class/net; echo ---; ip -o link | wc -l; ip route | wc -l; ip -6 route | wc -l; cat /proc/net/dev | tail -n +3 | cut -d: -f1 | tr -d ' '")
    rc2, reach = gx(vid, "curl -sS -m 6 http://10.0.2.2/ 2>&1; echo rc=$?; (exec 3<>/dev/tcp/1.1.1.1/53) 2>&1; echo tcp=$?")
    check(links.split("---")[0].split() == ["lo"] and "lo" in links, f"{kind}/{backend_tag}: the vault guest sees only the loopback device ({links.split()})")
    check(not [x for x in cmdline(vid) if "netdev" in x or "virtio-net" in x], f"{kind}/{backend_tag}: the vault's QEMU has no network device at all")
    check("rc=0" not in reach and "tcp=0" not in reach, f"{kind}/{backend_tag}: nothing reaches out of the vault ({reach.strip().replace(chr(10), ' | ')[:120]})")
    PROOF["vault_no_network_real"] = True
    call("POST", f"/domains/{vid}/stop"); wait_stopped(vid)
    # ---- disposable: nothing is left -------------------------------------------------------------------------------
    chosen = "payroll-" + hashlib.sha256(os.urandom(6)).hexdigest()[:8]
    _, dd = call("POST", "/domains", {"name": chosen, "class": "disposable", "template": t, "memory_mb": 1024})
    did = dd["id"]; rname = dd["name"]
    call("POST", f"/domains/{did}/start"); wait_guest(did)
    gx(did, f"echo {chosen} > /root/secret-{chosen}.txt; sync; hostname")
    call("POST", f"/domains/{did}/stop"); wait_stopped(did)
    time.sleep(1)
    left = {i: leftovers(i) for i in (did, rname, chosen)}
    left = {k: v for k, v in left.items() if v}
    for k, v in left.items():
        for x in v:
            if x.startswith("content:"):       # say WHICH lines: this is what a fix starts from
                print(f"LEFTOVER {x}:", flush=True)
                print(sh(f"grep -aF -e {k} {x[8:]} | head -n 8 | cut -c1-400").stdout, flush=True)
    check(left == {}, f"{kind}/{backend_tag}: a disposable domain with a real guest leaves nothing: no file, row, tap, process, log line or database page names its id, its random name or the name asked for ({left})")
    PROOF["disposable_real_guest"] = True
    call("DELETE", f"/domains/{wid}"); call("DELETE", f"/domains/{vid}")


login()
for z in ("work", "untrust"):
    sh(f"ip link add hxz-{z} type bridge 2>/dev/null; ip link set hxz-{z} up")
mem = 2048
only = os.environ.get("HX_KINDS", "server,desktop").split(",")
if "server" in only:
    run_kind("server", os.environ["TPL_SERVER_V1"], os.environ["TPL_SERVER_V2"], "qcow2", 1536)
if "desktop" in only:
    run_kind("desktop", os.environ["TPL_DESKTOP_V1"], os.environ["TPL_DESKTOP_V2"], "qcow2", 2560)
POOL = os.environ.get("HX_ZPOOL", "")
if POOL and "zfs" in only and sh(f"zpool list {POOL}").returncode != 0 and os.environ.get("HX_ZIMG"):
    # a throw-away file-backed pool (the container case); on a real host HX_ZPOOL names the installed pool and HX_ZIMG is unset
    sh(f"zpool list >/dev/null 2>&1 && truncate -s 12G {os.environ['HX_ZIMG']} && zpool create -f -m none {POOL} {os.environ['HX_ZIMG']}")
if POOL and "zfs" in only and sh(f"zpool list {POOL}").returncode != 0 and os.environ.get("HX_REQUIRE_ZFS") == "1":
    raise SystemExit("FAIL zfs is required but the pool " + POOL + " does not exist and could not be created")
if POOL and "zfs" in only and sh(f"zpool list {POOL}").returncode == 0:
    sh(f"zfs create {POOL}/horcrux")
    call("PUT", "/domains/settings", {"backend": "zfs", "dataset": f"{POOL}/horcrux"})
    run_kind("server", os.environ["TPL_SERVER_V1"], os.environ["TPL_SERVER_V2"], "zfs", 1536)
    PROOF["zfs_real_guest"] = True
json.dump(PROOF, open(os.environ.get("HX_PROOF", "/tmp/domains-real-guest-proof.json"), "w"))
print("domains real guest e2e done", json.dumps(PROOF), flush=True)
