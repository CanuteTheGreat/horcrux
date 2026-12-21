"""horcrux-autoupdate restarts incusd after an incus upgrade (OpenRC guest): the real program, a fake incus, the real restart path.

The failure this guards (2026-12-20): Portage replaced incusd 7.7 -> 7.8, the running daemon stayed on 7.7, and `incus exec` / `incus shell`
failed for EVERY instance ("Failed to retrieve PID of executing child process") until somebody restarted the daemon.

The fake incus keeps that property: the daemon is a copy of the python binary installed as /usr/sbin/incusd (so replacing the file leaves the
running process on a "(deleted)" program, like Portage does), it reads its version once at start, and `incus exec` refuses when the client
(read at every call) and the daemon disagree. The init script keeps Gentoo's semantics: `restart` SIGTERMs the daemon and leaves the
instances running, a plain `stop` SIGPWRs it and the instances are shut down. Instances are plain `sleep` processes outside the daemon.

Proves: an upgrade breaks exec; `check` flags the drift; `restart-services --now` restarts it through the init script's restart, every instance keeps
its PID, exec works; the same happens inside a normal `horcrux-autoupdate run` whose emerge upgrades incus; a stale lxcfs is flagged and its
PID is never touched; an exec that still fails after the restart is reported as a failure.
"""
import base64
import os
import sys

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
from vmtest import Disk, Nic, NodeSpec, Test, cache  # noqa: E402

ALPINE = ("https://dl-cdn.alpinelinux.org/alpine/v3.24/releases/x86_64/alpine-virt-3.24.4-x86_64.iso",
          "157d353f8e54252cad2d9812a0d56bb7fa2231fc154a110e1d180d7480ef8b4f")
HERE = os.path.dirname(os.path.abspath(__file__))
FILES = os.path.join(HERE, "..", "..", "..", "gentoo", "sys-apps", "horcrux-autoupdate", "files")

# the instance-preserving restart of Gentoo's app-containers/incus init script (RC_CMD = restart -> SIGTERM, else SIGPWR)
INITD = r"""#!/sbin/openrc-run
DAEMON=/usr/sbin/incusd
PIDFILE=/run/incus.pid
start() {
	ebegin "Starting incus daemon service"
	start-stop-daemon --start --pidfile ${PIDFILE} --exec ${DAEMON} --background --make-pidfile -- ${INCUS_OPTIONS}
	eend ${?}
}
stop() {
	if [ "${RC_CMD}" = restart ]; then
		ebegin "Stopping incus daemon service (but not containers)"
		start-stop-daemon --stop --quiet -p "${PIDFILE}"
		eend ${?}
	else
		ebegin "Stopping incus daemon service and containers, waiting 40s"
		start-stop-daemon --stop --quiet -R SIGPWR/40 -p "${PIDFILE}"
		eend ${?}
	fi
}
"""

DAEMON_PY = r"""
import os, signal, socket, sys, time
VER = open("/usr/share/fakeincus/version").read().strip()     # read ONCE: the running daemon is the version it started as
SOCK = "/run/fakeincus.sock"
STATE = "/var/lib/fakeincus"

def instances():
    out = []
    for f in sorted(os.listdir(STATE)):
        if f.endswith(".pid"):
            try:
                pid = int(open(os.path.join(STATE, f)).read())
                os.kill(pid, 0)
                out.append((f[:-4], pid))
            except (OSError, ValueError):
                pass
    return out

def term(*_):          # SIGTERM = "restarting": instances keep running
    try: os.unlink(SOCK)
    except OSError: pass
    os._exit(0)

def pwr(*_):           # SIGPWR = "host going down": clean shutdown of every instance
    for _, pid in instances():
        try: os.kill(pid, 9)
        except OSError: pass
    term()

signal.signal(signal.SIGTERM, term)
signal.signal(signal.SIGPWR, pwr)
try: os.unlink(SOCK)
except OSError: pass
s = socket.socket(socket.AF_UNIX); s.bind(SOCK); s.listen(8)
while True:
    c, _ = s.accept()
    req = c.makefile().readline().split()
    if req[:1] == ["version"]:
        reply = VER
    elif req[:1] == ["list"]:
        reply = "\n".join(f"{n},RUNNING,CONTAINER,default" for n, _ in instances())
    elif req[:1] == ["exec"]:
        if len(req) > 2 and req[2] != VER:
            reply = "ERR Failed to retrieve PID of executing child process"
        elif req[1] not in dict(instances()):
            reply = "ERR instance not running"
        else:
            reply = "OK"
    else:
        reply = "ERR bad request"
    c.sendall((reply + "\n").encode()); c.close()
"""

