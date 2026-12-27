#!/usr/bin/env python3
"""check-fragment.py CONFIG FRAGMENT [FRAGMENT...]: every line of every fragment must hold in the built CONFIG.
Same syntax and same rule as crates/horcrux-convert (kernel.config check): `CONFIG_X=y|m|value` or `# CONFIG_X is not set`;
"m" is satisfied by "y"; "is not set" is satisfied by an absent symbol (a parent option that is off removes its children from .config).
Exit 1 and a list when a line did not take effect (this is what tells us the fragment is wrong, not the build)."""
import re, sys

def load(path):
    have = {}
    for ln in open(path, errors="replace"):
        ln = ln.rstrip("\n")
        m = re.match(r"^(CONFIG_\w+)=(.*)$", ln)
        if m:
            have[m.group(1)] = m.group(2).strip('"')
            continue
        m = re.match(r"^# (CONFIG_\w+) is not set$", ln)
        if m:
            have[m.group(1)] = None
    return have

def wanted(path):
    out = []
    for ln in open(path):
        ln = ln.strip()
        m = re.match(r"^(CONFIG_\w+)=(.*)$", ln)
        if m:
            out.append((m.group(1), m.group(2).strip('"')))
            continue
        m = re.match(r"^# (CONFIG_\w+) is not set$", ln)
        if m:
            out.append((m.group(1), None))
    return out

def main():
    have = load(sys.argv[1])
    bad, n = [], 0
    for frag in sys.argv[2:]:
        for sym, want in wanted(frag):
            n += 1
            got = have.get(sym)
            ok = (got is None) if want is None else (got == want or (want == "m" and got == "y"))
            if not ok:
                bad.append(f"{frag.rsplit('/',1)[-1]}: {sym} wanted {'not set' if want is None else want}, built config has {'not set/absent' if got is None else got}")
    print(f"check-fragment: {n} options checked, {len(bad)} did not take effect")
    for b in bad:
        print("  UNMET " + b)
    sys.exit(1 if bad else 0)

main()
