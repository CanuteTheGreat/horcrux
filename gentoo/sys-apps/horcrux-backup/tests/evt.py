"""Event helpers for the process tests: wait for something to HAPPEN (a child stopped, a file appeared, a waiter showed
up in /proc/locks), never for a number of seconds.  DEADLINE is only what a deadlock reaches; no test asserts how long
anything took, so a loaded host makes tests slow, never red."""
import os
import time

DEADLINE = 120.0


def wait_until(pred, what="the event", secs=DEADLINE, pace=0.02, each=None):
    """Poll pred until true.  `each` runs every round (tests use it to keep a fake pressure file fresh)."""
    end = time.monotonic() + secs
    while True:
        if each:
            each()
        if pred():
            return
        if time.monotonic() > end:
            raise AssertionError(f"never happened: {what}")
        time.sleep(pace)


def children_of(pid):
    out = []
    for name in os.listdir("/proc"):
        if name.isdigit():
            try:
                with open(f"/proc/{name}/stat") as f:
                    rest = f.read().rsplit(")", 1)[1].split()
            except (OSError, IndexError):
                continue
            if int(rest[1]) == pid:
                out.append(int(name))
    return out


def state_of(pid):
    try:
        with open(f"/proc/{pid}/stat") as f:
            return f.read().rsplit(")", 1)[1].split()[0]
    except (OSError, IndexError):
        return "?"


def child_state(guard_pid):
    """'T' while the guard has its child stopped; the state letter of the (first) child otherwise; '-' if none."""
    kids = children_of(guard_pid)
    return state_of(kids[0]) if kids else "-"


def lock_waiters(lockfile):
    """Number of blocked flock requests on this file (what the queue rules look at)."""
    ino = os.stat(lockfile).st_ino
    with open("/proc/locks") as f:
        return sum(1 for line in f if "->" in line and f":{ino} " in line)


def has_descendant(pid, needle):
    """Is pid, or a process below it, running a command line that contains needle (e.g. the queue runner of a prune;
    ctg-restic execs into it)?"""
    todo = [pid]
    while todo:
        cur = todo.pop()
        try:
            with open(f"/proc/{cur}/cmdline", "rb") as f:
                if needle.encode() in f.read():
                    return True
        except OSError:
            pass
        todo.extend(children_of(cur))
    return False
