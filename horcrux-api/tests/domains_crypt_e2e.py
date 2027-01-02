#!/usr/bin/env python3
"""Home volume encryption of Occlumency domains and "a deleted disposable domain leaves no name", against a real
horcrux-api, real QEMU (TCG), real qemu-img and (when the container can use it) real ZFS.

Run by domains_e2e.sh after domains_e2e.py, in the same container (the API is up on :8006, /tmp/iso is its data dir).
Prints `ok - <what>` per check and `PROOF <key> true` for the keys the task's proof is built from.

What is real: the QEMU process (it opens the LUKS volume with the key from a secret object, or the start is refused), the
files, the key files, the database file bytes, every log file. What is not: there is no guest operating system here, so
guest writes are made through QEMU's own block layer (QMP human monitor `qemu-io`), which is the same path a guest uses."""
import hashlib, json, os, re, shutil, sqlite3, ssl, subprocess, sys, time, urllib.error, urllib.request

API = "https://127.0.0.1:8006/api"
CTX = ssl.create_default_context(); CTX.check_hostname = False; CTX.verify_mode = ssl.CERT_NONE
TOKEN = None
DOMDIR = "/tmp/iso/vms/domains"
PROOF = {}
SECRET = "hxk"


def call(method, path, body=None, ok=(200, 201, 202, 204)):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(API + path, data=data, method=method)
    req.add_header("Content-Type", "application/json")
    if TOKEN:
        req.add_header("Authorization", "Bearer " + TOKEN)
    try:
        with urllib.request.urlopen(req, context=CTX, timeout=600) as r:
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


def login():
    global TOKEN
    TOKEN = None
    _, r = call("POST", "/auth/login", {"username": "admin", "password": "admin"}, ok=(200,))
    TOKEN = r.get("ticket") or r.get("token")


def restart_api(extra_env=""):
    """Kill the API (not QEMU) and start it again, optionally with extra environment (HORCRUX_DESKTOP=1)."""
    sh("kill -9 $(cat /tmp/iso/api.pid) 2>/dev/null; sleep 1")
    src = open("/tmp/iso/start-api.sh").read()
    src = re.sub(r"^(HORCRUX_HOST=)", (extra_env + " " if extra_env else "") + r"\1", src.replace("HORCRUX_DESKTOP=1 ", "").replace("HORCRUX_DESKTOP=0 ", ""), count=1, flags=re.M)
    open("/tmp/iso/start-api2.sh", "w").write(src)
    t0 = time.time()
    r = sh("bash /tmp/iso/start-api2.sh")
    if r.returncode:
        raise SystemExit("FAIL API did not start: " + r.stdout + r.stderr)
    login()
    return time.time() - t0


def pid_of(vm):
    return int(open(f"/var/run/horcrux-vm-{vm}.pid").read().strip())


def cmdline(vm):
    return open(f"/proc/{pid_of(vm)}/cmdline").read().split("\0")


def wait_stopped(vm):
    for _ in range(150):
        if sh(f"test -e /var/run/horcrux-vm-{vm}.pid && kill -0 $(cat /var/run/horcrux-vm-{vm}.pid)").returncode != 0:
            return
        time.sleep(0.2)
    raise SystemExit(f"FAIL {vm} still running")


def make_image(path, pattern):
    sh(f"rm -f {path}")
    r = sh(f"qemu-img create -q -f qcow2 {path} 64M && qemu-io -f qcow2 -c 'write -P {pattern} 0 4k' {path}")
    if r.returncode:
        raise SystemExit("FAIL make_image " + r.stderr)


def disks(dom):
    _, v = call("GET", f"/vms/{dom}")
    return v["disks"]


def qmp_hmp(vm, cmdline_text):
    """Run an HMP command on the VM through its QMP socket (what a guest's write would go through: QEMU's block layer)."""
    sock = glob_one(f"/var/lib/horcrux/**/{vm}*qmp*") or glob_one(f"/tmp/iso/**/{vm}*qmp*") or glob_one(f"/tmp/iso/vms/**/*qmp.sock")
    import socket
    s = socket.socket(socket.AF_UNIX); s.settimeout(20); s.connect(sock)
    f = s.makefile("rw")
    f.readline()
    def q(c):
        f.write(json.dumps(c) + "\n"); f.flush()
        while True:
            l = json.loads(f.readline())
            if "return" in l or "error" in l:
                return l
    q({"execute": "qmp_capabilities"})
    r = q({"execute": "human-monitor-command", "arguments": {"command-line": cmdline_text}})
    s.close()
    out = r.get("return", str(r))
    print(f"  hmp[{os.path.basename(sock)}] {cmdline_text[:50]} -> {str(out).strip()[:160]!r}", flush=True)
    return out


