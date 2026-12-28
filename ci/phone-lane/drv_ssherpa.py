"""SSHerpa driver for the real-phone lane. The other side of the phone is a throwaway openssh-server container
(lscr.io/linuxserver/openssh-server, the one dev-scripts/qa-device-evidence.py starts) that runs on the BUILD host (rw-man-02),
never on the lane host: the script's docker CLI talks to it over DOCKER_HOST=ssh://rw-man-02, and `ssh -N -L 2399:127.0.0.1:2399`
carries the container's loopback port to this host, where the script's `adb reverse tcp:2399 tcp:2399` points the phone at it.
All TCP, nothing is exposed. down() removes the container and its host-key volume by their fixed names.

Scenario kinds: device-evidence | copy-paste | config-import (wildcard|order variant; needs no sshd).
Exit codes of the scripts: 0 pass, 1 an app finding (scenario fail_rcs=[1]), 2 environment (-> inconclusive)."""
import os
import subprocess
import time

import lane as L

PORT = 2399                      # fixed in qa-device-evidence.py
CONTAINER = "ssherpa-qa-evidence-sshd"
VOLUME = "ssherpa-qa-evidence-sshd-config"
IMAGE = "lscr.io/linuxserver/openssh-server:latest"
DOCKER_HOST = "ssh://" + L.NODE_HOST
EV = "dev-scripts/qa-device-evidence.py"


def docker(*a, timeout=120):
    return subprocess.run(["docker", *a], capture_output=True, text=True, timeout=timeout, env=dict(os.environ, DOCKER_HOST=DOCKER_HOST))


def wake(phone):
    phone.adb("shell", "input", "keyevent", "KEYCODE_WAKEUP")
    time.sleep(1)
    phone.adb("shell", "wm", "dismiss-keyguard")
    time.sleep(1)


def up(ctx):
    r = docker("version", "--format", "{{.Server.Version}}", timeout=60)
    if r.returncode:
        raise L.Infra(f"docker on {L.NODE_HOST} not reachable: {(r.stderr or r.stdout)[-200:]}")
    if any(sc["kind"] != "config-import" for sc in ctx["job"]["scenarios"]):
        if docker("image", "inspect", IMAGE).returncode:        # pull once here: the script's own docker run has a 120 s limit
            p = docker("pull", IMAGE, timeout=900)
            if p.returncode:
                raise L.Infra(f"cannot pull {IMAGE} on {L.NODE_HOST}: {p.stderr[-200:]}")
    ctx["sshd_used"] = True       # down() removes the container/volume even if a scenario died half way
    ctx["tun"] = subprocess.Popen(["ssh", "-N", "-o", "BatchMode=yes", "-o", "ExitOnForwardFailure=yes", "-o", "ServerAliveInterval=15",
                                   "-L", f"127.0.0.1:{PORT}:127.0.0.1:{PORT}", L.NODE_HOST])
    time.sleep(2)
    if ctx["tun"].poll() is not None:
        raise L.Infra(f"ssh tunnel to {L.NODE_HOST} for port {PORT} did not start (port busy?)")
    ctx["result"]["server"] = f"throwaway {IMAGE} on {L.NODE_HOST} 127.0.0.1:{PORT} -> ssh -L -> lane host -> adb reverse -> phone"
    return {"DOCKER_HOST": DOCKER_HOST, "SSHERPA_PHONE_SERIAL": L.SERIAL}


def command(ctx, sc, env):
    kind, src = sc["kind"], ctx["job"]["code_dir"]
    wake(ctx["phone"])
    env["SSHERPA_QA_PACKAGE"] = sc.get("package", "app.ssherpa.debug")
    env["PL_SRC"] = src
    out = env["PL_OUT"]
    py = ["python3", "-u"]
    ev = f"{src}/{EV}"
    if kind == "device-evidence":
        return py + [ev, "--out", out], env
    if kind == "copy-paste":
        return py + [ev, "--out", out, "--copy-paste"], env
    if kind == "config-import":
        return py + [f"{L.HERE}/ssherpa/qa-ssh-config-import.py", out, sc.get("variant", "wildcard")], env
    raise L.Infra(f"unknown scenario kind {kind}")


def after_scenario(ctx, sc):
    ph = ctx["phone"]
    # files the checks leave in nested paths the generic restore (top level of /sdcard and /data/local/tmp) does not see
    ph.adb("shell", "rm -f /sdcard/Download/ssherpa-qa-pj-*.config /sdcard/qa-ui.xml")
    ph.adb("shell", "am", "force-stop", sc.get("package", "app.ssherpa.debug"))
    ph.adb("reverse", "--remove", f"tcp:{PORT}")
    docker("rm", "-f", CONTAINER)


def down(ctx):
    if ctx.get("tun"):
        ctx["tun"].terminate()
    if ctx.get("sshd_used"):
        docker("rm", "-f", CONTAINER)
        docker("volume", "rm", "-f", VOLUME)
