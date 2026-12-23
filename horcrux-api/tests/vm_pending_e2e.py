#!/usr/bin/env python3
"""Edit a RUNNING VM (runs INSIDE the node container of vm_pending_e2e.sh; stdlib only).

For each machine type (q35 with spare hot-plug ports, and i440FX): boot a real Debian cloud-image guest, then

 1. hot-plug memory: the guest's MemTotal grows, no restart;
 2. hot-plug a CPU: the guest's `nproc` grows;
 3. hot-plug a disk: the guest sees a new /dev/vdb, makes a file system on it and writes to it;
 4. hot-plug a network card on a second bridge: the guest sees the card and fetches a page over it;
 5. a restart-only edit (memory balloon) is kept pending beside the current value, listed by
    GET .../pending, and not in the guest;
 6. stop + start: the pending edit is applied (the guest has the balloon device), the hot-plugged memory,
    CPU, disk and card are still there.
Prints `PROVED: <kinds>` at the end.
"""
import json
import os
import re
import shutil
import socket
import ssl
import subprocess
import sys
import time
import urllib.error
import urllib.request

API = "https://127.0.0.1:8006"
CTX = ssl.create_default_context()
CTX.check_hostname = False
CTX.verify_mode = ssl.CERT_NONE
ROOT_PW = "hxpass"
PROVED = set()


def log(m):
    print(m, flush=True)


def check(cond, what):
    if not cond:
        log(f"  FAIL: {what}")
        raise SystemExit(f"check failed: {what}")
    log(f"  ok: {what}")


_tok = None


def api(method, path, body=None):
    global _tok
    if _tok is None:
        st, t = raw("POST", "/auth/login", {"username": "admin", "password": "admin"})
        _tok = t.get("ticket") or t.get("token")
    return raw(method, path, body, _tok)


def raw(method, path, body=None, token=None):
    data = None if body is None else json.dumps(body).encode()
    r = urllib.request.Request(API + "/api" + path, data=data, method=method)
    r.add_header("Content-Type", "application/json")
    if token:
        r.add_header("Authorization", "Bearer " + token)
    try:
        with urllib.request.urlopen(r, context=CTX, timeout=180) as resp:
            t = resp.read().decode()
            return resp.status, (json.loads(t) if t.strip().startswith(("{", "[")) else t)
    except urllib.error.HTTPError as e:
        t = e.read().decode()
        try:
            return e.code, json.loads(t)
        except ValueError:
            return e.code, t


class Serial:
    def __init__(self, path):
        self.s = socket.socket(socket.AF_UNIX)
        self.s.connect(path)
        self.s.settimeout(1)
        self.buf = ""

    def read(self, secs):
        end = time.time() + secs
        while time.time() < end:
            try:
                d = self.s.recv(65536)
                if not d:
                    break
                self.buf += d.decode("latin1")
            except socket.timeout:
                pass

    def expect(self, pat, secs, poke=None):
        end = time.time() + secs
        last_poke = 0
        while time.time() < end:
            m = re.search(pat, self.buf)
            if m:
                out, self.buf = self.buf[: m.end()], self.buf[m.end():]
                return out
            if poke and time.time() - last_poke > 10:
                self.s.send(poke.encode())
                last_poke = time.time()
            self.read(1)
        raise SystemExit(f"timeout waiting for {pat!r}; tail: {self.buf[-600:]!r}")

    def login(self, boot_secs=420):
        self.s.send(b"\n")
        self.expect(r"login: ", boot_secs, poke="\n")
        self.s.send(b"root\n")
        self.expect(r"[Pp]assword: ", 30)
        self.s.send((ROOT_PW + "\n").encode())
        self.expect(r"[#$] $", 60, poke="\n")
        # no echo, no bracketed-paste codes: command output reads plain
        self.s.send(b"stty -echo; bind 'set enable-bracketed-paste off'; dmesg -n 1\n")
        self.read(2)

    def run(self, cmd, secs=60):
        tag = f"HXEND{int(time.time() * 1000) % 100000}"
        self.buf = ""
        self.s.send((cmd + f"\necho {tag}$?\n").encode())
        out = self.expect(tag + r"(\d+)", secs)
        m = re.search(tag + r"(\d+)", out)
        body = re.sub(r"\x1b\[[0-9;?]*[a-zA-Z]", "", out[: m.start()]).replace("\r", "")
        text = "\n".join(l for l in body.splitlines() if "root@" not in l and l.strip()).strip()
        return int(m.group(1)), text


def sh(cmd):
    r = subprocess.run(["bash", "-c", cmd], capture_output=True, text=True)
    if r.returncode != 0:
        raise SystemExit(f"{cmd}: {r.stderr}{r.stdout}")
    return r.stdout.strip()