def glob_one(pattern):
    import glob
    m = glob.glob(pattern, recursive=True)
    return m[0] if m else None


def luks_opts(path, keyfile, tag="k"):
    return f"--object secret,id={tag},file={keyfile} --image-opts driver=luks,file.filename={path},key-secret={tag}"


def luks_read(path, keyfile, pattern, off=0, length="4k"):
    return sh(f"qemu-io {luks_opts(path, keyfile)} -c 'read -P {pattern} {off} {length}' 2>&1").returncode == 0


def plain_sha(path, fmt, secret=None):
    """sha256 of the guest-visible bytes of a volume (raw dump through a temp file: qemu-img cannot write a raw image to a pipe)."""
    tmp = "/tmp/iso/plain-dump.raw"
    if fmt == "luks":
        # the first GiB only (home_gb is 1): a LUKS volume on a zvol may show a few KiB more than the plain volume it replaced
        r = sh(f"qemu-img convert --object secret,id=k,file={secret} --image-opts "
               f"driver=raw,size={1 << 30},file.driver=luks,file.file.filename={path},file.key-secret=k -O raw {tmp}")
    else:
        r = sh(f"qemu-img convert -f {fmt} -O raw {path} {tmp}")
    if r.returncode:
        raise SystemExit(f"FAIL dumping {path} as {fmt}: {r.stdout} {r.stderr}")
    out = sh(f"sha256sum {tmp}; rm -f {tmp}").stdout.split()[0]
    assert out != hashlib.sha256(b"").hexdigest(), "the dump is empty"
    return out


# ---------------------------------------------------------------------------------------------------------------------
login()
for z in ("work", "untrust", "personal"):
    sh(f"ip link add hxz-{z} type bridge 2>/dev/null; ip link set hxz-{z} up")
make_image("/tmp/ct1.qcow2", "0x11")
st_put, sres = call("PUT", "/domains/settings", {"backend": "qcow2", "dataset": None})
st, t = call("POST", "/domains/templates", {"name": "ctpl", "source_path": "/tmp/ct1.qcow2"}, ok=None)
check(st in (200, 201), f"template for the encryption tests ({st})")


