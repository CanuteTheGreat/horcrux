#!/usr/bin/env python3
"""Self-test of the kernel tooling (no kernel needed): the fragment checker's rules, and that the published-count check refuses a stale number."""
import json, os, subprocess, sys, tempfile
H = os.path.dirname(os.path.abspath(__file__))
def run(*a):
    return subprocess.run([sys.executable, *a], capture_output=True, text=True)
with tempfile.TemporaryDirectory() as d:
    def w(n, t):
        p = os.path.join(d, n); open(p, "w").write(t); return p
    cfg = w("config", "CONFIG_A=y\nCONFIG_B=m\n# CONFIG_C is not set\nCONFIG_S=\"x\"\n")
    ok = w("ok", "CONFIG_A=y\nCONFIG_B=m\nCONFIG_B2=m\n".replace("CONFIG_B2=m\n", "") + "# CONFIG_C is not set\n# CONFIG_ABSENT is not set\nCONFIG_S=\"x\"\n")
    r = run(os.path.join(H, "check-fragment.py"), cfg, ok); assert r.returncode == 0, r.stdout
    assert run(os.path.join(H, "check-fragment.py"), cfg, w("m", "CONFIG_B=y\n")).returncode == 1, "y wanted, m built must fail"
    assert run(os.path.join(H, "check-fragment.py"), cfg, w("my", "CONFIG_A=m\n")).returncode == 0, "m is satisfied by y"
    assert run(os.path.join(H, "check-fragment.py"), cfg, w("ns", "# CONFIG_A is not set\n")).returncode == 1, "not set wanted, y built must fail"
    assert run(os.path.join(H, "check-fragment.py"), cfg, w("miss", "CONFIG_NOPE=y\n")).returncode == 1, "an absent symbol is not y"
    loc = w("loc.json", json.dumps({"builtin": {"code_lines": 10, "files": 2}, "modules": {"code_lines": 3}}))
    good = w("pub.json", json.dumps({"builtin_code_lines": 10, "builtin_files": 2, "module_code_lines": 3}))
    stale = w("stale.json", json.dumps({"builtin_code_lines": 11, "builtin_files": 2, "module_code_lines": 3}))
    assert run(os.path.join(H, "check-published-count.py"), loc, good).returncode == 0
    r = run(os.path.join(H, "check-published-count.py"), loc, stale); assert r.returncode == 1 and "differs" in r.stdout
print("kernel tooling self-test ok")
