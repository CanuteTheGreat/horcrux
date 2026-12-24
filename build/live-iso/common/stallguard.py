#!/usr/bin/env python3
"""stallguard: stop a QEMU test only on EVIDENCE OF NO PROGRESS, never because a total time budget ran out.

Owner rule: no fixed time limits on work. A QEMU test (an install under aarch64 TCG can take 4+ hours) may run as long as it needs; it is
stopped only when ALL of these show nothing new for a whole stall window:
  (a) serial: no new bytes in any guest serial log (`*serial*.log` under the watched directories, or the files the harness names)
  (b) disk:   no write by a QEMU process (/proc/<pid>/io write_bytes) and no change in the allocated blocks of a disk image (*.qcow2/*.img/*.raw)
  (c) cpu:    the QEMU processes used less than STALL_CPU_PCT percent of one CPU since the last sample (utime+stime of every thread,
              /proc/<pid>/task/*/stat). Under TCG the vCPU thread spins, so this alone rarely trips; it is the third condition, not the only one.
A sample where any of the three moved resets the window. With no QEMU process running (the harness between two VMs) the window is also
reset: there is nothing to judge, and a hung harness outside any VM is the job-level iso-stall-guard's business.

Window (seconds): env QEMU_STALL_SECS, else 1200 (KVM) / 2700 (TCG, aarch64 on x86 or no /dev/kvm). Sampling: QEMU_STALL_POLL (30 s),
CPU threshold QEMU_STALL_CPU_PCT (3).

Per-step waits in the harness (expect_raw/expect_screen(pat, N), gwait, health, ssh retries) are deliberately NOT converted: each waits for ONE
guest action (a prompt, a page, a service) and fails a NAMED STEP with a diagnostic when it does not happen, then the run goes on or ends
normally. They never end a progressing run as a whole. Waits whose length is the whole job (the installer) are progress waits (see wait_installer).

CLI (used by ci-run.sh, covers every harness script alike, also those that start QEMU themselves):
  stallguard.py [--window S] [--poll S] [--cpu-pct P] [--tcg] [--watch DIR]... -- CMD [ARGS...]
runs CMD in its own session, watches the QEMU processes among its descendants and the serial logs under the --watch dirs; on a stall prints
`[FAIL] stalled: no serial output / disk write / CPU for N s`, the serial tail of every log and the QEMU stderr tails, kills the session, exits 124.
Otherwise exits with CMD's status.
"""
import glob
import os
import signal
import subprocess
import sys
import threading
import time

DEFAULT_WINDOW_KVM = 1200
DEFAULT_WINDOW_TCG = 2700
DISK_GLOBS = ("*.qcow2", "*.img", "*.raw")


def default_window(tcg):
    v = os.environ.get("QEMU_STALL_SECS", "")
    if v.strip():
        return float(v)
    return float(DEFAULT_WINDOW_TCG if tcg else DEFAULT_WINDOW_KVM)


def _stat_fields(path):
    """fields 3.. of a /proc stat file as a list (index 0 = state); comm may contain spaces and ')'"""
    with open(path) as f:
        s = f.read()
    return s[s.rindex(")") + 2:].split()


