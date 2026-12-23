#!/usr/bin/env python3
"""Power actions against real QEMU and real CirrOS guests (driven by
power_actions_e2e.sh). Every action must report success only after the real
state was reached (the QEMU process is checked, not the API's word), say what
is happening while it waits, and never leave two QEMU processes on one disk.

Guests: `ok` reacts to ACPI; `deaf` ignores it (acpid killed); `hung` is a
QEMU process that is stopped (SIGSTOP: no QMP answer, no ACPI, no SIGTERM
handling).

 1. start, shut down (ACPI), reboot, reset, pause, resume, stop on `ok`
 2. `deaf`: shut down and reboot fail after their timeout with the VM still
    running (not killed, not restarted); with force_stop they succeed
 3. REPORTED BUG: Reboot of `deaf` waits, Stop (force off) answers: QEMU must not
    come back. OVERLAP: Reboot of `deaf` waits for the guest; Start,
    Shut down, Reset, Pause during it are refused with the running action
    named; /power says "waiting for the guest ... s left"; Stop (force off)
    cancels the Reboot, answers only when the process is gone, and QEMU is
    NOT back afterwards
 4. two concurrent starts give one QEMU
 5. `hung`: shut down fails fast and says it is still running; Stop kills it
    (SIGKILL) and answers only when the process is gone
Set HX_COLLECT=1 to run every check and report all failures (default: the
first failure ends the run).
"""
import json
import os
import subprocess
import sys
import threading
import time

N = os.environ["N1"]
FAILED = []
COLLECT = os.environ.get("HX_COLLECT") == "1"
ACTIONS = []  # (guest, action) pairs that were exercised with a verified outcome
FALSE_SUCCESS = []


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
    args = ["docker", "exec", N, "python3", "/hx/hx_node.py", "api", method, path]
    if body is not None:
        args.append(json.dumps(body))
    r = subprocess.run(args, capture_output=True, text=True)
    if r.returncode != 0:
        if "TimeoutError" in r.stderr:
            # no answer within the client's 120 s: that is a result, not a crash
            return 599, {"message": "no answer within 120 s"}
        raise SystemExit(f"{method} {path}: {r.stderr}")
    out = json.loads(r.stdout)
    return out["status"], out["body"]


def guest(cfg, cmd):
    sock = cfg["disks"][0]["path"].rsplit(".", 1)[0] + ".serial.sock"
    r = subprocess.run(["docker", "exec", N, "python3", "/hx/hx_node.py", "serial", sock, cmd],
                       capture_output=True, text=True, timeout=900)
    if r.returncode != 0:
        raise SystemExit(f"guest `{cmd}`: {r.stderr}{r.stdout}")
    return r.stdout.strip()


def vm_get(vm):
    return api("GET", f"/vms/{vm}")[1]


def disk_of(vm):
    return vm_get(vm)["disks"][0]["path"]


def qemu_pids(vm):
    """The real QEMU processes of this VM: by pidfile argument and by disk."""
    disk = disk_of(vm)
    out = sh(f"pgrep -f '[q]emu-system.*(horcrux-vm-{vm}.pid|{disk})' || true")
    return sorted(set(out.split()))


def want_one_qemu(vm, what):
    n = len(qemu_pids(vm))
    check(n <= 1, f"{what}: never two QEMU processes on one disk (found {n})")


def wait_until(fn, timeout, step=0.5):
    end = time.time() + timeout
    while time.time() < end:
        if fn():
            return True
        time.sleep(step)
    return False


def create_vm(vm, acpi_deaf=False):
    api("DELETE", f"/vms/{vm}")
    st, b = api("POST", "/vms", {"id": vm, "name": vm, "hypervisor": "qemu", "architecture": "x86_64",
                                  "cpus": 1, "memory": 256, "disk_size": 1, "status": "stopped",
                                  "display": {"protocol": "none"}, "hardware": {}})
    check(st in (200, 201), f"create {vm} ({st})")
    st, b = api("POST", f"/vms/{vm}/import-disk", {"source": "/var/lib/hx/images/cirros.img"})
    check(st in (200, 201), f"{vm}: CirrOS imported ({st})")


def start(vm):
    st, b = api("POST", f"/vms/{vm}/start")
    check(st == 200, f"{vm}: start ({st} {b if st != 200 else ''})")
    ok = wait_until(lambda: len(qemu_pids(vm)) == 1, 20)
    check(ok, f"{vm}: start answered and one QEMU process exists")
    return vm_get(vm)