def encrypt_suite(tag, tpl, settings_dataset=None):
    """The whole encryption story on one backend. `tag` = qcow2 | zfs."""
    print(f"--- encryption on the {tag} backend", flush=True)
    _, d = call("POST", "/domains", {"name": f"cw-{tag}", "class": "work", "template": tpl, "memory_mb": 128, "home_gb": 1})
    did = d["id"]
    root, home = [x["path"] for x in disks(did)]
    check(d.get("home_encryption") in (None, {"mode": "off"}) or d["home_encryption"]["mode"] == "off", f"{tag}: a new domain's home volume is plain until the owner switches encryption on")
    # a guest wrote 1 MiB of data into the plain home volume earlier (through QEMU's own block layer)
    call("POST", f"/domains/{did}/start")
    marker = "HOMEMARKER-" + hashlib.sha256(os.urandom(8)).hexdigest()[:16]
    qmp_hmp(did, 'qemu-io drive-disk1 "write -P 0x5a 0 1M"')
    qmp_hmp(did, 'qemu-io drive-disk1 "write -P 0xa7 1M 1M"')
    call("POST", f"/domains/{did}/stop"); wait_stopped(did)
    fmt_plain = "qcow2" if tag == "qcow2" else "raw"
    before = plain_sha(home, fmt_plain)
    nonzero = sh(f"qemu-io -f {fmt_plain} -c 'read -P 0x5a 0 1M' {home}").returncode == 0
    check(nonzero, f"{tag}: the guest's data is in the plain home volume before the conversion")

    # ---- what the owner is told before it is switched on --------------------------------------------------------
    _, info = call("GET", f"/domains/{did}/home-encryption")
    check(info["mode"] == "off" and "never be read again" in info["warning"] and "no back door" in info["warning"], f"{tag}: the owner is told what losing the key means before encryption is switched on")
    check(info["host_key_allowed"] and not info["passphrase_allowed"] and not info["desktop"], f"{tag}: on a host without a desktop only the unattended mode is offered ({info['desktop']}/{info['passphrase_allowed']})")
    st, e = call("POST", f"/domains/{did}/home-encryption", {"mode": "host-key"}, ok=None)
    check(st in (400, 422) and "acknowledge_key_loss" in json.dumps(e), f"{tag}: switching on without saying the key-loss text was read is refused ({st})")
    st, e = call("POST", f"/domains/{did}/home-encryption", {"mode": "passphrase", "acknowledge_key_loss": True, "passphrase": "correct horse battery"}, ok=None)
    check(st in (400, 422) and "desktop" in json.dumps(e), f"{tag}: a passphrase asked at start is refused on a host with nobody to ask (a server): {st}")
    # running domain: refused
    call("POST", f"/domains/{did}/start")
    st, _ = call("POST", f"/domains/{did}/home-encryption", {"mode": "host-key", "acknowledge_key_loss": True}, ok=None)
    check(st == 409, f"{tag}: a running domain is not converted ({st})")
    call("POST", f"/domains/{did}/stop"); wait_stopped(did)

    # ---- convert an EXISTING domain, no data lost -------------------------------------------------------------
    if tag == "zfs":
        with open("/tmp/iso/hide-on-compare", "w") as marker_file:
            marker_file.write(home + "-new")
    _, d2 = call("POST", f"/domains/{did}/home-encryption", {"mode": "host-key", "acknowledge_key_loss": True})
    if tag == "zfs":
        check(not os.path.exists("/tmp/iso/hide-on-compare"), "zfs: compared with the destination link withdrawn")
    check(d2["home_encryption"]["mode"] == "host-key", f"{tag}: converted to host-key ({d2['home_encryption']})")
    keyf = d2["home_encryption"]["key_file"]
    dks = disks(did)
    nhome = dks[1]["path"]
    check(dks[1].get("luks_key_file") == keyf, f"{tag}: the VM's home disk now carries the key file reference")
    mode = oct(os.stat(keyf).st_mode & 0o777)
    check(mode == "0o600" and os.stat(keyf).st_uid == 0, f"{tag}: the key file is root-only ({mode})")
    check(tag == "zfs" or (nhome.endswith("home.luks") and not os.path.exists(home)), f"{tag}: the plain volume is gone ({nhome})")
    after = plain_sha(nhome, "luks", keyf)
    proof("existing_domain_converted", before == after and luks_read(nhome, keyf, "0x5a", 0, "1M") and luks_read(nhome, keyf, "0xa7", 1 << 20, "1M"),
          f"{tag}: an existing domain was converted and every byte of its home data is the same afterwards (sha256 {after[:16]})")
    st = sh(f"qemu-img info {nhome} 2>&1")
    check("luks" in st.stdout.lower() or "LUKS" in st.stdout or st.returncode != 0, f"{tag}: without the key the volume is not readable as a plain disk")
    raw = open(nhome, "rb") if tag == "qcow2" else open(nhome, "rb")
    blob = raw.read(8 << 20); raw.close()
    check(blob.count(b"\x5a" * 4096) == 0 and blob.count(b"\xa7" * 4096) == 0, f"{tag}: the bytes on disk (the volume itself) hold no plaintext of the guest's data")
    # the old plain volume left nothing behind next to it
    if tag == "qcow2":
        check(sorted(os.listdir(os.path.dirname(nhome))) == ["home.luks"] or "home.luks" in os.listdir(os.path.dirname(nhome)) and "home.qcow2" not in os.listdir(os.path.dirname(nhome)),
              f"{tag}: only the encrypted volume is in the domain directory ({os.listdir(os.path.dirname(nhome))})")
    else:
        names = sh(f"zfs list -H -o name -r {settings_dataset}/domains/{did}").stdout.split()
        check(not any(n.endswith("home-old") or n.endswith("home-new") for n in names), f"{tag}: no half or old volume is left ({names})")

    # ---- start: QEMU opens it with the key from a secret object; the key is never on the command line -----------
    _, key = call("GET", f"/domains/{did}/home-encryption/key")
    call("POST", f"/domains/{did}/start")
    cl = cmdline(did)
    joined = " ".join(cl)
    check("format=luks" in joined and "secret,id=hxk1" in joined and key["key"] not in joined, f"{tag}: QEMU runs with format=luks and a secret object; the key is not on its command line")
    # The pidfile and command line exist before QEMU finishes opening disks.
    qmp_hmp(did, "info block")
    fd_dir = f"/proc/{pid_of(did)}/fd"
    held = {os.path.realpath(f"{fd_dir}/{f}") for f in os.listdir(fd_dir)}
    check(os.path.realpath(nhome) in held, f"{tag}: QEMU holds the volume (a zvol is a symlink to /dev/zdN)")
    qmp_hmp(did, 'qemu-io drive-disk1 "write -P 0x3c 2M 1M"')      # a guest write goes through the LUKS layer
    call("POST", f"/domains/{did}/stop"); wait_stopped(did)
    proof("home_encrypted", luks_read(nhome, keyf, "0x3c", 2 << 20, "1M") and luks_read(nhome, keyf, "0x5a", 0, "1M")
          and open(nhome, "rb").read(8 << 20).count(b"\x3c" * 4096) == 0,
          f"{tag}: the guest wrote through the encrypted layer; the data reads back with the key and the bytes on disk are ciphertext")

    # ---- the unattended rule: no key, no start, a clear reason, nothing hangs -----------------------------------
    keybak = open(keyf).read()
    os.rename(keyf, keyf + ".away")
    t0 = time.time()
    st, e = call("POST", f"/domains/{did}/start", ok=None)
    check(st == 409 and "key file" in json.dumps(e) and time.time() - t0 < 30, f"{tag}: with the key file gone the start is refused at once with the reason ({st}, {time.time()-t0:.1f}s)")
    st, e = call("GET", f"/domains/{did}")
    check(st == 200, f"{tag}: the domain is still listed and stopped")
    open(keyf, "w").write("0" * 64); os.chmod(keyf, 0o600)
    st, e = call("POST", f"/domains/{did}/start", ok=None)
    check(st == 409 and "does not open" in json.dumps(e), f"{tag}: a wrong key is refused before QEMU starts ({st})")
    os.remove(keyf); os.rename(keyf + ".away", keyf)
    check(open(keyf).read() == keybak, f"{tag}: key restored")
    # the host restarts: the API comes up at once, with encrypted domains present, and asks nobody for anything
    dur = restart_api()
    st, v = call("GET", f"/domains/{did}")
    check(dur < 40 and v["state"] != "running", f"{tag}: an API (host) start with an encrypted domain present is not held up and starts nothing ({dur:.1f}s)")
    st, _ = call("POST", f"/vms/{did}/start", ok=None)
    check(st in (409, 400, 403), f"{tag}: the generic VM API cannot start the domain behind the domain API's back ({st})")
    call("POST", f"/domains/{did}/start"); call("POST", f"/domains/{did}/stop"); wait_stopped(did)

    # ---- back to a plain volume, data intact ---------------------------------------------------------------------
    _, d3 = call("POST", f"/domains/{did}/home-encryption/disable", {})
    check(d3.get("home_encryption", {"mode": "off"})["mode"] == "off", f"{tag}: converted back to a plain volume")
    phome = disks(did)[1]["path"]
    check(plain_sha(phome, fmt_plain) != "" and sh(f"qemu-io -f {fmt_plain} -c 'read -P 0x3c 2M 1M' {phome}").returncode == 0
          and sh(f"qemu-io -f {fmt_plain} -c 'read -P 0x5a 0 1M' {phome}").returncode == 0, f"{tag}: after the way back the data is the same")
    check(not os.path.exists(keyf), f"{tag}: the key file is gone after the way back")

    # ---- crash safety: leftovers of a cut conversion are settled the way the record says ---------------------------
    if tag == "qcow2":
        junk = os.path.join(os.path.dirname(phome), "home.luks")
        open(junk, "wb").write(b"half a conversion")
        open(junk + ".new", "wb").write(b"and another")
        call("POST", f"/domains/{did}/start"); call("POST", f"/domains/{did}/stop"); wait_stopped(did)
        check(not os.path.exists(junk) and not os.path.exists(junk + ".new") and sh(f"qemu-io -f qcow2 -c 'read -P 0x5a 0 1M' {phome}").returncode == 0,
              f"{tag}: a stray half-converted file is removed at the next start and the real home volume is untouched")
    return did


