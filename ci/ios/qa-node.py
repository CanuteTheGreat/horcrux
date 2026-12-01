#!/usr/bin/env python3
"""The real Horcrux node the iOS app's UI journey runs against (stdlib only; the macOS CI VM's system python).

  qa-node.py ensure <envfile>   sign in, make sure the QA VM exists and runs and its console is available, then write
                                <envfile> (HXC_QA_NODE, HXC_QA_FP, HXC_QA_USER, HXC_QA_PASSWORD, HXC_QA_VM)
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


def call(method, path, body=None, token=None, ok=(200, 201, 202, 204)):
    data = json.dumps(body).encode() if body is not None else None
    r = urllib.request.Request(NODE + "/api" + path, data=data, method=method)
    r.add_header("Content-Type", "application/json")
    if token:
        r.add_header("Authorization", "Bearer " + token)
    try:
        with urllib.request.urlopen(r, context=CTX, timeout=60) as resp:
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
    with open(sys.argv[2], "w") as f:
        for k, val in (("HXC_QA_NODE", NODE), ("HXC_QA_FP", FP), ("HXC_QA_USER", USER), ("HXC_QA_PASSWORD", PASSWORD),
                       ("HXC_QA_VM", VM)):
            f.write(f"{k}={val}\n")
    os.chmod(sys.argv[2], 0o600)


def sessions():
    tok = login()
    _, ss = call("GET", f"/console/{VM}/hxc/sessions", token=tok)
    print(json.dumps(ss, indent=1, sort_keys=True))


if __name__ == "__main__":
    cmd = sys.argv[1] if len(sys.argv) > 1 else ""
    if cmd == "ensure" and len(sys.argv) == 3:
        ensure()
    elif cmd == "sessions":
        sessions()
    else:
        raise SystemExit(__doc__)
