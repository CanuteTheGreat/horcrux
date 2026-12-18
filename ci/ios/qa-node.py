#!/usr/bin/env python3
"""The real Horcrux node the iOS app's UI journey runs against (stdlib only; the macOS CI VM's system python).

  qa-node.py ensure <envfile>   sign in, make sure the QA VM exists and runs and its console is available, then write
                                <envfile> (HXC_QA_NODE, HXC_QA_FP, HXC_QA_USER, HXC_QA_PASSWORD, HXC_QA_VM)
  qa-node.py ensure-mobile <envfile>  create the disposable Debian guest used by the mobile parity test
  qa-node.py cleanup-mobile           remove that run’s disposable guest
  qa-node.py sessions           print the QA VM's console sessions (node-side stats) as JSON

Input (CI secrets; see ci/ios/qa-node-provision.sh for the node side):
  HXC_QA_NODE      https://host:port of a real node the runner can reach
  HXC_QA_USER      a PAM user of that node allowed to create/start the VM and open its console
  HXC_QA_PASSWORD
  HXC_QA_VM        default ios-qa
  HXC_QA_ISO       the guest's boot ISO on the node, default /var/lib/horcrux/images/tinycore.iso (Tiny Core Linux:
                   boots to an X desktop in 512 MB, nothing to install)

The VM is (re)created when it is missing, so a node whose database was reset heals itself. The node's certificate is
self-signed; its SHA-256 is read here and handed to the UI test, which checks the app shows the same fingerprint
before it trusts it. Nothing secret is printed.
"""
import hashlib
import json
import os
import pathlib
import shlex
import socket
import ssl
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

NODE = os.environ["HXC_QA_NODE"].strip().rstrip("/")
USER = os.environ["HXC_QA_USER"].strip()
PASSWORD = os.environ["HXC_QA_PASSWORD"]
VM = os.environ.get("HXC_QA_VM", "").strip() or "ios-qa"
ISO = os.environ.get("HXC_QA_ISO", "").strip() or "/var/lib/horcrux/images/tinycore.iso"
u = urllib.parse.urlsplit(NODE)
HOST, PORT = u.hostname, u.port or 443

# The certificate is pinned by its fingerprint below, so this context skips the CA check on purpose.
CTX = ssl.create_default_context()
CTX.check_hostname = False
CTX.verify_mode = ssl.CERT_NONE


def fingerprint():
    with socket.create_connection((HOST, PORT), timeout=20) as s, CTX.wrap_socket(s, server_hostname=HOST) as t:
        der = t.getpeercert(binary_form=True)
    return ":".join(f"{b:02X}" for b in hashlib.sha256(der).digest())


FP = fingerprint()


def pinned_ok():
    return fingerprint() == FP


def call(method, path, body=None, token=None, ok=(200, 201, 202, 204), timeout=60):
    data = json.dumps(body).encode() if body is not None else None
    r = urllib.request.Request(NODE + "/api" + path, data=data, method=method)
    r.add_header("Content-Type", "application/json")
    if token:
        r.add_header("Authorization", "Bearer " + token)
    try:
        with urllib.request.urlopen(r, context=CTX, timeout=timeout) as resp:
            status, text = resp.status, resp.read().decode()
    except urllib.error.HTTPError as e:
        status, text = e.code, e.read().decode(errors="replace")
    if ok is not None and status not in ok:
        raise SystemExit(f"QA NODE FAIL {method} {path}: HTTP {status} {text[:300]}")
    try:
        return status, json.loads(text) if text else None
    except ValueError:
        return status, text


def login():
    _, r = call("POST", "/auth/login", {"username": USER, "password": PASSWORD}, ok=(200,))
    t = (r or {}).get("ticket") or (r or {}).get("token")
    if not t:
        raise SystemExit("QA NODE FAIL: login answered without a ticket")
    return t


def vm_row(tok):
    _, vms = call("GET", "/vms", token=tok)
    return next((v for v in vms or [] if v.get("id") == VM), None)


