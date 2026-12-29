#!/usr/bin/env python3
"""List mutants whose build or test process was killed by the host, not judged by a test.

Usage: mutants-infra-kills.py <mutants.out dir>      exit 0 = none, 3 = killed ones listed

cargo-mutants scores a failed build as "unviable" (left out of the score) and a failed test run as
"caught". A rustc or test binary that the job's memory limit SIGKILLed fails exactly like that, so
the host's kill looked like a verdict (horcrux vm-runtime shard 0, 2026-12-26: rustc killed at up
to 4.4 GiB several times; a killed test binary would have been a false catch, a killed rustc a
mutant silently dropped from the score). The caller reruns the shard when this exits 3, and fails
the job if the kills persist: such a mutant is never scored either way.
"""
import json
import os
import re
import sys

# cargo's own wording for a child killed by a signal, plus the allocator/disk variants of the same fault
# Through RUSTC_WRAPPER=ci/rustc-big-lock.sh (set by install-rust.sh in CI) a killed rustc is "(exit status: 137)", not "(signal: 9)"
# (arm64 proof, backup shard 3/63: horcrux-api lib test OOM-killed at the 6 GiB cap, scored Unviable).
# Only wording that cargo or the kernel/allocator prints for a child that was killed. A bare "SIGKILL" is NOT evidence: horcrux's own code and tests
# log "sending SIGKILL" (qemu.rs stop_vm_within), which made every CaughtMutant of that function look host-killed (run 62983, vm-runtime shard 0).
KILL_RE = re.compile(
    r"process didn't exit successfully[^\n]*\((?:signal: (?:9|6)\b|exit status: (?:137|134)\))"
    r"|memory allocation of \d+ bytes failed|LLVM ERROR: out of memory|^Killed$",
    re.M,
)
# A mutant that makes the code recurse forever (horcrux-vm snapshot.rs build_tree_recursive, `==` -> `!=`, run 66620) ends the test binary with
# SIGABRT (signal 6) after Rust prints this: that is the tests catching the mutant, not the host. Only signal 9 / exit 137 and the allocator
# messages are the host's. The same mutant was listed as a "host kill" on all 3 attempts and failed the shard although memory was fine.
STACK_RE = re.compile(r"has overflowed its stack|fatal runtime error: stack overflow")
# A mutant that makes the code recurse forever (build_tree_recursive `==` -> `!=`, horcrux-vm snapshot.rs:666, run 19634) ends the test binary with
# "thread 'x' has overflowed its stack / fatal runtime error: stack overflow" and SIGABRT (signal 6). That is the mutant crashing the test,
# a verdict (caught), reproducibly on every attempt - not the host. Only the signal 6 case is excused; signal 9 / exit 137 stay host kills.
STACK_OVERFLOW_RE = re.compile(r"has overflowed its stack|fatal runtime error: stack overflow")
CHECKED = ("CaughtMutant", "Unviable", "Timeout")


def killed_status(status):
    """process_status as cargo-mutants writes it: 'Success', {'Failure': n}, {'Signal': n}, 'Timeout'."""
    return isinstance(status, dict) and status.get("Signal") in (6, 9)


def killed_mutants(out_dir):
    f = os.path.join(out_dir, "outcomes.json")
    if not os.path.exists(f) and os.path.exists(os.path.join(out_dir, "mutants.out", "outcomes.json")):
        out_dir = os.path.join(out_dir, "mutants.out")
        f = os.path.join(out_dir, "outcomes.json")
    found = []
    for o in json.load(open(f)).get("outcomes", []):
        sc = o.get("scenario")
        if not (isinstance(sc, dict) and "Mutant" in sc) or o.get("summary") not in CHECKED:
            continue
        text = ""
        if o.get("log_path"):
            try:
                text = open(os.path.join(out_dir, o["log_path"]), errors="replace").read()
            except OSError:
                text = ""
        overflow = bool(STACK_OVERFLOW_RE.search(text))
        why = None
        for ph in o.get("phase_results") or []:
            st = ph.get("process_status")
            if killed_status(st) and not (overflow and st.get("Signal") == 6):
                why = f"{ph.get('phase')} phase ended by signal {st['Signal']}"
        if why is None:
            for m in KILL_RE.finditer(text):
                if overflow and re.search(r"\(signal: 6\b", m.group(0)):
                    continue
                tail = text[m.end() - 60:m.end()].replace("\n", " ")
                why = f"log says {m.group(0)[:50]!r} ... {tail!r}"
        if why and o.get("log_path"):
            try:
                text = open(os.path.join(out_dir, o["log_path"]), errors="replace").read()
            except OSError:
                text = ""
            if STACK_RE.search(text) and "signal: 9" not in text and "exit status: 137" not in text and "out of memory" not in text:
                why = None
                break
        if why:
            m = sc["Mutant"]
            found.append(f"{m.get('name') or m.get('file')} [{o['summary']}]: {why}")
    return found


def main():
    kills = killed_mutants(sys.argv[1])
    for k in kills:
        print(f"HOST KILL, not a verdict: {k}")
    return 3 if kills else 0


if __name__ == "__main__":
    sys.exit(main())