class StallGuard:
    """Samples progress of the QEMU processes below `root_pid` (or of the pids `pids_fn()` returns) and the watched files.

    step(now) -> None while progressing, or a dict describing the stall once the window is exceeded. run() loops step() every `poll` seconds and
    calls on_stall(info) once. proc_root / clk_tck / clock are injectable so the unit tests use a fake /proc tree and a fake clock."""

    def __init__(self, window, root_pid=None, pids_fn=None, watch_dirs=(), files_fn=None, poll=30.0, cpu_pct=3.0,
                 on_stall=None, proc_root="/proc", clk_tck=None, clock=time.monotonic, sleep=time.sleep):
        self.window_src, self.poll, self.cpu_pct = window, float(poll), float(cpu_pct)   # window: seconds, or a callable (the accel is known only after argument parsing)
        self.root_pid, self.pids_fn = root_pid, pids_fn
        self.watch_dirs, self.files_fn = list(watch_dirs), files_fn
        self.on_stall, self.proc_root = on_stall, proc_root
        self.clk_tck = clk_tck or os.sysconf("SC_CLK_TCK")
        self.clock, self.sleep = clock, sleep
        self.last_progress = clock()
        self.last_why = "start"
        self.prev = None            # previous sample
        self.stop = threading.Event()

    @property
    def window(self):
        w = self.window_src
        return float(w() if callable(w) else w)

    # ------------------------------------------------------------------ sources
    def _children_map(self):
        kids = {}
        try:
            names = os.listdir(self.proc_root)
        except OSError:
            return kids
        for n in names:
            if not n.isdigit():
                continue
            try:
                f = _stat_fields(f"{self.proc_root}/{n}/stat")
                kids.setdefault(int(f[1]), []).append(int(n))
            except (OSError, ValueError, IndexError):
                continue
        return kids

    def _comm(self, pid):
        try:
            with open(f"{self.proc_root}/{pid}/comm") as f:
                return f.read().strip()
        except OSError:
            return ""

    def qemu_pids(self):
        if self.pids_fn is not None:
            return sorted(set(self.pids_fn()))
        if self.root_pid is None:
            return []
        kids, out, todo = self._children_map(), [], [self.root_pid]
        while todo:
            p = todo.pop()
            for c in kids.get(p, []):
                todo.append(c)
                if self._comm(c).startswith("qemu-system"):
                    out.append(c)
        return sorted(out)

    def cpu_ticks(self, pid):
        """utime+stime over all threads of pid"""
        total, seen = 0, False
        for p in glob.glob(f"{self.proc_root}/{pid}/task/*/stat"):
            try:
                f = _stat_fields(p)
                total += int(f[11]) + int(f[12])
                seen = True
            except (OSError, ValueError, IndexError):
                continue
        if not seen:
            try:
                f = _stat_fields(f"{self.proc_root}/{pid}/stat")
                total = int(f[11]) + int(f[12])
            except (OSError, ValueError, IndexError):
                pass
        return total

    def write_bytes(self, pid):
        try:
            with open(f"{self.proc_root}/{pid}/io") as f:
                for line in f:
                    if line.startswith("write_bytes:"):
                        return int(line.split()[1])
        except (OSError, ValueError, IndexError):
            pass
        return 0

    def serial_files(self):
        files = set()
        for d in self.watch_dirs:
            files.update(glob.glob(os.path.join(d, "**", "*serial*.log"), recursive=True))
        if self.files_fn:
            files.update(self.files_fn())
        return sorted(files)

    def disk_files(self):
        files = set()
        for d in self.watch_dirs:
            for g in DISK_GLOBS:
                files.update(glob.glob(os.path.join(d, "**", g), recursive=True))
        return sorted(files)

    def sample(self, now):
        pids = self.qemu_pids()
        ser = 0
        for p in self.serial_files():
            try:
                ser += os.stat(p).st_size
            except OSError:
                pass
        blocks = 0
        for p in self.disk_files():
            try:
                blocks += os.stat(p).st_blocks
            except OSError:
                pass
        return {"t": now, "pids": pids, "serial": ser, "blocks": blocks,
                "wbytes": sum(self.write_bytes(p) for p in pids), "ticks": sum(self.cpu_ticks(p) for p in pids)}

    # ------------------------------------------------------------------ judgement
    def step(self, now=None):
        now = self.clock() if now is None else now
        cur, prev = self.sample(now), self.prev
        self.prev = cur
        why = None
        if not cur["pids"]:
            why = "no QEMU running"
        elif prev is None or prev["pids"] != cur["pids"]:
            why = "QEMU set changed"
        else:
            if cur["serial"] != prev["serial"]:
                why = "serial output"
            elif cur["wbytes"] > prev["wbytes"] or cur["blocks"] != prev["blocks"]:
                why = "disk write"
            else:
                dt = max(cur["t"] - prev["t"], 1e-6)
                pct = (cur["ticks"] - prev["ticks"]) / self.clk_tck / dt * 100.0
                if pct >= self.cpu_pct:
                    why = f"cpu {pct:.0f}%"
        if why:
            self.last_progress, self.last_why = now, why
            return None
        idle = now - self.last_progress
        if idle >= self.window:
            return {"idle": idle, "window": self.window, "last_progress": self.last_why, "pids": cur["pids"]}
        return None

    def run(self):
        while not self.stop.is_set():
            self.sleep(self.poll)
            if self.stop.is_set():
                return
            info = self.step()
            if info:
                if self.on_stall:
                    self.on_stall(info)
                return

    def start_thread(self):
        t = threading.Thread(target=self.run, daemon=True, name="stallguard")
        t.start()
        return t


