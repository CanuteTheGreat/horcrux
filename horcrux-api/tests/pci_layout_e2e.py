#!/usr/bin/env python3
"""Driven by pci_layout_e2e.sh inside a NET_ADMIN container with the API on :8006.

A VM with pci_layout proxmox-q35 / proxmox-i440fx, started by Horcrux, must
show the guest the same PCI tree as the command line Proxmox VE (qemu-server)
runs for the same VM: same bridges with the same bus numbers, and every virtio
card (NICs, the virtio-scsi-single controller, the guest agent channel) at the
same bus/slot. That is what guest names derive from (ens18/enp6s18,
/dev/disk/by-path, DHCP client-ids). Read from QEMU itself (QMP query-pci,
after the firmware numbered the buses), so no guest OS is needed. A VM with
the default Horcrux layout is the negative control: its tree must differ.
"""
import json
import os
import socket
import ssl
import subprocess
import time
import urllib.error
import urllib.request

API = "https://127.0.0.1:8006/api"
CTX = ssl.create_default_context()
CTX.check_hostname = False
CTX.verify_mode = ssl.CERT_NONE
TOKEN = None
BR = "vmbr-pcil"
MACS = ["bc:24:11:50:a7:30", "bc:24:11:50:a7:31"]

# qemu-server's PCI layout for this VM (PCI.pm get_pci_addr_map,
# get_pci_bridges, pve-q35-4.0.cfg): net0/net1 = pci.0 0x12/0x13, guest agent
# virtio-serial = pci.0 0x8, virtio-scsi-single controller 0 = pci.3 0x1.
PVE_Q35_CFG = [
    "pcie-root-port,id=ich9-pcie-port-1,x-speed=16,x-width=32,multifunction=on,bus=pcie.0,addr=1c.0,port=1,chassis=1",
    "pcie-root-port,id=ich9-pcie-port-2,x-speed=16,x-width=32,multifunction=on,bus=pcie.0,addr=1c.1,port=2,chassis=2",
    "pcie-root-port,id=ich9-pcie-port-3,x-speed=16,x-width=32,multifunction=on,bus=pcie.0,addr=1c.2,port=3,chassis=3",
    "pcie-root-port,id=ich9-pcie-port-4,x-speed=16,x-width=32,multifunction=on,bus=pcie.0,addr=1c.3,port=4,chassis=4",
    "i82801b11-bridge,id=pcidmi,bus=pcie.0,addr=1e.0",
    "pci-bridge,id=pci.0,bus=pcidmi,addr=1.0,chassis_nr=1",
    "pci-bridge,id=pci.1,bus=pcidmi,addr=2.0,chassis_nr=2",
    "pci-bridge,id=pci.2,bus=pcidmi,addr=3.0,chassis_nr=3",
    "pci-bridge,id=pci.3,bus=pcidmi,addr=4.0,chassis_nr=4",
]
PVE_I440FX_BRIDGES = [
    "pci-bridge,id=pci.1,chassis_nr=1,bus=pci.0,addr=0x1e",
    "pci-bridge,id=pci.2,chassis_nr=2,bus=pci.0,addr=0x1f",
    "pci-bridge,id=pci.3,chassis_nr=3,bus=pci.0,addr=0x5",
]
PVE_CARDS = [
    "pci-bridge,id=pci.4,chassis_nr=4,bus=pci.1,addr=0x1c",
    "virtio-serial,id=qga0,bus=pci.0,addr=0x8",
    "virtio-scsi-pci,id=virtioscsi0,bus=pci.3,addr=0x1",
    f"virtio-net-pci,mac={MACS[0]},netdev=net0,bus=pci.0,addr=0x12,id=net0",
    f"virtio-net-pci,mac={MACS[1]},netdev=net1,bus=pci.0,addr=0x13,id=net1",
]


def call(method, path, body=None, ok=(200, 201, 202, 204)):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(API + path, data=data, method=method)
    req.add_header("Content-Type", "application/json")
    if TOKEN:
        req.add_header("Authorization", "Bearer " + TOKEN)
    try:
        with urllib.request.urlopen(req, context=CTX, timeout=180) as r:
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


def qmp(sock_path, command):
    s = socket.socket(socket.AF_UNIX)
    s.connect(sock_path)
    f = s.makefile("rw")
    f.readline()
    f.write(json.dumps({"execute": "qmp_capabilities"}) + "\n")
    f.flush()
    f.readline()
    f.write(json.dumps({"execute": command}) + "\n")
    f.flush()
    while True:
        line = json.loads(f.readline())
        if "return" in line or "error" in line:
            s.close()
            return line


def flatten(devices, out):
    for d in devices:
        out.append(d)
        b = d.get("pci_bridge")
        if b:
            flatten(b.get("devices", []), out)
    return out


