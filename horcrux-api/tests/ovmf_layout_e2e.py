#!/usr/bin/env python3
"""Driven by ovmf_layout_e2e.sh: real QEMU + OVMF. A UEFI VM whose EFI variable
store has the 4 MiB layout (the first 540672 bytes of a 1 MiB Proxmox efidisk)
must boot with the matching 4 MiB OVMF code; a store no installed firmware
matches is refused at start (never a #GP inside OVMF)."""
import json
import os
import shutil
import signal
import ssl
import struct
import subprocess
import time
import urllib.error
import urllib.request

API = "https://127.0.0.1:8006/api"
CTX = ssl.create_default_context()
CTX.check_hostname = False
CTX.verify_mode = ssl.CERT_NONE
TOKEN = None


def call(method, path, body=None, ok=(200, 201, 202, 204)):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(API + path, data=data, method=method)
    req.add_header("Content-Type", "application/json")
    if TOKEN:
        req.add_header("Authorization", "Bearer " + TOKEN)
    try:
        with urllib.request.urlopen(req, context=CTX, timeout=240) as r:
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


def sh(cmd, env=None, check_rc=True):
    r = subprocess.run(cmd, shell=True, capture_output=True, text=True, env={**os.environ, **(env or {})})
    if check_rc and r.returncode != 0:
        raise SystemExit(f"FAIL sh {cmd}\n{r.stdout}\n{r.stderr}")
    return r




def wait_serial(path, needle, secs):
    end = time.time() + secs
    txt = ""
    while time.time() < end:
        try:
            txt = open(path, errors="replace").read()
        except OSError:
            txt = ""
        if needle in txt or "Exception Type" in txt:
            return txt
        time.sleep(1)
    return txt


def boots_ok(txt):
    return "Exception Type" not in txt and ("BdsDxe" in txt or "UEFI" in txt)


_, r = call("POST", "/auth/login", {"username": "admin", "password": "admin"}, ok=(200,))
TOKEN = r.get("ticket") or r.get("token")

D = "/usr/share/OVMF"
V4 = f"{D}/OVMF_VARS_4M.fd"
C2 = f"{D}/OVMF_CODE.fd"
HAVE_2M = os.path.exists(C2) and os.path.getsize(C2) < (3 << 20)
check(os.path.getsize(V4) == 540672, "control: the host's 4M variable template is 540672 bytes")

# ---- the old behaviour as a positive control: 2M code + 4M store => CPU exception
if HAVE_2M:
    sh(f"cp {V4} /tmp/ctl-vars.fd")
    log = "/tmp/ctl-serial.log"
    p = subprocess.Popen(
        f"exec qemu-system-x86_64 -machine q35 -m 256 -display none -serial file:{log} "
        f"-drive if=pflash,format=raw,readonly=on,file={C2} -drive if=pflash,format=raw,file=/tmp/ctl-vars.fd",
        shell=True,
    )
    txt = wait_serial(log, "Exception Type", 40)
    p.kill()
    check("Exception Type" in txt, "control: 2 MiB code with a 4 MiB store crashes OVMF with a CPU exception (the reported bug)")
else:
    print("note - no 2 MiB OVMF code here: positive control skipped", flush=True)


def disk0(vm_id):
    return call("GET", f"/vms/{vm_id}")[1]["disks"][0]["path"]


def store_path(vm_id):
    return os.path.splitext(disk0(vm_id))[0] + ".efivars.qcow2"


def new_vm(vm_id):
    call("POST", "/vms", {"id": vm_id, "name": vm_id, "hypervisor": "qemu", "architecture": "x86_64", "cpus": 1, "memory": 256,
                          "disk_size": 1, "status": "stopped", "display": {"protocol": "none", "video": "std", "sound": "none"},
                          "hardware": {"nets": [], "firmware": "ovmf"}})


def proxmox_efidisk_head(dst):
    """First 540672 bytes of a 1 MiB efidisk volume (a 4M OVMF_VARS in a 1 MiB volume)."""
    sh(f"cp {V4} /tmp/efidisk0.raw && truncate -s 1M /tmp/efidisk0.raw")
    sh(f"head -c 540672 /tmp/efidisk0.raw > {dst}")