def ensure():
    tok = login()
    v = vm_row(tok)
    started = False
    if v is None:
        print(f"qa-node: creating VM {VM} (boots {os.path.basename(ISO)})", flush=True)
        call("POST", "/vms", {
            "id": VM, "name": VM, "hypervisor": "qemu", "architecture": "x86_64",
            "cpus": 1, "memory": 512, "disk_size": 1, "status": "stopped",
            "display": {"protocol": "vnc", "video": "std", "sound": "none", "relative_mouse": False},
            "hardware": {"nets": [], "cdrom": ISO, "boot": ["cdrom", "disk"]},
        }, token=tok)
        v = vm_row(tok)
    if (v or {}).get("status") != "running":
        print(f"qa-node: starting {VM} (was {(v or {}).get('status')})", flush=True)
        call("POST", f"/vms/{VM}/start", token=tok)
        started = True
    end = time.time() + 240
    st = {}
    while time.time() < end:
        _, st = call("GET", f"/console/{VM}/hxc/status", token=tok, ok=None)
        if isinstance(st, dict) and st.get("available"):
            break
        time.sleep(3)
    else:
        raise SystemExit(f"QA NODE FAIL: the console of {VM} is not available: {st}")
    # leftovers of an earlier run would only add to the counters; end them so the journey starts clean
    _, ss = call("GET", f"/console/{VM}/hxc/sessions", token=tok, ok=None)
    for s in ss if isinstance(ss, list) else []:
        call("DELETE", f"/console/{VM}/hxc/sessions/{s.get('id')}", token=tok, ok=None)
    if started:
        time.sleep(60)  # Tiny Core from power-on to its desktop (the screenshots want the desktop, not the boot text)
    if not pinned_ok():
        raise SystemExit("QA NODE FAIL: the node's certificate changed during the run")
    print(f"qa-node: {VM} running, console available, node certificate SHA-256 {FP}", flush=True)
    write_env(sys.argv[2], VM)


def write_env(path, vm):
    fd = os.open(path, os.O_CREAT | os.O_WRONLY | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w") as f:
        for k, val in (("HXC_QA_NODE", NODE), ("HXC_QA_FP", FP), ("HXC_QA_USER", USER), ("HXC_QA_PASSWORD", PASSWORD),
                       ("HXC_QA_VM", vm)):
            f.write(f"{k}={shlex.quote(val)}\n")


def mobile_vm():
    vm = os.environ["HXC_QA_MOBILE_VM"]
    if not vm.startswith("ios-mobile-") or not vm.removeprefix("ios-mobile-").isalnum():
        raise SystemExit("QA NODE FAIL: expected a disposable ios-mobile-* VM id")
    return vm


def ensure_mobile(path):
    vm = mobile_vm()
    image = os.environ["HXC_QA_MOBILE_IMAGE"]
    tok = login()
    call("POST", "/vms", {
        "id": vm, "name": vm, "hypervisor": "qemu", "architecture": "x86_64",
        "cpus": 2, "memory": 1536, "disk_size": 8, "status": "stopped",
        "display": {"protocol": "vnc", "video": "std", "sound": "none"},
        "hardware": {"nets": [], "boot": ["disk"], "guest_agent": True},
    }, token=tok)
    # Record ownership only after the create succeeds, so the caller can always clean up its VM.
    write_env(path, vm)
    call("POST", f"/vms/{vm}/import-disk", {"source": image}, token=tok, timeout=900)
    call("POST", f"/vms/{vm}/start", token=tok)
    endpoint = f"/vms/{vm}/console/guest-tools"
    for _ in range(60):
        _, info = call("GET", endpoint, token=tok)
        if info.get("guest_agent"):
            break
        time.sleep(5)
    else:
        raise SystemExit("QA NODE FAIL: QEMU guest agent did not answer")
    fixture = (pathlib.Path(__file__).resolve().parents[1] / "mobile-console-guest.sh").read_text()
    _, result = call("POST", f"/vms/{vm}/guest-exec",
                     {"path": "/bin/sh", "args": ["-c", fixture], "timeout_secs": 90},
                     token=tok, timeout=120)
    if result.get("exit_code") != 0:
        raise SystemExit("QA NODE FAIL: the mobile clipboard and display fixture did not start")
    call("POST", endpoint + "/install", {}, token=tok, ok=(202,))
    for _ in range(120):
        _, info = call("GET", endpoint, token=tok)
        status = info["last_install"]["state"]
        if status == "installed":
            print(f"qa-node: {vm} ready for mobile parity", flush=True)
            return
        if status != "installing":
            break
        time.sleep(5)
    raise SystemExit("QA NODE FAIL: guest tools did not install from the configured tools CD")


def cleanup_mobile():
    vm = mobile_vm()
    tok = login()
    call("POST", f"/vms/{vm}/stop", token=tok, ok=None)
    call("DELETE", f"/vms/{vm}", token=tok)


def sessions():
    tok = login()
    _, ss = call("GET", f"/console/{VM}/hxc/sessions", token=tok)
    print(json.dumps(ss, indent=1, sort_keys=True))


if __name__ == "__main__":
    cmd = sys.argv[1] if len(sys.argv) > 1 else ""
    if cmd == "ensure" and len(sys.argv) == 3:
        ensure()
    elif cmd == "ensure-mobile" and len(sys.argv) == 3:
        ensure_mobile(sys.argv[2])
    elif cmd == "cleanup-mobile":
        cleanup_mobile()
    elif cmd == "sessions":
        sessions()
    else:
        raise SystemExit(__doc__)