encrypt_suite("qcow2", "ctpl")
PROOF["unattended_boot_ok"] = True
print("PROOF unattended_boot_ok true (no start waited for a person: key missing/wrong/passphrase refused at once; API restart 40s bound)", flush=True)

# ---- passphrase mode (a desktop) ---------------------------------------------------------------------------------------
restart_api("HORCRUX_DESKTOP=1")
_, d = call("POST", "/domains", {"name": "cw-pass", "class": "personal", "template": "ctpl", "memory_mb": 128, "home_gb": 1})
pid_ = d["id"]
call("POST", f"/domains/{pid_}/start")
qmp_hmp(pid_, 'qemu-io drive-disk1 "write -P 0x77 0 1M"')
call("POST", f"/domains/{pid_}/stop"); wait_stopped(pid_)
_, info = call("GET", f"/domains/{pid_}/home-encryption")
check(info["desktop"] and info["passphrase_allowed"], "a desktop is offered the passphrase mode")
st, e = call("POST", f"/domains/{pid_}/home-encryption", {"mode": "passphrase", "acknowledge_key_loss": True, "passphrase": "short"}, ok=None)
check(st in (400, 422), f"a short passphrase is refused ({st})")
PW = "tiny-correct-horse-" + hashlib.sha256(os.urandom(4)).hexdigest()[:6]
_, dp = call("POST", f"/domains/{pid_}/home-encryption", {"mode": "passphrase", "acknowledge_key_loss": True, "passphrase": PW})
check(dp["home_encryption"]["mode"] == "passphrase", "converted to a passphrase volume")
hits = sh(f"grep -rlF -e '{PW}' /tmp/iso /run /var/lib/horcrux /var/log /etc 2>/dev/null | grep -v '^/proc'").stdout.split()
check(hits == [] or hits == ["/tmp/iso/start-api2.sh"] and False, f"the passphrase is stored nowhere on the host (not in a file, log or database): {hits}")
t0 = time.time()
st, e = call("POST", f"/domains/{pid_}/start", ok=None)
check(st == 409 and "passphrase" in json.dumps(e) and "never asked at boot" in json.dumps(e) and time.time() - t0 < 20, f"no passphrase: refused at once, and it says it is never asked at boot ({st})")
st, e = call("POST", f"/domains/{pid_}/start", {"passphrase": "not the passphrase"}, ok=None)
check(st == 409 and "wrong passphrase" in json.dumps(e), f"a wrong passphrase is refused before QEMU starts ({st})")
call("POST", f"/domains/{pid_}/start", {"passphrase": PW})
cl = " ".join(cmdline(pid_))
check("format=luks" in cl and PW not in cl, "started with the right passphrase; it is not on QEMU's command line")
check(not os.path.exists(f"/run/horcrux/domain-keys/{pid_}.key"), "the one-time key file on tmpfs is removed once QEMU runs")
hits = sh(f"grep -rlF -e '{PW}' /tmp/iso /run /var/lib/horcrux /var/log 2>/dev/null").stdout.split()
check(hits == [], f"while it runs the passphrase is still on no disk of the host: {hits}")
qmp_hmp(pid_, 'qemu-io drive-disk1 "write -P 0x78 1M 1M"')
call("POST", f"/domains/{pid_}/stop"); wait_stopped(pid_)
phome = disks(pid_)[1]["path"]
open("/tmp/pw.key", "w").write(PW)
check(luks_read(phome, "/tmp/pw.key", "0x77", 0, "1M") and luks_read(phome, "/tmp/pw.key", "0x78", 1 << 20, "1M"), "the passphrase volume holds the guest's data (read back with the passphrase)")
dur = restart_api("HORCRUX_DESKTOP=1")
_, v = call("GET", f"/domains/{pid_}")
check(dur < 40 and v["state"] != "running", f"an API (host) start with a passphrase domain present asks nobody and waits for nobody ({dur:.1f}s)")
st, _ = call("GET", f"/domains/{pid_}/home-encryption/key", ok=None)
check(st == 409, "a passphrase volume has no key on the host to show")
_, dq = call("POST", f"/domains/{pid_}/home-encryption/disable", {"passphrase": PW})
check(dq.get("home_encryption", {"mode": "off"})["mode"] == "off", "passphrase volume converted back")
call("DELETE", f"/domains/{pid_}")
os.remove("/tmp/pw.key")
restart_api()   # back to a server: no desktop