def make_deaf(vm):
    cfg = vm_get(vm)
    # CirrOS reacts to the power button through acpid and its PWRF handler:
    # an empty handler and a frozen acpid make a guest that ignores ACPI.
    out = guest(cfg, "sudo sh -c 'printf \"#!/bin/sh\\nexit 0\\n\" > /etc/acpi/PWRF/00000080; "
                     "kill -STOP $(pidof acpid)'; ps | grep '[a]cpid'; echo deaf-set")
    check("deaf-set" in out, "the guest was made deaf to ACPI")


def reported_ok_but(vm, state_alive, what):
    """An action answered success: the process state must match."""
    alive = len(qemu_pids(vm)) > 0
    if alive != state_alive:
        FALSE_SUCCESS.append(what)
    check(alive == state_alive, f"{what}: real QEMU process is {'alive' if state_alive else 'gone'} when the answer came")


def st_of(vm):
    return vm_get(vm)["status"]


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


# ------------------------------------------------------------------ 1. ok
def scenario_ok():
    create_vm("pa-ok")
    cfg = start("pa-ok")
    ACTIONS.append(("ok", "start"))
    guest(cfg, "echo up")  # booted: acpid is running
    pid0 = qemu_pids("pa-ok")

    st, _ = api("POST", "/vms/pa-ok/start")
    check(st >= 400, "start of a running VM is refused")
    want_one_qemu("pa-ok", "second start")

    st, b = api("POST", "/vms/pa-ok/pause")
    check(st == 200, f"pause ({st})")
    out = sh(f"python3 /hx/hx_node.py qmp {cfg['disks'][0]['path'].rsplit('.', 1)[0]}.qmp.sock query-status")
    check('"paused"' in out, "pause: QEMU itself reports paused")
    check(st_of("pa-ok") == "paused", "pause: state shown is paused")
    ACTIONS.append(("ok", "pause"))
    st, b = api("POST", "/vms/pa-ok/resume")
    check(st == 200, f"resume ({st})")
    out = sh(f"python3 /hx/hx_node.py qmp {cfg['disks'][0]['path'].rsplit('.', 1)[0]}.qmp.sock query-status")
    check('"running"' in out, "resume: QEMU itself reports running")
    ACTIONS.append(("ok", "resume"))

    st, b = api("POST", "/vms/pa-ok/reset")
    check(st == 200, f"reset ({st})")
    check(qemu_pids("pa-ok") == pid0, "reset keeps the same QEMU process")
    ACTIONS.append(("ok", "reset"))
    guest(vm_get("pa-ok"), "echo back")  # rebooted by the reset

    t = time.time()
    st, b = api("POST", "/vms/pa-ok/shutdown", {"timeout": 90})
    check(st == 200, f"shutdown ({st} {b if st != 200 else ''})")
    reported_ok_but("pa-ok", False, "shut down")
    check(st_of("pa-ok") == "stopped", "shut down: state shown is stopped")
    ACTIONS.append(("ok", "shutdown"))
    log(f"  (shut down took {time.time() - t:.0f}s)")

    start("pa-ok")
    guest(vm_get("pa-ok"), "echo up")
    pid1 = qemu_pids("pa-ok")
    st, b = api("POST", "/vms/pa-ok/reboot", {"timeout": 90})
    check(st == 200, f"reboot ({st} {b if st != 200 else ''})")
    pid2 = qemu_pids("pa-ok")
    check(len(pid2) == 1 and pid2 != pid1, "reboot: a new QEMU process runs, the old one is gone")
    check(st_of("pa-ok") == "running", "reboot: state shown is running")
    ACTIONS.append(("ok", "reboot"))

    st, b = api("POST", "/vms/pa-ok/stop")
    check(st == 200, f"stop ({st})")
    reported_ok_but("pa-ok", False, "stop")
    check(st_of("pa-ok") == "stopped", "stop: state shown is stopped")
    ACTIONS.append(("ok", "stop"))
    st, _ = api("POST", "/vms/pa-ok/stop")
    check(st >= 400, "stop of a stopped VM is refused")


