#!/usr/bin/env python3
"""The `horcrux` CLI as ROOT over the local admin socket, against a real
horcrux-api and a real CirrOS guest under QEMU (driven by local_socket_e2e.sh).

Root on the host uses /run/horcrux-incus-admin.sock: no HORCRUX_SERVER, no
login, no token in the container, so a command that quietly fell back to
HTTPS would fail with 401. Every check looks at the real QEMU process, not at
the API's word.

 1. VM: list, show, start, exec on a guest agent that does not answer (the
    CLI says so), SHUTDOWN WITH A DEAD GUEST AGENT (`guest_agent: true`, the
    guest has none, but reacts to ACPI: the power button is used at once, no
    wait for the agent), start, exec on an answering (scripted) agent,
    restart, stop
 2. errors: an unknown VM is named; an unknown route says this version does
    not offer it
 3. one command of every other CLI command group: no route-level error (404
    "does not offer", 401/403) over the socket. A command may fail for its own
    reasons (no Docker here, no cluster): that is a different error
Set HX_COLLECT=1 to report all failures (default: the first one ends the run).
"""
import base64
import json
import os
import re
import subprocess
import textwrap
import time

N = os.environ["N1"]
FAILED = []
COLLECT = os.environ.get("HX_COLLECT") == "1"
COMMANDS = []  # (group, argv) of every CLI command that was run and checked
VM = "ls-vm"

# Messages that mean "the front door was wrong", whatever the command is.
# "401"/"403" are matched as whole numbers: `user list` prints random UUIDs, and one of them
# contains "401" or "403" now and then (a bare substring made this test flaky).
DOOR_ERRORS = ("does not offer", "local admin socket", "local node only", "Unauthorized",
               "Authentication", "Forbidden", "Permission check failed")
DOOR_CODES = re.compile(r"(?<![0-9A-Za-z-])(401|403)(?![0-9A-Za-z-])")


def log(m):
    print(m, flush=True)


def check(cond, what):
    if cond:
        log(f"  ok: {what}")
    else:
        log(f"  FAIL: {what}")
        FAILED.append(what)
        if not COLLECT:
            raise SystemExit(f"check failed: {what}")


def sh(cmd, ok=True):
    r = subprocess.run(["docker", "exec", N, "bash", "-c", cmd], capture_output=True, text=True)
    if ok and r.returncode != 0:
        raise SystemExit(f"{cmd}: {r.stderr}{r.stdout}")
    return (r.stdout + (r.stderr if not ok else "")).strip()


def api(method, path, body=None):
    """Admin API call over HTTPS (set-up only: the VM is created this way)."""
    args = ["docker", "exec", N, "python3", "/hx/hx_node.py", "api", method, path]
    if body is not None:
        args.append(json.dumps(body))
    r = subprocess.run(args, capture_output=True, text=True)
    if r.returncode != 0:
        raise SystemExit(f"{method} {path}: {r.stderr}")
    out = json.loads(r.stdout)
    return out["status"], out["body"]


def cli(*argv, env=None, timeout=300):
    """Run `horcrux ARGV` as root in the container. Returns (rc, stdout+stderr)."""
    pre = ""
    for k, v in (env or {}).items():
        pre += f"{k}={v} "
    r = subprocess.run(["docker", "exec", N, "bash", "-c", pre + "horcrux " + " ".join(map(quote, argv))],
                       capture_output=True, text=True, timeout=timeout)
    return r.returncode, (r.stdout + r.stderr).strip()


def quote(s):
    import shlex
    return shlex.quote(s)


def guest(cfg, cmd):
    sock = cfg["disks"][0]["path"].rsplit(".", 1)[0] + ".serial.sock"
    r = subprocess.run(["docker", "exec", N, "python3", "/hx/hx_node.py", "serial", sock, cmd],
                       capture_output=True, text=True, timeout=900)
    if r.returncode != 0:
        raise SystemExit(f"guest `{cmd}`: {r.stderr}{r.stdout}")
    return r.stdout.strip()


def vm_get(vm):
    return api("GET", f"/vms/{vm}")[1]


def qemu_pids(vm):
    disk = vm_get(vm)["disks"][0]["path"]
    out = sh(f"pgrep -f '[q]emu-system.*(horcrux-vm-{vm}.pid|{disk})' || true")
    return sorted(set(out.split()))


def wait_until(fn, timeout, step=0.5):
    end = time.time() + timeout
    while time.time() < end:
        if fn():
            return True
        time.sleep(step)
    return False


