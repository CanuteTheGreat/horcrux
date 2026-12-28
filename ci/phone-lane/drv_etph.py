"""ETPhoneHome driver. There is no server: the phone app is the server (USB: adb forward; Wi-Fi: TLS 1.3 + pairing token).
The other side of the phone is the desktop client (CI artifact etphonehome-linux-aarch64, fetched and verified by
~/.ctg/scripts/etph-qa-fetch-latest.sh) in a throwaway capped container on THIS host (hxpl-etph-desk) that has NO default
route: the only way out is the phone. The client adds 10.0.0.1/24 + a default route inside the container; it is never run on the
host's own network (10.0.0.0/16 is another network's VPN here).
  USB : adb forward tcp:18889 -> phone 8888 (host loopback), socat 172.17.0.1:18888 -> 127.0.0.1:18889, the container's adb shim
        points the client's `adb forward tcp:8888` at 172.17.0.1:18888.
  Wi-Fi: the container routes the phone's Wi-Fi address via the docker bridge (host LAN), nothing else.
Everything started here is removed in down() (container, relay by pid, adb forward); pid files, never a bare pkill pattern."""
import os
import re
import shutil
import subprocess
import time

import lane as L

DESK_IMAGE = os.environ.get("ETPH_DESK_IMAGE", "etph-qa-desk:trixie-1")
DESK = "hxpl-etph-desk"
RELAY_PORT = int(os.environ.get("HXPL_ETPH_RELAY_PORT", "18888"))
FWD_PORT = int(os.environ.get("HXPL_ETPH_FWD_PORT", "18889"))
BRIDGE_IP = "172.17.0.1"
FETCH = os.path.expanduser("~/.ctg/scripts/etph-qa-fetch-latest.sh")
HERE_ETPH = os.path.join(L.HERE, "etph")


def parse_env(text):
    """KEY='value' lines written by etph-qa-fetch-latest.sh."""
    return dict(m.groups() for m in (re.match(r"^([A-Z0-9_]+)='?(.*?)'?$", l) for l in text.splitlines()) if m)


def docker(*a, timeout=120):
    return L.sh(["docker", *a], timeout=timeout)


def bake_image():
    """One-off, only when the image is gone (docker prune): stock Debian packages + the adb shim, committed. No code is built."""
    c = f"hxpl-etph-bake-{os.getpid()}"
    docker("rm", "-f", c)
    try:
        if docker("run", "-d", "--name", c, "--memory=512m", "debian:trixie-slim", "sleep", "600").returncode:
            raise L.Infra("cannot start the bake container (debian:trixie-slim)")
        r = docker("exec", c, "bash", "-c",
                   "apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq iproute2 iputils-ping socat libdbus-1-3 curl procps "
                   "ca-certificates >/dev/null && rm -rf /var/lib/apt/lists/*; mkdir -p /w/shim /w/logs", timeout=300)
        if r.returncode:
            raise L.Infra(f"cannot bake {DESK_IMAGE}: {r.stderr[-200:]}")
        docker("cp", f"{HERE_ETPH}/adb-shim.sh", f"{c}:/w/shim/adb")
        docker("exec", c, "bash", "-c", "printf '#!/bin/sh\\necho \"$*\" >> /w/logs/resolvectl.log\\n' > /w/shim/resolvectl; chmod +x /w/shim/*")
        if docker("commit", c, DESK_IMAGE).returncode:
            raise L.Infra("docker commit failed")
    finally:
        docker("rm", "-f", c)


def fetch_client(ctx):
    cache = f"{L.STATE}/etph-qa"
    r = L.sh(["bash", FETCH, "--cache", cache], timeout=900)
    if r.returncode == 3:
        raise L.Infra("no fresh verified CI client artifact (etph-qa-fetch-latest exit 3): " + " ".join(r.stdout.split("\n")[:2])[:200])
    if r.returncode:
        raise L.Infra(f"etph-qa-fetch-latest rc={r.returncode}: {(r.stderr or r.stdout)[-200:]}")
    env = parse_env(open(f"{cache}/current/env").read())
    ctx["result"]["client"] = {"version": env.get("ETPH_CLIENT_VERSION"), "commit": env.get("ETPH_CLIENT_COMMIT"),
                               "sha256": env.get("ETPH_CLIENT_SHA256")}
    return env["ETPH_CLIENT"]


def phone_wifi_ip(phone):
    m = re.search(r"inet (\d+\.\d+\.\d+\.\d+)/", phone.adb("shell", "ip", "-4", "addr", "show", "wlan0"))
    return m.group(1) if m else None


