#!/usr/bin/env python3
"""Every guest kernel the nested lab boots (the USB VM, the audio VM, the long-lived and the tone domains) skips the timer-interrupt check: on a busy host a
nested kernel can miss it and panic in setup_IO_APIC ("IO-APIC + timer doesn't work"), which killed a long-lived domain before the test began (2 of 32 lab runs)
and read as 'a domain was touched'. And the lab waits for the long-lived domains to be up before it judges anything by them."""
import re, sys
s = open(__file__.replace("test_lab_cmdlines.py", "l1-init.sh")).read()
bad = []
if 'L2K="no_timer_check"' not in s:
    bad.append("L2K is not defined")
for m in re.finditer(r'-append "([^"]*)"', s):
    if "$L2K" not in m.group(1):
        bad.append("qemu -append without $L2K: " + m.group(1))
for m in re.finditer(r'local ua="([^"]*)"; local aa="([^"]*)"', s):
    if "$L2K" not in m.group(1) or "$L2K" not in m.group(2):
        bad.append("cfg() guest lines without $L2K")
if not re.search(r"say domains-booted", s) or "OCCD|domain|finished" not in s:
    bad.append("the long-lived domains are not awaited")
if len(re.findall(r'-append "', s)) < 2:
    bad.append("expected the domain launches in l1-init.sh")
print("\n".join(bad) or "ok: every lab guest skips the timer check; the domains are awaited")
sys.exit(1 if bad else 0)
