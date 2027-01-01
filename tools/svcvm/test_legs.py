#!/usr/bin/env python3
"""The two host legs of the nested lab (openrc, systemd) run the SAME checks: the script that judges does not branch on the init except for the leg.* checks, the L1 init does not mount
anything when systemd is PID 1, the systemd leg runs the supervisor as the packaged unit and from no other copy of it, and the workflow runs both legs weekly and on a change.
Run: python3 -I tools/svcvm/test_legs.py"""
import os, re, sys

D = os.path.dirname(os.path.abspath(__file__)); R = os.path.join(D, "..", "..")
rd = lambda *p: open(os.path.join(*p)).read()
run, init, mk, ci, fetch = rd(D, "l1-run.py"), rd(D, "l1-init.sh"), rd(D, "make-l1.sh"), rd(D, "ci-run.sh"), rd(R, "tools/netvm/fetch-packaged-image.sh")
wf = rd(R, ".forgejo/workflows/occlumency-svcvm.yml")
bad = []
def need(c, m):
    if not c: bad.append(m)

# parity: every chk( outside the leg / hardening blocks is unconditional on the init (no `if init` before it), the leg.* ones are the only ones under it
body = run.split("chk(\"l1-finished\"", 1)[1].split("# hardening.*", 1)[0]
need("init ==" not in body and "init !=" not in body, "a parity check depends on the init")
need(len(re.findall(r"\bchk\(", body)) >= 60, "the parity block lost checks")
need(run.count('chk("leg.') >= 4, "the leg checks are missing")
need('par = [c for c in checks if not c["name"].startswith(("leg.", "hardening."))]' in run, "parity checks are not counted apart")
need("parity_passed" in run, "result.json does not say how many parity checks passed")
# L1 init: nothing is mounted unless it is PID 1; the supervisor is the unit under systemd
need(re.search(r"if \[ \$\$ = 1 \]; then\n\tmount -t proc", init), "l1-init mounts even when it is not PID 1")
need("systemctl start horcrux-svcvm" in init and "horcrux svcvm run > $LOG/svcvmd.log" in init, "both supervisor starts must exist")
need("BAD=/var/lib/hxlab/bad" in init and "/tmp/bad" not in init, "lab files of the supervisor must not be in /tmp (the unit has PrivateTmp)")
# make-l1: the unit is the package's, installed unedited, next to a lab unit that runs l1-init
need('"$SVC/horcrux-svcvm.service"' in mk and "sed" not in mk.split("horcrux-svcvm.service", 1)[1][:200], "the unit must be installed as the package has it")
need("SVC_DIR" in ci and "FETCH_SVC_UNIT" in fetch, "the unit does not travel from the package to the lab")
# workflow: both legs, weekly, the L1 base is not installed in the job
need("init: [openrc, systemd]" in wf and "cron:" in wf, "the workflow must run both legs and on a schedule")
need("svcvm-l1-base.sh" in wf and "make-l1-base" not in wf, "the L1 base comes from the image store, not from the job")
need("FETCH_INIT=${{ matrix.init }}" in wf, "the packages must come from the lane of the leg")
print("\n".join(bad) or "ok: both legs judge the same checks; the systemd leg runs the packaged unit")
sys.exit(1 if bad else 0)