CLIENT_PY = r"""#!/usr/bin/python3
import os, socket, sys, time
CLIENT = open("/usr/share/fakeincus/version").read().strip()   # read at every call: this is the installed binary

def ask(line):
    s = socket.socket(socket.AF_UNIX); s.settimeout(5); s.connect("/run/fakeincus.sock")
    s.sendall((line + "\n").encode()); data = b""
    while True:
        b = s.recv(4096)
        if not b: break
        data += b
    return data.decode().rstrip("\n")

a = sys.argv[1:]
try:
    if a == ["--version"]:
        print(CLIENT)
    elif a == ["version"]:
        print("Client version: " + CLIENT); print("Server version: " + ask("version"))
    elif a[:1] == ["list"]:
        print(ask("list"))
    elif a[:2] == ["admin", "waitready"]:
        end = time.time() + 60
        while True:
            try: ask("version"); break
            except OSError:
                if time.time() > end: sys.exit("daemon not ready")
                time.sleep(0.5)
    elif a[:1] == ["exec"]:
        if os.path.exists("/var/lib/fakeincus/exec-broken"):
            sys.exit("Error: Failed to retrieve PID of executing child process")
        r = ask(f"exec {a[1]} {CLIENT}")
        if r != "OK": sys.exit("Error: " + r.replace("ERR ", ""))
    else:
        sys.exit("unsupported: " + " ".join(a))
except OSError as e:
    sys.exit(f"Error: {e}")
"""

FAKE_EMERGE = r"""#!/bin/sh
# stand-in for portage; a merge of @world "upgrades incus" when /tmp/upgrade-incus holds the new version (what Portage does to the files)
echo "$@" >> /tmp/emerge-calls
case "$*" in
  *--pretend*--depclean*|*--depclean*--pretend*) echo "All selected packages: "; echo "Packages installed:   10"; exit 0;;
  *--pretend*) echo "[ebuild     U  ] app-containers/incus-7.9 [7.8]"; exit 0;;
esac
case "$*" in *@world*)
  if [ -s /tmp/upgrade-incus ]; then
    /usr/local/bin/fake-incus-upgrade "$(cat /tmp/upgrade-incus)"
    echo "$(date +%s):  ::: completed emerge (1 of 1) app-containers/incus-$(cat /tmp/upgrade-incus) to /" >> /var/log/emerge.log
  fi;;
esac
exit 0
"""

UPGRADE = r"""#!/bin/sh
# what Portage does: new files replace the old ones (new inode), nothing is restarted
set -e
echo "$1" > /usr/share/fakeincus/version.new && mv /usr/share/fakeincus/version.new /usr/share/fakeincus/version
cp /usr/bin/python3 /usr/sbin/incusd.new && mv /usr/sbin/incusd.new /usr/sbin/incusd
cp /usr/bin/python3 /usr/bin/lxcfs.new && mv /usr/bin/lxcfs.new /usr/bin/lxcfs
"""


def put(node, path, data, mode="0755"):
    b = base64.b64encode(data).decode()
    node.succeed(f": > {path}.b64")
    for i in range(0, len(b), 1500):
        node.succeed(f"printf %s '{b[i:i + 1500]}' >> {path}.b64")
    node.succeed(f"base64 -d {path}.b64 > {path} && rm {path}.b64 && chmod {mode} {path}")


