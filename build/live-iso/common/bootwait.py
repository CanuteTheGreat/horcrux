#!/usr/bin/env python3
"""bootwait: wait for a booting guest on PROGRESS, not on a fixed number of seconds.

Why (patronus run 63536, aarch64 under TCG, uefi-usb-tui-vga): the installed system's initramfs sat 520 s between "ZFS: no ZFS-on-root" and the
root mount on a loaded build host (31 s on an idle one). A fixed `T(300)` (= 900 s with the emulation factor) wait for the web page then ended
while the guest was still booting, and the red line said "no 200 within 300s" although nothing was stuck. A slow host and a stuck guest looked
alike. Here the wait has NO time limit of its own: it ends on success, when QEMU exits, or when the guest shows no sign of life (no serial byte,
no QEMU disk write, no QEMU CPU: the stall guard's evidence) for a whole stall window. Every minute it prints where the boot stands, and it
returns that picture so a red line names the last milestone and the last console line.
"""
import os
import re
import time

import stallguard

MILESTONES = (
    ("firmware/kernel", r"Booting Linux|Linux version"),
    ("initramfs", r"Run /init as init"),
    ("root mounted", r"dracut: Mounted root filesystem|Mounted root filesystem"),
    ("switch root", r"dracut: Switching root"),
    ("entropy ready", r"random: crng init done"),
    ("init started", r"OpenRC [\d.]+ is starting up|systemd\[1\]: Started|Welcome to"),
    ("services starting", r"\* Starting \S+"),
    ("patronus-applyd", r"Starting patronus-applyd"),
    ("patronus-web", r"Starting patronus-web"),
    ("sshd", r"Starting sshd"),
    ("login prompt", r"login:"),
)
_ANSI = re.compile(r"\x1b\[[0-9;?]*[a-zA-Z]")
_KTS = re.compile(r"^\[\s*(\d+\.\d+)\]")


def read_tail(path, nbytes=262144):
    try:
        with open(path, "rb") as f:
            f.seek(0, os.SEEK_END)
            size = f.tell()
            f.seek(max(0, size - nbytes))
            return size, f.read().decode("utf-8", "replace")
    except OSError:
        return 0, ""


def where(serial_path):
    """(summary string, dict) of where the boot stands, from the guest's serial log: last milestone, last kernel timestamp, last console line"""
    size, txt = read_tail(serial_path)
    txt = _ANSI.sub("", txt).replace("\r", "")
    lines = [l for l in txt.split("\n") if l.strip()]
    last_line = lines[-1].strip()[:120] if lines else ""
    kts = None
    for l in reversed(lines):
        m = _KTS.match(l)
        if m:
            kts = float(m.group(1))
            break
    reached = [name for name, rx in MILESTONES if re.search(rx, txt)]
    last = reached[-1] if reached else "nothing on the console yet"
    d = {"serial_bytes": size, "last_milestone": last, "kernel_s": kts, "last_line": last_line}
    s = f"last milestone '{last}'" + (f", kernel clock {kts:.0f}s" if kts is not None else "") + f", serial {size} B, last line: {last_line!r}"
    return s, d


# the console shows the boot is over (OpenRC's last service / a login prompt / systemd's multi-user target)
FINISHED_RX = r"\* Starting local \.\.\.|login:|Reached target .*Multi-User|Enter an option"


def boot_finished(serial_path):
    return re.search(FINISHED_RX, _ANSI.sub("", read_tail(serial_path)[1])) is not None


def wait_until(probe, guard, serial_path, label="boot", poll=5.0, report_every=60.0, alive=None, grace=None, clock=time.monotonic, sleep=time.sleep, out=print):
    """Call probe() every `poll` s until it returns something truthy.

    guard: a stallguard.StallGuard (step() -> None while the guest shows life, else a dict once the stall window is over).
    alive: optional callable, False when QEMU is gone (then waiting is pointless).
    grace: seconds a FINISHED boot (the console says so, FINISHED_RX) gets to make the probe true. Without it a service that crash-loops (CPU and disk
           writes never stop, so the stall guard never fires) would be waited for forever. A boot that is still going has no such limit.
    Returns (value, info). value is probe()'s result or None; info = {"waited": s, "why": "ok"|"stalled"|"qemu-exited", "where": str, ...}."""
    t0 = clock()
    fin_at = None
    next_report = t0 + report_every
    while True:
        v = probe()
        now = clock()
        if v:
            return v, {"waited": round(now - t0), "why": "ok", "where": where(serial_path)[0]}
        if alive is not None and not alive():
            # one last look: the answer may have arrived while the guest exited
            return None, {"waited": round(now - t0), "why": "qemu-exited", "where": where(serial_path)[0]}
        if grace is not None:
            if fin_at is None and boot_finished(serial_path):
                fin_at = now
            if fin_at is not None and now - fin_at >= grace:
                return None, {"waited": round(now - t0), "why": "finished-but-not-ready", "after_boot": round(now - fin_at), "where": where(serial_path)[0]}
        st = guard.step()
        if st:
            return None, {"waited": round(now - t0), "why": "stalled", "idle": int(st["idle"]), "window": int(st["window"]),
                          "last_progress": st["last_progress"], "where": where(serial_path)[0]}
        if now >= next_report:
            out(f"[{label}] {int(now - t0)} s, still booting: {where(serial_path)[0]}; last sign of life: {guard.last_why}", flush=True)
            next_report = now + report_every
        sleep(poll)


def failure_text(what, info):
    """one line for the [FAIL] step: what did not happen, and where the boot stood. A stall says so; a slow boot never ends up here."""
    if info["why"] == "stalled":
        return (f"{what}: the guest showed no sign of life (no serial output, disk write or CPU) for {info['idle']} s after {info['waited']} s of boot; "
                f"{info['where']}")
    if info["why"] == "finished-but-not-ready":
        return f"{what}: the boot finished {info['after_boot']} s earlier ({info['waited']} s in total) and it is still not there; {info['where']}"
    if info["why"] == "qemu-exited":
        return f"{what}: QEMU exited after {info['waited']} s; {info['where']}"
    return f"{what} after {info['waited']} s; {info['where']}"


def boot_guard(vm, window, poll=15.0, cpu_pct=3.0):
    """a stall guard on one VM's QEMU process and serial log, with its own window (seconds)"""
    return stallguard.StallGuard(window, pids_fn=lambda: [vm.p.pid] if vm.p.poll() is None else [], files_fn=lambda: [vm.log.name], poll=poll, cpu_pct=cpu_pct)


def expect_boot(vm, pat, window, label="boot", **kw):
    """vm.expect_raw(pat) without a time limit: ends on the match, on QEMU exiting or when the guest shows no life for `window` s.
    Returns (match or None, info)."""
    g = boot_guard(vm, window)
    return wait_until(lambda: vm.expect_raw(pat, 1), g, vm.log.name, label=label, poll=1.0, alive=lambda: vm.p.poll() is None or bool(vm.raw), **kw)