FAKE_AGENT = textwrap.dedent('''
    import base64, json, os, socket, sys, threading
    path = sys.argv[1]
    try: os.unlink(path)
    except FileNotFoundError: pass
    s = socket.socket(socket.AF_UNIX); s.bind(path); s.listen(8)
    jobs = {}
    def serve(c):
        f = c.makefile("rwb", buffering=0)
        for line in iter(f.readline, b""):
            line = line.lstrip(b"\\xff")
            try: req = json.loads(line)
            except ValueError: continue
            a = req.get("arguments", {})
            ex = req.get("execute")
            if ex == "guest-sync-delimited":
                f.write(b"\\xff" + json.dumps({"return": a["id"]}).encode() + b"\\n"); continue
            if ex == "guest-exec":
                pid = 4000 + len(jobs); jobs[pid] = [a.get("path", "")] + a.get("arg", [])
                r = {"return": {"pid": pid}}
            elif ex == "guest-exec-status":
                cmd = jobs.get(a.get("pid"), ["?"])
                out = base64.b64encode((" ".join(cmd) + "\\n").encode()).decode()
                r = {"return": {"exited": True, "exitcode": 0, "out-data": out}}
            else:
                r = {"error": {"desc": "unknown command"}}
            f.write(json.dumps(r).encode() + b"\\n")
    while True:
        c, _ = s.accept()
        threading.Thread(target=serve, args=(c,), daemon=True).start()
''')


def run(name, fn):
    log(f"== {name}")
    try:
        fn()
    except SystemExit as e:
        if not COLLECT:
            raise
        FAILED.append(f"{name}: {e}")
    except Exception as e:  # noqa: BLE001
        FAILED.append(f"{name}: {e!r}")
        log(f"  FAIL: {name}: {e!r}")
        if not COLLECT:
            raise


def start_vm_with_cli():
    rc, out = cli("vm", "start", VM)
    check(rc == 0, f"`vm start` over the socket ({out})")
    check(wait_until(lambda: len(qemu_pids(VM)) == 1, 20), "start: one real QEMU process")
    cfg = vm_get(VM)
    guest(cfg, "echo up")  # booted: acpid runs
    return cfg


def scenario_vm():
    api("DELETE", f"/vms/{VM}")
    st, b = api("POST", "/vms", {"id": VM, "name": VM, "hypervisor": "qemu", "architecture": "x86_64",
                                  "cpus": 1, "memory": 256, "disk_size": 1, "status": "stopped",
                                  "display": {"protocol": "none"},
                                  # the guest agent is ON; CirrOS has none, so it never answers
                                  "hardware": {"guest_agent": True}})
    check(st in (200, 201), f"create {VM} ({st})")
    st, b = api("POST", f"/vms/{VM}/import-disk", {"source": "/var/lib/hx/images/cirros.img"})
    check(st in (200, 201), f"CirrOS imported ({st})")

    # the CLI really uses the socket: without it there is no login to fall back on
    rc, out = cli("vm", "list", env={"HORCRUX_NO_LOCAL_SOCKET": "1"})
    check(rc != 0, "without the socket the same command needs a login (so the socket is what works)")
    rc, out = cli("vm", "list")
    check(rc == 0 and VM in out, f"`vm list` over the socket shows the VM ({out[:80]})")
    COMMANDS.append(("vm", "list"))
    rc, out = cli("vm", "show", VM)
    check(rc == 0 and VM in out, "`vm show` over the socket")
    COMMANDS.append(("vm", "show"))

    cfg = start_vm_with_cli()
    COMMANDS.append(("vm", "start"))
    pid0 = qemu_pids(VM)

    # the guest agent is on in the config but does not answer
    t = time.time()
    rc, out = cli("vm", "exec", VM, "--", "/bin/echo", "hi")
    check(rc != 0 and "guest agent did not answer" in out,
          f"`vm exec` with a dead guest agent says the agent did not answer ({out[:160]})")
    check("does not offer" not in out and "404" not in out, "that is not a route error")
    log(f"  (exec gave up after {time.time() - t:.0f}s)")
    COMMANDS.append(("vm", "exec (dead agent)"))

    # SHUTDOWN WITH A DEAD GUEST AGENT: the guest reacts to ACPI, the power button is used at once
    t = time.time()
    rc, out = cli("vm", "shutdown", VM, "--timeout", "90")
    took = time.time() - t
    check(rc == 0, f"`vm shutdown` over the socket with a dead guest agent ({out})")
    check(len(qemu_pids(VM)) == 0, "shutdown: the real QEMU process is gone when the answer came")
    check(took < 45, f"shutdown did not wait for the guest agent ({took:.0f}s)")
    check(vm_get(VM)["status"] == "stopped", "shutdown: state shown is stopped")
    COMMANDS.append(("vm", "shutdown (dead agent)"))

    cfg = start_vm_with_cli()
    # an answering agent: swap a scripted one in at the VM's agent socket
    sock = cfg["disks"][0]["path"].rsplit(".", 1)[0] + ".qga.sock"
    open("/tmp/ls-fake-agent.py", "w").write(FAKE_AGENT)
    subprocess.run(["docker", "cp", "/tmp/ls-fake-agent.py", f"{N}:/hx/fake-agent.py"], check=True)
    subprocess.run(["docker", "exec", "-d", N, "python3", "/hx/fake-agent.py", sock], check=True)
    check(wait_until(lambda: sh(f"test -S {sock} && echo y || true") == "y", 10), "scripted agent is listening")
    rc, out = cli("vm", "exec", VM, "--", "/bin/echo", "hello")
    check(rc == 0 and "/bin/echo hello" in out, f"`vm exec` over the socket runs on an answering agent ({out})")
    COMMANDS.append(("vm", "exec"))
    sh("pkill -f '[f]ake-agent.py' || true", ok=False)

    pid1 = qemu_pids(VM)
    rc, out = cli("vm", "restart", VM, "--timeout", "90")
    check(rc == 0, f"`vm restart` over the socket ({out})")
    pid2 = qemu_pids(VM)
    check(len(pid2) == 1 and pid2 != pid1, "restart: a new QEMU process runs, the old one is gone")
    COMMANDS.append(("vm", "restart"))

    rc, out = cli("vm", "stop", VM)
    check(rc == 0, f"`vm stop` over the socket ({out})")
    check(len(qemu_pids(VM)) == 0, "stop: the real QEMU process is gone")
    COMMANDS.append(("vm", "stop"))


