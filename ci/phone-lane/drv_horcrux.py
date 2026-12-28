"""Horcrux Console driver: a throwaway node container on the build host, reached by the phone over a socat bridge on the
lane host (accepting ONLY the phone's address) and an ssh tunnel. All TCP: the console media goes as TURN over TLS."""
import json
import random
import string
import subprocess
import sys
import time
import urllib.request

import lane as L


def prepare_node(pw):
    """The node's console relay is off by default and the lane's phone reaches the node over TCP only (an ssh
    tunnel): switch the relay on and force it, so the media goes over TURN over TLS on the one HTTPS port."""
    import ssl
    ctx = ssl.create_default_context()
    ctx.check_hostname = False
    ctx.verify_mode = ssl.CERT_NONE

    def call(method, path, body=None, tok=None):
        rq = urllib.request.Request(f"https://127.0.0.1:{L.TUN_PORT}/api{path}", method=method,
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




def up(ctx):
    phone, job = ctx["phone"], ctx["job"]
    pw = "".join(random.choice(string.ascii_letters + string.digits) for _ in range(20))
    ctx["pw"] = pw
    env_up = f"HXPL_ADMIN_PASSWORD={pw} HXPL_NODE_PORT={L.TUN_PORT}"
    ctx["node_up"] = True      # down() must run node-host.sh down even when up fails half way
    r = L.ssh(f"{env_up} bash {L.RW}/node-host.sh up {job['bundle']}", timeout=600)
    if r.returncode:
        raise L.Infra(f"node did not start: {(r.stderr or r.stdout)[-300:]}")
    cand = L.ssh(f"bash {L.RW}/node-host.sh ip", timeout=60).stdout.strip()
    ctx["tun"] = subprocess.Popen(["ssh", "-N", "-o", "ExitOnForwardFailure=yes", "-o", "ServerAliveInterval=15", "-L",
                                   f"127.0.0.1:{L.TUN_PORT}:127.0.0.1:{L.TUN_PORT}", L.NODE_HOST])
    ip = L.phone_ip(phone)
    if not ip:
        raise L.Infra("phone has no Wi-Fi address")
    lan = L.lan_ip_for(ip)
    ctx["bridge"] = subprocess.Popen(["socat", f"TCP-LISTEN:{L.BRIDGE_PORT},bind={lan},range={ip}/32,reuseaddr,fork",
                                      f"TCP:127.0.0.1:{L.TUN_PORT}"])
    time.sleep(3)
    ok = False
    for _ in range(30):
        if "200" in phone.sh(f"curl -sk -m 8 -o /dev/null -w '%{{http_code}}' https://{lan}:{L.BRIDGE_PORT}/api/health"):
            ok = True
            break
        time.sleep(2)
    if not ok:
        raise L.Infra("the phone cannot reach the node through the bridge")
    ctx["result"]["relay"] = prepare_node(pw)
    ctx["result"]["bridge"] = {"phone": ip, "via": f"{lan}:{L.BRIDGE_PORT} -> ssh {L.NODE_HOST} -> container", "transport": "TCP only (TURN over TLS)"}
    return dict(HXA_ADB="adb", HXA_NODE=f"https://127.0.0.1:{L.TUN_PORT}",
                HXA_DEVICE_NODE=f"https://{lan}:{L.BRIDGE_PORT}", HXA_CANDIDATE=cand, HXA_EXPECT_PATH="relay",
                HXA_USER="admin", HXA_PASSWORD=pw, HXA_NODE_EXEC=f"ssh {L.NODE_HOST} docker exec -i hxphone-node",
                HXC_ALPINE_ISO="/data/images/alpine-virt.iso", HXC_ALPINE_BOOT_SECS="45",
                HXA_TOOLS_ISO="/data/guest-tools/horcrux-guest-tools.iso", HXA_LINUX_IMAGE="/data/images/debian-test.qcow2")


def command(ctx, sc, env):
    kind, src = sc["kind"], ctx["job"]["code_dir"]
    if kind == "e2e-release":
        env["HXA_RELEASE"] = "1"
        return [sys.executable, "-u", f"{L.HERE}/e2e_shim.py", f"{src}/horcrux-api/tests/hx_console_android_e2e.py"], env
    if kind == "e2e-debug":
        return [sys.executable, "-u", f"{L.HERE}/e2e_shim.py", f"{src}/horcrux-api/tests/hx_console_android_e2e.py"], env
    env.update(SOAK_ROTATIONS=str(sc.get("rotations", 20)), SOAK_RESIZES=str(sc.get("resizes", 10)),
               SOAK_PRINTS=str(sc.get("prints", 10)), SOAK_SHOTS=sc.get("shots", "all"))
    return [sys.executable, "-u", f"{L.HERE}/phone_soak.py"], env


def down(ctx):
    for p in (ctx.get("bridge"), ctx.get("tun")):
        if p:
            p.terminate()
    if ctx.get("node_up"):
        L.ssh(f"HXPL_API_LOG={L.RW}/last-node-api.log bash {L.RW}/node-host.sh down", timeout=120)