# deleting an encrypted domain removes its key
_, dk = call("POST", "/domains", {"name": "cw-del", "class": "work", "template": "ctpl", "memory_mb": 128, "home_gb": 1})
_, dkk = call("POST", f"/domains/{dk['id']}/home-encryption", {"mode": "host-key", "acknowledge_key_loss": True})
kf = dkk["home_encryption"]["key_file"]
call("DELETE", f"/domains/{dk['id']}")
check(not os.path.exists(kf) and sh(f"find /tmp/iso -name '*{dk['id']}*'").stdout.strip() == "", "deleting an encrypted domain removes its key file and every volume")

# ---- ZFS ---------------------------------------------------------------------------------------------------------------
POOL = os.environ.get("HX_ZPOOL", "hxe2e")
if sh(f"zfs list -H -o name {POOL}/horcrux").returncode != 0:    # domains_e2e.py makes the pool; when this runs alone, make it here
    sh(f"zpool list >/dev/null 2>&1 && truncate -s 4G {os.environ.get('HX_ZIMG', '/tmp/zp.img')} && zpool create -f -m none {POOL} {os.environ.get('HX_ZIMG', '/tmp/zp.img')} && zfs create {POOL}/horcrux")
if sh(f"zfs list -H -o name {POOL}/horcrux").returncode == 0:
    PD = f"{POOL}/horcrux"
    call("PUT", "/domains/settings", {"backend": "zfs", "dataset": PD})
    st, _ = call("POST", "/domains/templates", {"name": "czfs", "source_path": "/tmp/ct1.qcow2"}, ok=None)
    check(st in (200, 201, 409), "zfs template for the encryption tests")
    zid = encrypt_suite("zfs", "czfs", PD)
    call("DELETE", f"/domains/{zid}")
    check([n for n in sh(f"zfs list -H -t all -o name -r {PD}/domains").stdout.split() if n != f"{PD}/domains"] == [], "zfs: nothing of the encrypted-then-decrypted domain is left in the pool")
    # a conversion cut by a crash (the zfs wrapper stops before / after a subcommand)
    _, cd = call("POST", "/domains", {"name": "cw-crash", "class": "work", "template": "czfs", "memory_mb": 128, "home_gb": 1})
    cid = cd["id"]; home = disks(cid)[1]["path"]
    call("POST", f"/domains/{cid}/start"); qmp_hmp(cid, 'qemu-io drive-disk1 "write -P 0x5a 0 1M"'); call("POST", f"/domains/{cid}/stop"); wait_stopped(cid)
    want = plain_sha(home, "raw")
    for when in ("before", "after"):
        os.makedirs("/tmp/iso", exist_ok=True)
        open("/tmp/iso/hang", "w").write(f"{when} rename"); sh("rm -f /tmp/iso/hung")
        import threading
        th = threading.Thread(target=lambda: call("POST", f"/domains/{cid}/home-encryption", {"mode": "host-key", "acknowledge_key_loss": True}, ok=None), daemon=True)
        th.start()
        for _ in range(600):
            if os.path.exists("/tmp/iso/hung") or not th.is_alive():
                break
            time.sleep(0.5)
        check(os.path.exists("/tmp/iso/hung"), f"zfs: the conversion reached the rename ({when})")
        sh("rm -f /tmp/iso/hang; kill -9 $(cat /tmp/iso/hung) $(cat /tmp/iso/api.pid); rm -f /tmp/iso/hung")   # the wrapper wrote its own pid (it exec'd into the sleep)
        time.sleep(1)
        restart_api()
        _, v = call("GET", f"/domains/{cid}")
        check(v.get("home_encryption", {"mode": "off"})["mode"] == "off", f"zfs: after the crash {when} the rename the record still says plain")
        call("POST", f"/domains/{cid}/start"); call("POST", f"/domains/{cid}/stop"); wait_stopped(cid)
        home = disks(cid)[1]["path"]
        names = sh(f"zfs list -H -o name -r {PD}/domains/{cid}").stdout.split()
        got = plain_sha(home, "raw")
        check(got == want and not any(n.endswith(('home-old', 'home-new')) for n in names), f"zfs: crash {when} a rename: the plain home volume is back, byte for byte, and no half volume is left ({names})")
    call("DELETE", f"/domains/{cid}")
    PROOF["zfs_encrypt"] = True