def wait_for(what, secs, fn):
    end = time.time() + secs
    last = None
    while time.time() < end:
        last = fn()
        if last:
            return last
        time.sleep(2)
    raise SystemExit(f"timeout: {what} (last {last!r})")


def mem_kb(g):
    rc, t = g.run("grep MemTotal /proc/meminfo")
    return int(re.search(r"(\d+)", t).group(1))


def nproc(g):
    return int(g.run("nproc")[1].split()[-1])


def make_seed():
    d = "/tmp/seed"
    shutil.rmtree(d, ignore_errors=True)
    os.makedirs(d)
    open(d + "/meta-data", "w").write("instance-id: hxpend\nlocal-hostname: hxpend\n")
    open(d + "/user-data", "w").write(
        "#cloud-config\ndisable_root: false\nssh_pwauth: true\n"
        "chpasswd:\n  expire: false\n  users:\n  - {name: root, password: %s, type: text}\n"
        "runcmd:\n  - [systemctl, enable, --now, serial-getty@ttyS0.service]\n" % ROOT_PW
    )
    sh(f"genisoimage -quiet -output /var/lib/hx/images/seed.iso -volid cidata -joliet -rock {d}/user-data {d}/meta-data")


def scenario(machine):
    log(f"=== {machine}")
    vm = "pe2e-" + machine
    hw = {
        "machine": machine,
        "nets": [{"model": "virtio", "bridge": "hxbr0"}],
        "extra_cdroms": ["/var/lib/hx/images/seed.iso"],
        "adv": {"max_cpus": 4, "max_memory_mb": 2048},
    }
    if machine == "q35":
        hw["adv"]["hotplug_slots"] = 3
    st, b = api("POST", "/vms", {
        "id": vm, "name": "pending e2e " + machine, "hypervisor": "qemu", "architecture": "x86_64",
        "cpus": 1, "memory": 768, "disk_size": 4, "status": "stopped",
        "display": {"protocol": "none"}, "hardware": hw,
    })
    check(st in (200, 201), f"create VM ({st} {b if st >= 300 else ''})")
    disk = b["disks"][0]["path"]
    sh(f"qemu-img convert -O qcow2 /hx/debian.qcow2 {disk} && qemu-img resize {disk} 4G")
    st, b = api("POST", f"/vms/{vm}/start")
    check(st in (200, 201), f"start ({st} {b if st >= 300 else ''})")
    ser = disk.rsplit(".", 1)[0] + ".serial.sock"
    wait_for("serial socket", 30, lambda: os.path.exists(ser))
    g = Serial(ser)
    g.login()
    base_mem, base_cpu = mem_kb(g), nproc(g)
    log(f"  guest booted: MemTotal {base_mem} kB, {base_cpu} CPU")

    # 1. memory
    st, r = api("POST", f"/vms/{vm}/changes", {"set": {"memory": 1280}, "dry_run": True})
    check(st == 200 and r["fields"][0]["mode"] == "live", "preview says memory applies now")
    st, r = api("POST", f"/vms/{vm}/changes", {"set": {"memory": 1280}})
    check(st == 200 and r["applied"] == ["memory"], f"memory applied live ({st} {r.get('error', '')})")
    def grew():
        g.run("for m in /sys/devices/system/memory/memory*/state; do grep -q offline $m && echo online > $m; done; true")
        return mem_kb(g) - base_mem >= 400 * 1024
    wait_for("guest MemTotal grows", 60, grew)
    check(True, f"guest MemTotal {base_mem} -> {mem_kb(g)} kB without a restart")
    PROVED.add("memory")

    # 2. CPU
    st, r = api("POST", f"/vms/{vm}/changes", {"set": {"cpus": 2}})
    check(st == 200 and r["applied"] == ["cpus"], f"cpus applied live ({st})")
    def cpu_up():
        g.run("for c in /sys/devices/system/cpu/cpu[1-9]*/online; do echo 1 > $c; done; true")
        return nproc(g) == 2
    wait_for("guest nproc 2", 60, cpu_up)
    check(True, "guest sees 2 CPUs without a restart")
    PROVED.add("vcpu")

    # 3. disk
    st, r = api("POST", f"/vms/{vm}/changes", {"set": {"disks.1": {"size_gb": 1, "bus": "virtio"}}})
    check(st == 200 and r["applied"] == ["disks.1"], f"disk applied live ({st} {r if st >= 300 else ''})")
    def sees_disk():
        # the kernel prints PCI messages on the serial console: only trust lsblk's own line
        rc, t = g.run("lsblk -dn -o NAME,SIZE | grep -E '^vdb '")
        return rc == 0 and "1G" in t
    wait_for("guest sees the new disk", 60, sees_disk)
    check(True, "guest sees the new disk without a restart")
    rc, t = g.run("mkfs.ext4 -q /dev/vdb && mount /dev/vdb /mnt && echo hello > /mnt/f && sync && cat /mnt/f && umount /mnt", 120)
    check(rc == 0 and "hello" in t, "the new disk takes a file system and data")
    PROVED.add("disk")

    # 4. network card on a second bridge
    st, r = api("POST", f"/vms/{vm}/changes", {"set": {"hardware.nets.1": {"model": "virtio", "bridge": "hxbr1"}}})
    check(st == 200 and r["applied"] == ["hardware.nets.1"], f"card applied live ({st} {r if st >= 300 else ''})")
    def nic_count():
        # count in the guest (kernel messages on the serial console would pollute a listing)
        rc, t = g.run("ls /sys/class/net | grep -vc '^lo$'")
        return t.strip().splitlines()[-1].strip() == "2" if t.strip() else False
    wait_for("guest sees 2 network cards", 60, nic_count)
    check(True, "guest sees 2 network cards without a restart")
    rc, t = g.run("for n in $(ls /sys/class/net | grep -v lo); do ip -4 addr show $n | grep -q 'inet 10.77' || echo NEW:$n; done")
    new = re.search(r"NEW:(\S+)", t).group(1)
    rc, t = g.run(f"ip addr add 10.78.0.50/24 dev {new} && ip link set {new} up && sleep 2 && "
                  "exec 3<>/dev/tcp/10.78.0.1/8080 && printf 'GET / HTTP/1.0\\r\\n\\r\\n' >&3 && head -c 400 <&3", 40)
    check("HTTP/1." in t, "the guest fetched a page over the hot-plugged card on the second bridge")
    PROVED.add("nic")

    # 5. a restart-only edit stays pending
    st, r = api("POST", f"/vms/{vm}/changes", {"set": {"hardware.balloon": True}, "dry_run": True})
    check(r["fields"][0]["mode"] == "restart", "preview says the balloon applies after a restart")
    st, r = api("POST", f"/vms/{vm}/changes", {"set": {"hardware.balloon": True}})
    check(r["pending_restart"] == ["hardware.balloon"], "balloon is pending")
    st, p = api("GET", f"/vms/{vm}/pending")
    e = p["pending"][0]
    check(p["restart_required"] and e["field"] == "hardware.balloon" and e["current"] in (None, False) and e["pending"] is True,
          "GET pending shows current beside pending")
    rc, t = g.run("ls /sys/bus/virtio/drivers/virtio_balloon/ | grep -c virtio")
    check(t.strip() in ("0",) or rc != 0, "the running guest has no balloon device yet")

    # 6. restart applies it, hot-plugged things persist
    st, b = api("POST", f"/vms/{vm}/stop")
    check(st in (200, 201, 202), f"stop ({st})")
    wait_for("qemu gone", 90, lambda: subprocess.run(["pgrep", "-f", f"qemu.*{vm}"], capture_output=True).returncode != 0)
    st, b = api("POST", f"/vms/{vm}/start")
    check(st in (200, 201), "start again")
    wait_for("serial socket", 30, lambda: os.path.exists(ser))
    g = Serial(ser)
    g.login()
    st, p = api("GET", f"/vms/{vm}/pending")
    check(p["pending"] == [], "nothing pending after the start")
    rc, t = g.run("ls /sys/bus/virtio/drivers/virtio_balloon/ | grep -c virtio")
    check(t.strip().split()[-1] != "0", "the guest has the balloon device now")
    check(mem_kb(g) > 1100 * 1024, f"memory is still 1.25 GB ({mem_kb(g)} kB)")
    check(nproc(g) == 2, "still 2 CPUs")
    rc, t = g.run("lsblk -dn -o NAME | grep -c '^vd'")
    check(t.strip().split()[-1] == "2", "the hot-plugged disk is still there")
    rc, t = g.run("ls /sys/class/net | grep -vc lo")
    check(t.strip().split()[-1] == "2", "the hot-plugged card is still there")
    api("POST", f"/vms/{vm}/stop")
    wait_for("qemu gone", 90, lambda: subprocess.run(["pgrep", "-f", f"qemu.*{vm}"], capture_output=True).returncode != 0)
    api("DELETE", f"/vms/{vm}")


def main():
    make_seed()
    sh("ip link add hxbr1 type bridge && ip addr add 10.78.0.1/24 dev hxbr1 && ip link set hxbr1 up")
    subprocess.Popen(["python3", "-m", "http.server", "8080", "--bind", "10.78.0.1", "--directory", "/tmp"],
                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    for m in os.environ.get("MACHINES", "q35 i440fx").split():
        scenario(m)
    log("PROVED: " + " ".join(sorted(PROVED)))


if __name__ == "__main__":
    main()