# ---------------------------------------------------------------- 2. deaf
def scenario_deaf():
    create_vm("pa-deaf")
    start("pa-deaf")
    make_deaf("pa-deaf")
    pid0 = qemu_pids("pa-deaf")

    t = time.time()
    st, b = api("POST", "/vms/pa-deaf/shutdown", {"timeout": 6})
    check(st == 409, f"shutdown of a guest that ignores ACPI fails with 409 ({st})")
    check("still running" in json.dumps(b), "the message says the VM is still running")
    check(qemu_pids("pa-deaf") == pid0, "the VM was not killed by a plain shut down")
    check(st_of("pa-deaf") == "running", "state shown is still running")
    ACTIONS.append(("deaf", "shutdown (timeout)"))
    log(f"  (took {time.time() - t:.0f}s)")

    st, b = api("POST", "/vms/pa-deaf/reboot", {"timeout": 6})
    check(st == 409, f"reboot of a guest that ignores ACPI fails with 409 ({st})")
    check(qemu_pids("pa-deaf") == pid0, "reboot: the VM keeps running, not killed, not restarted")
    ACTIONS.append(("deaf", "reboot (timeout)"))

    st, b = api("POST", "/vms/pa-deaf/reboot", {"timeout": 4, "force_stop": True})
    check(st == 200, f"reboot with force_stop works ({st} {b if st != 200 else ''})")
    pids = qemu_pids("pa-deaf")
    check(len(pids) == 1 and pids != pid0, "forced reboot: exactly one new QEMU")
    ACTIONS.append(("deaf", "reboot (force)"))
    make_deaf("pa-deaf")

    st, b = api("POST", "/vms/pa-deaf/shutdown", {"timeout": 4, "force_stop": True})
    check(st == 200, f"shutdown with force_stop works ({st})")
    reported_ok_but("pa-deaf", False, "forced shut down")
    ACTIONS.append(("deaf", "shutdown (force)"))


# ------------------------------------------------ 3a. the reported bug, as is
def scenario_reported_bug():
    """What the admin did: Reboot a guest that ignores ACPI, then (no feedback
    came) Stop. Old code: Stop killed QEMU and answered "stopped", the Reboot
    saw the process gone, took that for a clean shut down and started QEMU
    again: a VM shown stopped while its process runs."""
    create_vm("pa-rb")
    start("pa-rb")
    make_deaf("pa-rb")
    result = {}
    th = threading.Thread(target=lambda: result.__setitem__("rb", api("POST", "/vms/pa-rb/reboot", {"timeout": 40})))
    th.start()
    time.sleep(3)
    st, b = api("POST", "/vms/pa-rb/stop")
    check(st == 200, f"stop during the reboot's wait ({st} {b if st != 200 else ''})")
    time.sleep(8)  # the old reboot loop wakes within 250 ms and starts QEMU again
    n = len(qemu_pids("pa-rb"))
    if n != 0 and st == 200:
        FALSE_SUCCESS.append("stop answered success while QEMU runs again")
    check(n == 0, f"8 s after Stop answered success, no QEMU runs (found {n})")
    check(st_of("pa-rb") == "stopped", f"the state shown ({st_of('pa-rb')}) matches")
    th.join(60)
    log(f"  (the waiting reboot ended with: {json.dumps(result.get('rb'))[:200]})")
    log("  api log: " + sh("grep -a 'pa-rb' /var/lib/hx/api.log | sed 's/\\x1b\\[[0-9;]*m//g' | cut -c1-200 | tail -12", ok=False))
    ACTIONS.append(("deaf", "reboot then stop (reported bug)"))
    api("POST", "/vms/pa-rb/stop")


# --------------------------------------------------------------- 3. overlap
def scenario_overlap():
    create_vm("pa-ov")
    create_vm("pa-oth")
    start("pa-ov")
    make_deaf("pa-ov")
    result = {}

    def long_reboot():
        result["reboot"] = api("POST", "/vms/pa-ov/reboot", {"timeout": 40})

    th = threading.Thread(target=long_reboot)
    th.start()
    time.sleep(3)
    st, pw = api("GET", "/vms/pa-ov/power")
    act = (pw or {}).get("action") if st == 200 else None
    check(st == 200 and act is not None, f"/power names the running action ({st})")
    if act:
        check(act["kind"] == "reboot" and "waiting for the guest" in act["phase"] and "s left" in act["phase"],
              f"/power says what it waits for: {act['phase']!r}")
        check(act["can_force_off"] is True, "/power offers Force off")
    # another VM is not held up by the waiting reboot (a node-wide lock once
    # queued every VM write behind it)
    t = time.time()
    st, b = api("POST", "/vms/pa-oth/start")
    check(st == 200 and time.time() - t < 20,
          f"starting ANOTHER VM during the reboot's wait is not queued behind it ({st}, {time.time() - t:.0f}s)")
    st, b = api("POST", "/vms/pa-oth/stop")
    check(st == 200, f"stopping the other VM during the wait works ({st})")
    ACTIONS.append(("other", "start+stop during a reboot wait"))
    pids = qemu_pids("pa-ov")
    for what, path, body in [("start", "start", None), ("shutdown", "shutdown", {"timeout": 5}),
                             ("reset", "reset", None), ("pause", "pause", None)]:
        st, b = api("POST", f"/vms/pa-ov/{path}", body)
        check(st == 409 and "Reboot is in progress" in json.dumps(b),
              f"{what} during a reboot is refused and names it ({st})")
        ACTIONS.append(("deaf", f"{what} during reboot (refused)"))
    check(qemu_pids("pa-ov") == pids, "refused actions changed nothing")
    st, b = api("POST", "/vms/pa-ov/reboot", {"timeout": 5})
    check(st == 409, f"a second reboot is refused ({st})")

    st, b = api("POST", "/vms/pa-ov/stop")
    check(st == 200, f"force off during the reboot ({st} {b if st != 200 else ''})")
    reported_ok_but("pa-ov", False, "force off during a reboot")
    th.join(60)
    rs, rb = result.get("reboot", (None, None))
    check(rs == 409 and "cancelled" in json.dumps(rb), f"the waiting reboot ends as cancelled ({rs})")
    # the reported bug: the cancelled reboot started the VM again behind the user's back
    time.sleep(6)
    check(len(qemu_pids("pa-ov")) == 0, "6 s later QEMU is still gone (no restart behind the user's back)")
    check(st_of("pa-ov") == "stopped", "state shown stays stopped")
    ACTIONS.append(("deaf", "force off during reboot"))

    # same with a plain shut down being force-offed
    start("pa-ov")
    make_deaf("pa-ov")
    th = threading.Thread(target=lambda: result.__setitem__("sd", api("POST", "/vms/pa-ov/shutdown", {"timeout": 40})))
    th.start()
    time.sleep(3)
    st, b = api("POST", "/vms/pa-ov/stop")
    check(st == 200, f"force off during a shut down ({st})")
    reported_ok_but("pa-ov", False, "force off during a shut down")
    th.join(60)
    check(result["sd"][0] == 409, "the waiting shut down ends as cancelled")
    ACTIONS.append(("deaf", "force off during shutdown"))