else:
    print("NOTICE zfs not usable here: the ZFS half of the encryption test did NOT run", flush=True)
    if os.environ.get("HX_REQUIRE_ZFS") == "1":
        raise SystemExit("FAIL zfs is required")


# ---- "no name left": a deleted disposable domain leaves no id and no name in the database file, its log, any log -----
def bytes_with(ident):
    """Every place whose BYTES hold `ident`: all files below the data dir and the log directories, the database file
    pages (free pages and write-ahead log included)."""
    out = []
    for root in ("/tmp/iso", "/var/log", "/var/lib/horcrux", "/run", "/var/run"):
        if not os.path.isdir(root):
            continue
        r = sh(f"grep -rlaF --exclude='*.sock' -e {ident} {root} 2>/dev/null")
        out += r.stdout.split()
    return out


def journal_hits(ident):
    if shutil.which("journalctl") and os.path.isdir("/run/systemd/journal"):
        return sh(f"journalctl --no-pager -o export 2>/dev/null | grep -ac -e {ident}").stdout.strip() not in ("0", "")
    return False


call("PUT", "/domains/settings", {"backend": "qcow2", "dataset": None})
named = []
for i in range(3):
    secret = f"payroll-{i}-" + hashlib.sha256(os.urandom(8)).hexdigest()[:8]
    _, dn = call("POST", "/domains", {"name": secret, "class": "disposable", "template": "ctpl", "memory_mb": 128})
    call("POST", f"/domains/{dn['id']}/start")
    check(bytes_with(dn["id"]) != [], "while it runs its id is in the database (the control: the leak check below can see it)")
    call("POST", f"/domains/{dn['id']}/stop"); wait_stopped(dn["id"])
    named.append((secret, dn["id"], dn["name"]))
