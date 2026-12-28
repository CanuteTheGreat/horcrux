#!/usr/bin/env python3
"""Driven by domains_init_e2e.sh inside a container whose PID 1 is systemd or openrc-init; horcrux-api is the init's service."""
import json, os, ssl, subprocess, sys, time, urllib.error, urllib.request

INIT = os.environ["INIT"]
API = "https://127.0.0.1:8006/api"
CTX = ssl.create_default_context(); CTX.check_hostname = False; CTX.verify_mode = ssl.CERT_NONE
TOKEN = None
STORE = "/var/lib/horcrux/vms"


def call(method, path, body=None, ok=(200, 201, 202, 204)):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(API + path, data=data, method=method)
    req.add_header("Content-Type", "application/json")
    if TOKEN:
        req.add_header("Authorization", "Bearer " + TOKEN)
    try:
        with urllib.request.urlopen(req, context=CTX, timeout=300) as r:
            status, text = r.status, r.read().decode()
    except urllib.error.HTTPError as e:
        status, text = e.code, e.read().decode()
    if ok is not None and status not in ok:
        raise SystemExit(f"FAIL {method} {path} -> {status}: {text}")
    try:
        return status, json.loads(text) if text else None
    except ValueError:
        return status, text


def diagnose():
    """Why does the service not run? Printed on every failure: the binary's own start-up output, its libraries, the init's view."""
    out = ["---- diagnosis (INIT=%s)" % INIT]
    for c in ("uname -r; . /etc/os-release; echo $PRETTY_NAME; ldd --version | head -1",
              "ldd /usr/bin/horcrux-api 2>&1 | grep -i 'not found'; echo ldd-missing-done",
              "timeout 5 /usr/bin/horcrux-api 2>&1 | head -15",
              "systemctl status horcrux-api --no-pager -l 2>&1 | head -30; journalctl -u horcrux-api --no-pager -n 40 2>&1" if INIT == "systemd"
              else "rc-service horcrux-api status 2>&1; rc-status 2>&1 | head -20; ls -la /run/horcrux-api.pid 2>&1; tail -n 40 /var/log/horcrux/*.log 2>&1",
              "ps -eo pid,args | grep [h]orcrux | head"):
        r = sh(c)
        out.append("$ " + c + "\n" + r.stdout + r.stderr)
    print("\n".join(out), flush=True)


def check(cond, what):
    if not cond:
        diagnose()
        raise SystemExit("FAIL " + what)
    print("ok -", what, flush=True)


def sh(cmd):
    return subprocess.run(cmd, shell=True, capture_output=True, text=True)


def login():
    global TOKEN
    for _ in range(60):
        try:
            _, r = call("POST", "/auth/login", {"username": "admin", "password": "admin"}, ok=(200,))
            TOKEN = r.get("ticket") or r.get("token")
            return
        except (SystemExit, OSError, urllib.error.URLError):
            time.sleep(1)
    raise SystemExit("FAIL no login after the service came back")


def service(action):
    if INIT == "systemd":
        r = sh(f"systemctl {action} horcrux-api")
    else:
        r = sh(f"rc-service horcrux-api {action}")
    if r.returncode:
        raise SystemExit(f"FAIL service {action}: {r.stdout}{r.stderr}")


def main_pid():
    if INIT == "systemd":
        return int(sh("systemctl show -p MainPID --value horcrux-api").stdout.strip())
    return int(open("/run/horcrux-api.pid").read().strip())


def alive(pid):
    return sh(f"kill -0 {pid}").returncode == 0


def pid_of(vm):
    return int(open(f"/var/run/horcrux-vm-{vm}.pid").read().strip())


def traces(ident):
    out = sh(f"find /var/lib/horcrux /var/run /run -xdev -name '*{ident}*' 2>/dev/null").stdout.split()
    out += [l for l in sh("ps -eo args").stdout.splitlines() if ident in l]
    return out


def wait_api():
    for _ in range(90):
        if sh("curl -skf https://127.0.0.1:8006/api/health").returncode == 0:
            return
        time.sleep(1)
    raise SystemExit("FAIL the API did not come back")