def up(ctx):
    phone, out = ctx["phone"], ctx["out"]
    if not os.path.exists(f"{L.HERE}/etph/lib.sh"):
        raise L.Infra("lane etph/ files missing")
    client = fetch_client(ctx)
    # the client directory the container mounts read-only (a copy: the container never sees the cache)
    d = f"{out}/client"
    os.makedirs(d, exist_ok=True)
    shutil.copy2(client, f"{d}/etphonehome")
    os.chmod(f"{d}/etphonehome", 0o755)
    if docker("image", "inspect", DESK_IMAGE).returncode:
        bake_image()
    ip = phone_wifi_ip(phone)
    ctx["etph_ip"] = ip
    docker("rm", "-f", DESK)                       # a stale container of a crashed run (this exact name only)
    r = docker("run", "-d", "--name", DESK, "--hostname", "etph-qa-desk", "--memory=512m", "--memory-swap=512m", "--cpus=1",
               "--cap-add", "NET_ADMIN", "--device", "/dev/net/tun", "-v", f"{d}:/qa:ro", DESK_IMAGE, "sleep", "3600")
    if r.returncode:
        raise L.Infra(f"desk container did not start: {r.stderr[-200:]}")
    ctx["etph_desk"] = True
    script = ("mkdir -p /w/logs; " + (f"ip route add {ip} via {BRIDGE_IP}; " if ip else "") +
              "ip route del default; echo 'nameserver 8.8.8.8' > /etc/resolv.conf")
    docker("exec", DESK, "bash", "-c", script)
    # the shim of the image points at 172.17.0.1:18888: install the lane's copy (port from the env, forward removal by pid)
    docker("cp", f"{HERE_ETPH}/adb-shim.sh", f"{DESK}:/w/shim/adb")
    docker("exec", DESK, "chmod", "+x", "/w/shim/adb")
    # isolation proof: without the phone the container has no way to the internet
    if docker("exec", DESK, "curl", "-sS", "-m", "6", "-o", "/dev/null", "https://example.com/").returncode == 0:
        raise L.Infra("the desk container reaches the internet without the phone: the test would prove nothing")
    # USB path: adb forward on a private host port + a relay that listens ONLY on the docker bridge address
    phone.adb("forward", f"tcp:{FWD_PORT}", "tcp:8888", check=True)
    ctx["etph_fwd"] = True
    ctx["etph_relay"] = subprocess.Popen(["socat", f"TCP-LISTEN:{RELAY_PORT},bind={BRIDGE_IP},fork,reuseaddr,nodelay",
                                          f"TCP:127.0.0.1:{FWD_PORT},nodelay"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    time.sleep(1)
    if ctx["etph_relay"].poll() is not None:
        raise L.Infra(f"relay socat on {BRIDGE_IP}:{RELAY_PORT} did not start (port busy?)")
    ctx["result"]["other_side"] = {"container": DESK, "image": DESK_IMAGE, "phone_wifi_ip": ip,
                                   "usb": f"adb forward tcp:{FWD_PORT}->8888, socat {BRIDGE_IP}:{RELAY_PORT}"}
    return dict(ETPH_DESK=DESK, ETPH_PHONE_IP=ip or "", ETPH_RELAY=f"{BRIDGE_IP}:{RELAY_PORT}", ETPH_FWD_PORT=str(FWD_PORT))


def command(ctx, sc, env):
    env["ETPH_APK"] = (sc.get("apks") or [""])[0]
    return ["bash", f"{L.HERE}/etph/scenario.sh", sc["kind"]], env


def after_scenario(ctx, sc):
    """Between scenarios: no client left in the container, the app stopped, Pro override cleared (debug builds)."""
    docker("exec", DESK, "bash", "-c", "pkill -INT -x etphonehome; sleep 1; pkill -KILL -x etphonehome; ip link del etph0 2>/dev/null; true")
    ph = ctx["phone"]
    ph.adb("shell", "am", "broadcast", "-n", f"{L.PKG}/com.etphonehome.billing.TestHookReceiver", "--es", "pro", "clear")
    ph.adb("shell", "am", "force-stop", L.PKG)


def down(ctx):
    r = ctx.get("etph_relay")
    if r:
        r.terminate()
        try:
            r.wait(10)
        except subprocess.TimeoutExpired:
            r.kill()
    if ctx.get("etph_fwd"):
        ctx["phone"].adb("forward", "--remove", f"tcp:{FWD_PORT}")
    if ctx.get("etph_desk"):
        docker("rm", "-f", DESK)