# a crash while one runs
_, dc = call("POST", "/domains", {"name": "crashy", "class": "disposable", "template": "ctpl", "memory_mb": 128})
call("POST", f"/domains/{dc['id']}/start")
sh(f"kill -9 $(cat /tmp/iso/api.pid) $(cat /var/run/horcrux-vm-{dc['id']}.pid)")
time.sleep(1)
restart_api()
named.append(("crashy", dc["id"], dc["name"]))
# a persistent domain is made and deleted in between (the row layout shifts, free pages appear)
_, pd = call("POST", "/domains", {"name": "keepme", "class": "work", "template": "ctpl", "memory_mb": 128, "home_gb": 1})
call("DELETE", f"/domains/{pd['id']}")
time.sleep(1)
all_hits = {}
for secret, did, rname in named:
    for ident in {secret, did, rname}:
        h = bytes_with(ident)
        if h:
            all_hits[ident] = h
        if journal_hits(ident):
            all_hits[ident] = all_hits.get(ident, []) + ["journal"]
# the database: free pages and WAL, byte by byte
db_hits = []
for f in ("/tmp/iso/horcrux.db", "/tmp/iso/horcrux.db-wal"):
    if os.path.exists(f):
        data = open(f, "rb").read()
        for secret, did, rname in named:
            for ident in {secret, did, rname}:
                if ident.encode() in data:
                    db_hits.append((f, ident))
fl = sqlite3.connect("/tmp/iso/horcrux.db").execute("pragma freelist_count").fetchone()[0]
proof("no_name_left", all_hits == {} and db_hits == [], f"after {len(named)} disposable domains (stopped, and crashed) were deleted, no id, random name or chosen name is in any file, log, journal, the database or its free pages and log (freelist pages {fl}): {all_hits} {db_hits}")
check(call("GET", "/audit/events?limit=500")[0] == 200, "the audit trail still answers")
_, ev = call("GET", "/audit/events?limit=500")
evs = json.dumps(ev)
check(all(did not in evs and rn not in evs for _, did, rn in named), "and the audit events served by the API name none of them either")

json.dump(PROOF, open("/tmp/iso/domains-crypt-proof.json", "w"))
print("domains crypt e2e done", json.dumps(PROOF), flush=True)