def tree(sock_path):
    """(kind, bus, slot, function, detail) of every bridge and virtio card,
    once the firmware has numbered the buses: every bridge has a secondary
    bus number other than 0 and 255 (SeaBIOS sets 255 while it is still
    scanning behind a bridge) and two reads in a row agree."""
    last = None
    for _ in range(240):
        r = qmp(sock_path, "query-pci")["return"]
        devs = flatten([d for b in r for d in b["devices"]], [])
        bridges = [d for d in devs if d.get("pci_bridge")]
        if all(d["pci_bridge"]["bus"]["secondary"] not in (0, 255) for d in bridges):
            rows = []
            for d in devs:
                key = (d["bus"], d["slot"], d["function"])
                if d.get("pci_bridge"):
                    rows.append(("bridge",) + key + (d["pci_bridge"]["bus"]["secondary"],))
                elif d["id"]["vendor"] == 0x1AF4:
                    rows.append(("virtio",) + key + (d["id"]["device"],))
            rows = sorted(rows)
            if rows == last:
                return rows
            last = rows
        else:
            last = None
        time.sleep(0.5)
    raise SystemExit(f"FAIL firmware never numbered the PCI buses ({sock_path})")


def reference(machine):
    """QEMU started with qemu-server's device layout for the same VM."""
    sock = f"/tmp/pl/ref-{machine}.qmp"
    devs = (PVE_Q35_CFG if machine == "q35" else PVE_I440FX_BRIDGES) + PVE_CARDS
    argv = ["qemu-system-x86_64", "-machine", f"{'q35' if machine == 'q35' else 'pc'},accel=tcg",
            "-m", "256", "-display", "none", "-vga", "std", "-nodefaults",
            "-netdev", "user,id=net0", "-netdev", "user,id=net1",
            "-qmp", f"unix:{sock},server=on,wait=off", "-daemonize",
            "-pidfile", f"/tmp/pl/ref-{machine}.pid"]
    for d in devs:
        argv += ["-device", d]
    subprocess.run(argv, check=True)
    for _ in range(50):
        if os.path.exists(sock):
            break
        time.sleep(0.2)
    t = tree(sock)
    subprocess.run(["kill", open(f"/tmp/pl/ref-{machine}.pid").read().strip()])
    return t


def horcrux_vm(name, machine, layout):
    call("POST", f"/vms/{name}/stop", ok=None)
    call("DELETE", f"/vms/{name}", ok=None)
    hw = {"machine": machine, "guest_agent": True,
          "nets": [{"model": "virtio", "bridge": BR, "mac": m} for m in MACS]}
    if layout:
        hw["pci_layout"] = layout
    _, vm = call("POST", "/vms", {
        "id": name, "name": name, "hypervisor": "qemu", "architecture": "x86_64",
        "cpus": 1, "memory": 256, "disk_size": 1, "status": "stopped",
        "display": {"protocol": "none", "video": "std", "sound": "none"},
        "disks": [{"path": "", "size_gb": 1, "disk_type": "scsi", "cache": ""}],
        "hardware": hw,
    })
    check(vm["hardware"].get("pci_layout", "horcrux") == (layout or "horcrux"),
          f"{name}: pci_layout {layout or 'horcrux'} stored")
    call("POST", f"/vms/{name}/start")
    _, vm = call("GET", f"/vms/{name}")
    sock = os.path.splitext(vm["disks"][0]["path"])[0] + ".qmp.sock"
    t = tree(sock)
    call("POST", f"/vms/{name}/stop", ok=None)
    return t


def main():
    global TOKEN
    _, r = call("POST", "/auth/login", {"username": "admin", "password": "admin"})
    TOKEN = r.get("ticket") or r.get("token")
    os.makedirs("/tmp/pl", exist_ok=True)
    call("DELETE", f"/network/bridges/{BR}", ok=None)
    call("POST", "/network/bridges", {"name": BR, "vlan_aware": False})

    # a bad combination is refused
    status, body = call("POST", "/vms", {
        "id": "pcil-bad", "name": "pcil-bad", "hypervisor": "qemu", "architecture": "x86_64",
        "cpus": 1, "memory": 128, "disk_size": 1, "status": "stopped",
        "hardware": {"machine": "i440fx", "pci_layout": "proxmox-q35"},
    }, ok=None)
    check(status in (400, 422) and "needs machine type q35" in json.dumps(body),
          f"pci_layout proxmox-q35 on an i440FX VM is refused ({status})")

    for machine, layout in (("q35", "proxmox-q35"), ("i440fx", "proxmox-i440fx")):
        ref = reference(machine)
        print(f"   proxmox {machine}: {ref}", flush=True)
        hx = horcrux_vm(f"pcil-{machine}", machine, layout)
        print(f"   horcrux {layout}: {hx}", flush=True)
        extra = [r for r in hx if r not in ref]
        check(all(r in hx for r in ref),
              f"{layout}: every bridge (with its bus number) and virtio card of qemu-server's tree is at the same place in Horcrux's")
        check(all(r[0] != "bridge" and r[1] == 0 for r in extra),
              f"{layout}: Horcrux's own extra functions sit on the root bus only, no extra bridges (extra: {extra})")
        nets = [r for r in hx if r[0] == "virtio" and r[4] == 0x1000]
        bus0 = 6 if machine == "q35" else 0
        check([(r[1], r[2]) for r in nets] == [(bus0, 0x12), (bus0, 0x13)],
              f"{layout}: net0/net1 on bus {bus0} slots 0x12/0x13 (guest names ens18/ens19 or enp{bus0}s18)")
        old = horcrux_vm(f"pcil-{machine}-old", machine, None)
        check(old != ref, f"{machine} with the Horcrux layout differs (negative control: {[(r[1], r[2]) for r in old if r[0] == 'virtio']})")
    print("ALL PASS", flush=True)


main()