want = {"systemd": "systemd", "openrc": "openrc-init"}[INIT]
check(sh("ps -p 1 -o comm=").stdout.strip() == want, f"PID 1 is {want}")
check(main_pid() > 1 and alive(main_pid()), "horcrux-api runs as the init's service")
login()
sh("ip link add hxz-work type bridge && ip link set hxz-work up; ip link add hxz-untrust type bridge && ip link set hxz-untrust up")
sh("qemu-img create -q -f qcow2 /tmp/t1.qcow2 64M")
call("POST", "/domains/templates", {"name": "deb", "source_path": "/tmp/t1.qcow2"})
_, w = call("POST", "/domains", {"name": "work", "class": "work", "template": "deb", "memory_mb": 128})
_, v = call("POST", "/domains", {"name": "vault", "class": "vault", "template": "deb", "memory_mb": 128})
call("POST", f"/domains/{w['id']}/start")
check(os.path.exists(f"/var/run/horcrux-vm-{w['id']}.pid") and alive(pid_of(w["id"])), "a persistent domain runs under the service")
_, s1 = call("POST", "/domains", {"name": "scratch", "class": "disposable", "template": "deb", "memory_mb": 128})
call("POST", f"/domains/{s1['id']}/start")
q1 = pid_of(s1["id"])
check(alive(q1) and len(traces(s1["id"])) >= 4, "a disposable domain runs and has files, a record and a process")

# 1. a normal restart of the service with the disposable domain still open
before = main_pid()
service("restart")
wait_api(); login()
check(main_pid() != before and alive(main_pid()), "the service was restarted by the init system")
check(traces(s1["id"]) == [] and not alive(q1), f"after the restart nothing of the disposable domain is left: {traces(s1['id'])}")
_, lst = call("GET", "/domains")
check(sorted(d["name"] for d in lst) == ["vault", "work"], "the persistent domains are still known")
check(alive(pid_of(w["id"])), "a running persistent domain was not touched by the service restart (the unit does not kill guests)")

# 2. the manager is killed hard while another disposable domain runs
_, s2 = call("POST", "/domains", {"name": "scratch2", "class": "disposable", "template": "deb", "memory_mb": 128})
call("POST", f"/domains/{s2['id']}/start")
q2 = pid_of(s2["id"])
before = main_pid()
os.kill(before, 9)
time.sleep(1)
if INIT == "systemd":
    for _ in range(40):  # Restart=on-failure, RestartSec=5s
        if sh("systemctl is-active horcrux-api").stdout.strip() == "active" and main_pid() != before:
            break
        time.sleep(1)
else:
    sh("rc-service horcrux-api zap"); service("start")  # OpenRC has no supervisor in the shipped script
wait_api(); login()
check(main_pid() != before, "horcrux-api came back" + (" by systemd's Restart=on-failure" if INIT == "systemd" else " through the init script"))
check(traces(s2["id"]) == [] and not alive(q2), f"after the crash nothing of the second disposable domain is left: {traces(s2['id'])}")

# 2b. the system log of this init system names neither disposable domain (systemd: the journal, which also records the units
# and scopes the init made for the process; OpenRC: the files under /var/log)
def log_hits(ident):
    if INIT == "systemd":
        return sh(f"journalctl --no-pager -b 2>/dev/null | grep -aF -e {ident} | head -5").stdout.strip().splitlines()
    return sh(f"grep -rlaF -e {ident} /var/log 2>/dev/null").stdout.split()


hits = {k: log_hits(k) for k in (s1["id"], s2["id"], s1["name"], s2["name"])}
hits = {k: v for k, v in hits.items() if v}
check(hits == {}, f"the {INIT} system log names no disposable domain (id or random name): {hits}")

# 3. the persistent domains still work after all that
call("POST", f"/domains/{w['id']}/stop")
time.sleep(1)
call("POST", f"/domains/{w['id']}/start")
call("POST", f"/domains/{v['id']}/start")
vc = open(f"/proc/{pid_of(v['id'])}/cmdline").read().split("\0")
check("-nic" in vc and vc[vc.index("-nic") + 1] == "none", "the vault starts after the restarts with no network device")
call("POST", f"/domains/{w['id']}/stop"); call("POST", f"/domains/{v['id']}/stop")
print(f"PROOF init_{INIT} true", flush=True)