def scenario_errors():
    rc, out = cli("vm", "shutdown", "no-such-vm")
    check(rc != 0 and "no-such-vm" in out, f"unknown VM is named in the error ({out})")
    check("does not offer" not in out, "an unknown VM is not reported as an unknown route")
    rc, out = cli("api", "create", "/api/vms/x/no-such-action")
    check(rc != 0 and "does not offer POST /api/vms/x/no-such-action" in out,
          f"unknown route: the error says this version does not offer it ({out})")
    check("local admin socket" not in out or "restart" in out, "and says what to do")


# (group, argv): one read-only command of every other CLI command group.
SWEEP = [
    ("storage", ["storage", "list"]),
    ("backup", ["backup", "list"]),
    ("node", ["node", "maintenance", "lsnode", "status"]),
    ("datastore", ["datastore", "list"]),
    ("declarative", ["export"]),
    ("cluster", ["cluster", "list"]),
    ("user", ["user", "list"]),
    ("user", ["user", "roles"]),
    ("ha", ["ha", "list"]),
    ("container", ["container", "list"]),
    ("snapshot", ["snapshot", "list", VM]),
    ("clone", ["clone", "list"]),
    ("replication", ["replication", "list"]),
    ("nas", ["nas", "share-list"]),
    ("audit", ["audit", "query", "--limit", "5"]),
    ("monitor", ["monitor", "node"]),
    ("sandbox", ["sandbox", "list"]),
    ("domain", ["domain", "list"]),
    ("power", ["power", "status"]),
    ("versions", ["versions"]),
    ("ceph", ["ceph", "releases"]),
    ("kernel", ["kernel", "status"]),
    ("api", ["api", "get", "/api/vms"]),
    ("api", ["api", "ls", "/api/vms"]),
]


def scenario_sweep():
    for group, argv in SWEEP:
        rc, out = cli(*argv)
        door = [m for m in DOOR_ERRORS if m in out] + DOOR_CODES.findall(out)
        check(rc != 2 and "unrecognized" not in out, f"`horcrux {' '.join(argv)}` is a command of this CLI ({out[:100]})")
        check(not door, f"`horcrux {' '.join(argv)}` over the socket: no route/login error "
                        f"(rc={rc}, {door}: {out[:200]})")
        COMMANDS.append((group, " ".join(argv)))


for name, fn in [("VM over the socket", scenario_vm), ("errors", scenario_errors), ("command groups", scenario_sweep)]:
    run(name, fn)

log(f"commands run over the socket: {len(COMMANDS)}")
for g, c in COMMANDS:
    log(f"  - {g}: {c}")
json.dump({"e2e_commands": len(COMMANDS), "groups": sorted({g for g, _ in COMMANDS})},
          open(os.environ.get("HX_E2E_OUT", "/tmp/local-socket-e2e.json"), "w"))
if FAILED:
    raise SystemExit("FAILED:\n  " + "\n  ".join(FAILED))
log("ALL OK")
