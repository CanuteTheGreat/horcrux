#!/usr/bin/env python3
"""Stop a leg of VM cases that keeps failing the same way before the scenario starts (PM 2026-12-31, run 73159: 4 cases, each 108 min, the same
"ssh not reachable" at the start from a prepared image; the later cases could not tell anything new).

Use in the loop that runs the cases of a leg one after the other, after each case:

    python3 -B ci/vmt-case-guard.py CASE_LOG STATE_FILE CASE_NAME || break

CASE_LOG is the output of `python3 -m vmtest run ...` of that case. A case that failed with a SETUP error (the machine never came up or was not
reachable, its base was not found; not a failed check of the scenario) writes its message to STATE_FILE. When the next case fails with the same
message, this prints why and exits 3: the loop stops and the leg is red with that one cause. A case that passes, or fails for another reason,
clears the state. Exit 0 = go on.
"""
import os
import re
import sys

SETUP = re.compile(r"ssh not reachable|QEMU exited|not reachable|did not boot|no shell|serial shell|is not in the store|did not write|No such file or directory.*(qcow2|\.key|base)", re.I)


def failure(log):
    """the message of the last `FAILED name (message)` line, digits (seconds, ports, pids) normalised; None when the case passed or printed none"""
    msg = None
    for ln in log.splitlines():
        m = re.match(r"FAILED \S+ \((.*)\)\s*$", ln)
        if m:
            msg = m.group(1)
        elif re.match(r"ALL PASS ", ln):
            msg = None
    return msg


def norm(msg):
    return re.sub(r"\d+", "N", msg.splitlines()[0] if msg else "")


def decide(log, state_text, case):
    """-> (exit code, new state text or None to clear, message to print)"""
    msg = failure(log)
    if msg is None or not SETUP.search(msg):
        return 0, None, ""
    cur = norm(msg)
    prev = state_text.split("\t", 1)[0] if state_text else ""
    if prev and prev == cur:
        return 3, cur + "\t" + case, (f"::error::the leg stops: two cases in a row failed with the same setup error ({msg.splitlines()[0]}). "
                                      f"The cases after {case} would only repeat it and cannot tell anything new; fix the cause, the cases were not run.")
    return 0, cur + "\t" + case, ""


def main(argv):
    log_path, state_path, case = argv[1], argv[2], argv[3]
    try:
        log = open(log_path, errors="replace").read()
    except OSError:
        return 0
    state = open(state_path).read().strip() if os.path.exists(state_path) else ""
    rc, new, say = decide(log, state, case)
    if new is None:
        if os.path.exists(state_path):
            os.unlink(state_path)
    else:
        open(state_path, "w").write(new)
    if say:
        print(say, flush=True)
    return rc


if __name__ == "__main__":
    sys.exit(main(sys.argv))