def define(args):
    iso = args.get("iso") or cache.fetch(*ALPINE)
    nodes = [NodeSpec(name="n1", mem=768, cpus=1, iso=iso, disks=[Disk("1G")], nics=[Nic("user", forwards={})], boot_timeout=240)]
    HAU = "PATH=/usr/local/bin:$PATH horcrux-autoupdate"

    def run(m):
        n = m.n1
        m.phase("boot + python")
        m.start_all()
        n.wait_for_shell()
        m.check("init-is-openrc", n.init.name == "openrc", n.init.name)
        n.succeed("setup-interfaces -ar >/dev/null 2>&1; echo 'https://dl-cdn.alpinelinux.org/alpine/v3.24/main' > /etc/apk/repositories")
        n.wait_until_succeeds("apk add --no-cache python3 >/dev/null 2>&1 && python3 --version", 180)

        m.phase("install horcrux-autoupdate, a fake incus 7.7 under the real OpenRC restart semantics, two instances, a lxcfs")
        put(n, "/usr/sbin/horcrux-autoupdate", open(os.path.join(FILES, "horcrux-autoupdate"), "rb").read())
        n.succeed("mkdir -p /etc/horcrux /var/lib/horcrux-autoupdate /var/log/horcrux-autoupdate /usr/local/bin /usr/share/fakeincus /usr/lib/fakeincus "
                  "/var/lib/fakeincus /etc/conf.d && touch /var/log/emerge.log")
        put(n, "/usr/local/bin/emerge", FAKE_EMERGE.encode())
        put(n, "/usr/local/bin/fake-incus-upgrade", UPGRADE.encode())
        n.succeed("for t in emaint etc-update; do printf '#!/bin/sh\\nexit 0\\n' > /usr/local/bin/$t; chmod +x /usr/local/bin/$t; done")
        put(n, "/usr/lib/fakeincus/daemon.py", DAEMON_PY.encode(), "0644")
        put(n, "/usr/bin/incus", CLIENT_PY.encode())
        put(n, "/etc/init.d/incus", INITD.encode())
        n.succeed("echo 7.7 > /usr/share/fakeincus/version; cp /usr/bin/python3 /usr/sbin/incusd; cp /usr/bin/python3 /usr/bin/lxcfs")
        n.succeed("echo 'INCUS_OPTIONS=\"-S /usr/lib/fakeincus/daemon.py\"' > /etc/conf.d/incus")
        n.succeed(n.init.start("incus"))
        n.succeed("incus admin waitready")
        n.succeed("for i in vault web; do nohup setsid sh -c \"echo \\$\\$ > /var/lib/fakeincus/$i.pid; exec sleep 100000\" </dev/null >/dev/null 2>&1 & done; sleep 2")
        n.succeed("nohup setsid sh -c \"echo \\$\\$ > /tmp/lxcfs.pid; exec /usr/bin/lxcfs -c 'import time; time.sleep(100000)'\" </dev/null >/dev/null 2>&1 & sleep 2")
        n.succeed("cat /var/lib/fakeincus/vault.pid /var/lib/fakeincus/web.pid > /tmp/pids.before")
        n.succeed("incus version | grep -q 'Server version: 7.7' && incus exec vault -- true && incus exec web -- true")
        n.succeed(f"{HAU} check; test $? -le 1 && ! {HAU} check | grep -q 'incus daemon'")
        m.check("incus-7.7-healthy", True, "exec works, no drift")

        m.phase("the upgrade: files replaced, nothing restarted -> exec is broken for every instance (the 2026-12-20 incident)")
        n.succeed("fake-incus-upgrade 7.8")
        n.succeed("incus version | grep -q 'Client version: 7.8' && incus version | grep -q 'Server version: 7.7'")
        n.succeed("! incus exec vault -- true 2>&1; incus exec vault -- true 2>&1 | grep -q 'Failed to retrieve PID'")
        n.succeed("ls -l /proc/$(cat /run/incus.pid)/exe | grep -q '(deleted)'")
        out = n.succeed(f"{HAU} check; echo rc=$?")
        m.check("drift-flagged-by-check", "incus daemon is not the installed version" in out and "rc=1" in out, out)
        m.check("lxcfs-flagged-by-check", "lxcfs" in out and "never restarted" in out, out)

        m.phase("restart-services --now: instance-preserving restart + exec proof")
        out = n.succeed(f"{HAU} restart-services --now; echo rc=$?")
        m.check("restart-reports-success", "restarted incus (now 7.8; instances kept 2/2, exec ok in" in out and "rc=0" in out, out)
        n.succeed("incus version | grep -q 'Server version: 7.8'")
        n.succeed("incus exec vault -- true && incus exec web -- true")
        n.succeed("cat /var/lib/fakeincus/vault.pid /var/lib/fakeincus/web.pid | cmp - /tmp/pids.before")
        n.succeed("kill -0 $(cat /var/lib/fakeincus/vault.pid) && kill -0 $(cat /var/lib/fakeincus/web.pid)")
        n.succeed("grep -q 'restart incus: restarted incus' /var/log/horcrux-autoupdate/restart.log")
        m.check("exec-works-instances-kept", True, "same PIDs, exec ok, restart.log written")

        m.phase("lxcfs is flagged, never restarted")
        n.succeed("kill -0 $(cat /tmp/lxcfs.pid) && ls -l /proc/$(cat /tmp/lxcfs.pid)/exe | grep -q '(deleted)'")
        out = n.succeed(f"{HAU} check; echo rc=$?")
        m.check("lxcfs-still-flagged-and-alive", "lxcfs" in out and "incus daemon" not in out and "rc=1" in out, out)

        m.phase("a normal update run whose emerge upgrades incus 7.8 -> 7.9 restarts the daemon in the same run")
        n.succeed("echo 7.9 > /tmp/upgrade-incus; echo '{\"result\": \"ok\", \"started\": 1}' > /var/lib/horcrux-autoupdate/status.json")
        n.succeed(f"{HAU} run")
        n.succeed("grep -q 'restarted incus' /var/lib/horcrux-autoupdate/status.json")
        n.succeed("incus version | grep -q 'Server version: 7.9' && incus exec vault -- true")
        n.succeed("cat /var/lib/fakeincus/vault.pid /var/lib/fakeincus/web.pid | cmp - /tmp/pids.before")
        n.succeed("kill -0 $(cat /tmp/lxcfs.pid)")
        m.check("update-run-restarts-incus", True, "status.json steps.restart mentions incus, exec ok, PIDs unchanged, lxcfs untouched")

        m.phase("hourly trigger with nothing stale does nothing")
        n.succeed("rm -f /tmp/upgrade-incus; before=$(cat /run/incus.pid); " + f"{HAU} restart-services --now; test \"$before\" = \"$(cat /run/incus.pid)\"")
        m.check("no-op-when-in-step", True, "daemon pid unchanged")

        m.phase("an exec that still fails after the restart is a reported failure, not a silent success")
        n.succeed("fake-incus-upgrade 8.0; touch /var/lib/fakeincus/exec-broken")
        out = n.succeed(f"{HAU} restart-services --now; echo rc=$?")
        m.check("failed-exec-reported", "restart failed" in out and "rc=1" in out, out)
        out = n.succeed(f"{HAU} check; echo rc=$?")
        m.check("failed-restart-visible-in-check", "restart failed" in out and "rc=0" not in out, out)

        n.succeed("uptime")
        m.check("never-rebooted", True, "uptime continuous")

    return Test("autoupdate-incus-openrc", nodes=nodes, networks=[], run=run, timeout=900,
                description="horcrux-autoupdate restarts a stale incusd (instances keep running, exec proven) in an OpenRC guest; lxcfs only flagged")