# ------------------------------------------------------------- 4. two starts
def scenario_double_start():
    create_vm("pa-ds")
    res = []
    ts = [threading.Thread(target=lambda: res.append(api("POST", "/vms/pa-ds/start")[0])) for _ in range(3)]
    for t in ts:
        t.start()
    for t in ts:
        t.join(120)
    time.sleep(2)
    check(sorted(res).count(200) == 1, f"three concurrent starts: exactly one succeeds ({res})")
    check(len(qemu_pids("pa-ds")) == 1, "three concurrent starts: one QEMU process")
    api("POST", "/vms/pa-ds/stop")
    ACTIONS.append(("ok", "concurrent start x3"))


# ------------------------------------------------------------------ 5. hung
def scenario_hung():
    create_vm("pa-hung")
    start("pa-hung")
    guest(vm_get("pa-hung"), "echo up")
    pid = qemu_pids("pa-hung")[0]
    sh(f"kill -STOP {pid}")
    try:
        t = time.time()
        st, b = api("POST", "/vms/pa-hung/shutdown", {"timeout": 5})
        check(st >= 400, f"shut down of a hung VM does not report success ({st})")
        check("still running" in json.dumps(b) or "does not answer" in json.dumps(b) or "hung" in json.dumps(b),
              f"it says the VM is still running/hung: {json.dumps(b)[:160]}")
        check(len(qemu_pids("pa-hung")) == 1, "the hung VM is still there (no false 'stopped')")
        check(time.time() - t < 40, "the hung VM is reported within 40 s")
        ACTIONS.append(("hung", "shutdown"))
        st, b = api("POST", "/vms/pa-hung/reset")
        check(st >= 400, f"reset of a hung VM does not report success ({st})")
        ACTIONS.append(("hung", "reset"))
        st, b = api("POST", "/vms/pa-hung/stop")
        check(st == 200, f"force off of a hung VM works ({st} {b if st != 200 else ''})")
        reported_ok_but("pa-hung", False, "force off of a hung VM")
        check(st_of("pa-hung") == "stopped", "state shown is stopped")
        ACTIONS.append(("hung", "stop"))
    finally:
        sh(f"kill -CONT {pid} 2>/dev/null; true", ok=False)


ONLY = os.environ.get("HX_ONLY", "")
for key, title, fn in [
    ("ok", "1. a guest that reacts to ACPI: every action", scenario_ok),
    ("deaf", "2. a guest that ignores ACPI", scenario_deaf),
    ("bug", "3a. the reported bug: Stop during a waiting Reboot", scenario_reported_bug),
    ("overlap", "3. overlapping actions on a waiting reboot / shut down", scenario_overlap),
    ("start", "4. concurrent starts", scenario_double_start),
    ("hung", "5. a hung VM", scenario_hung),
]:
    if not ONLY or key in ONLY.split(","):
        run(title, fn)

log(f"actions exercised: {len(ACTIONS)}; false successes: {len(FALSE_SUCCESS)}; failed checks: {len(FAILED)}")
print("RESULT " + json.dumps({"actions_tested": len(ACTIONS), "false_success": len(FALSE_SUCCESS), "failed": FAILED}))
sys.exit(1 if FAILED else 0)