def boot(vm_id):
    """Start, wait for OVMF's serial output, return (qemu argv, serial text)."""
    ser = os.path.splitext(disk0(vm_id))[0] + ".serial.log"
    code, e = call("POST", f"/vms/{vm_id}/start", ok=None)
    check(code in (200, 201, 202, 204), f"{vm_id} starts ({code} {e})")
    txt = wait_serial(ser, "BdsDxe", 60)
    cl = sh("ps -eo args | grep '[q]emu-system.*" + vm_id + "'", check_rc=False).stdout
    call("POST", f"/vms/{vm_id}/stop", ok=None)
    time.sleep(2)
    return cl, txt


def refused(vm_id):
    code, e = call("POST", f"/vms/{vm_id}/start", ok=None)
    call("POST", f"/vms/{vm_id}/stop", ok=None)
    return code, json.dumps(e)


def vars_arg(cl):
    return [a for a in cl.split() if "id=drive-efivars" in a]


# ---- 1. raw 4M store under the efivars name (Proxmox efidisk head; the content decides the format)
new_vm("pve-raw")
proxmox_efidisk_head(store_path("pve-raw"))
cl, txt = boot("pve-raw")
check("OVMF_CODE_4M" in cl, "the 4 MiB code is chosen for a 4 MiB store")
check(vars_arg(cl) and "format=raw" in vars_arg(cl)[0], f"a raw store is opened as raw ({vars_arg(cl)})")
check(boots_ok(txt), "OVMF boots with the Proxmox-style 4M store (no CPU exception)")
check(os.path.getsize(store_path("pve-raw")) == 540672, "the existing store was kept as is")

# ---- 2. the same store as qcow2 (what the importers write)
new_vm("pve-qcow2")
proxmox_efidisk_head("/tmp/h.raw")
sh(f"qemu-img convert -f raw -O qcow2 /tmp/h.raw {store_path('pve-qcow2')}")
cl, txt = boot("pve-qcow2")
check("OVMF_CODE_4M" in cl and vars_arg(cl) and "format=qcow2" in vars_arg(cl)[0], f"a qcow2 4M store gets the 4M code and format=qcow2 ({vars_arg(cl)})")
check(boots_ok(txt), "OVMF boots with the qcow2 4M store")

# ---- 3. a new VM gets a consistent 4M pair
new_vm("fresh")
cl, txt = boot("fresh")
check(boots_ok(txt) and os.path.exists(store_path("fresh")), "a new UEFI VM boots and gets its own store")
check("540672" in sh(f"qemu-img info --output=json {store_path('fresh')}").stdout, "the new store has the 4M layout")

# ---- 4. a 2M store
new_vm("old2m")
sh(f"truncate -s 131072 {store_path('old2m')}")
if HAVE_2M:
    cl, txt = boot("old2m")
    check("OVMF_CODE.fd" in cl and boots_ok(txt), "a 2M store gets the 2M code when it is installed")
else:
    code, msg = refused("old2m")
    check(code >= 400 and "no matching" in msg and "2 MiB" in msg, f"a 2M store without 2M firmware is refused clearly ({code} {msg[:160]})")

# ---- 5. an odd-sized store, or one with a backing file, is refused
new_vm("junk")
sh(f"truncate -s 4096 {store_path('junk')}")
code, msg = refused("junk")
check(code >= 400 and "unsupported size" in msg, f"an odd-sized store is refused ({code} {msg[:160]})")
new_vm("backed")
sh(f"qemu-img create -q -f qcow2 /tmp/base.qcow2 540672 && qemu-img create -q -f qcow2 -b /tmp/base.qcow2 -F qcow2 {store_path('backed')}")
code, msg = refused("backed")
check(code >= 400 and "backing" in msg, f"a store with a backing file is refused ({code} {msg[:160]})")

print("ALL OK")