# ---------------------------------------------------------------------- reporting (shared by the in-process guard and the CLI)
def tail_file(path, nbytes=4000, lines=40):
    try:
        with open(path, "rb") as f:
            f.seek(0, os.SEEK_END)
            f.seek(max(0, f.tell() - nbytes))
            data = f.read().decode("utf-8", "replace")
    except OSError:
        return ""
    return "\n".join(data.splitlines()[-lines:])


def stall_report(info, serial_files, err_files):
    out = [f"[FAIL] stalled: no serial output / disk write / CPU for {int(info['idle'])} s "
           f"(window {int(info['window'])} s, last progress: {info['last_progress']}); test stopped, QEMU killed"]
    for p in serial_files:
        out.append(f"--- serial tail {p}:\n{tail_file(p)}")
    for p in err_files:
        t = tail_file(p, 2000, 20)
        out.append(f"--- QEMU stderr {p}:\n{t or '(empty)'}")
    return "\n".join(out)


def watch_err_files(dirs):
    files = set()
    for d in dirs:
        files.update(glob.glob(os.path.join(d, "**", "*qemu.err"), recursive=True))
    return sorted(files)


# ---------------------------------------------------------------------- CLI wrapper
def main(argv):
    import argparse
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--window", type=float, default=None, help="stall window in seconds (default env QEMU_STALL_SECS, else 1200 KVM / 2700 TCG)")
    ap.add_argument("--poll", type=float, default=float(os.environ.get("QEMU_STALL_POLL", 30)))
    ap.add_argument("--cpu-pct", type=float, default=float(os.environ.get("QEMU_STALL_CPU_PCT", 3)))
    ap.add_argument("--tcg", action="store_true", help="emulated guest: use the longer default window")
    ap.add_argument("--watch", action="append", default=[], help="directory searched for *serial*.log, qemu.err and disk images")
    ap.add_argument("cmd", nargs=argparse.REMAINDER)
    a = ap.parse_args(argv)
    cmd = a.cmd[1:] if a.cmd[:1] == ["--"] else a.cmd
    if not cmd:
        ap.error("no command")
    window = a.window if a.window is not None else default_window(a.tcg)
    env = dict(os.environ, HX_STALLGUARD="1")       # tells the harness's own in-process guard to stay out of the way
    p = subprocess.Popen(cmd, start_new_session=True, env=env)

    def kill_group(sig):
        try:
            os.killpg(p.pid, sig)
        except OSError:
            pass

    for s in (signal.SIGTERM, signal.SIGINT):
        signal.signal(s, lambda *_: (kill_group(signal.SIGTERM), None))
    fired = threading.Event()

    def on_stall(info):
        fired.set()
        print(stall_report(info, g.serial_files(), watch_err_files(a.watch)), flush=True)
        kill_group(signal.SIGTERM)
        time.sleep(30)
        kill_group(signal.SIGKILL)

    g = StallGuard(window, root_pid=os.getpid(), watch_dirs=a.watch, poll=a.poll, cpu_pct=a.cpu_pct, on_stall=on_stall)
    g.start_thread()
    rc = p.wait()
    g.stop.set()
    if fired.is_set():
        time.sleep(1)
        return 124
    # the session leader is gone: make sure no QEMU of the group outlives it
    kill_group(signal.SIGKILL)
    return rc if rc >= 0 else 128 - rc


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
