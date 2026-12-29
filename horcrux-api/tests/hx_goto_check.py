#!/usr/bin/env python3
"""The Page.goto retry block (net::ERR_NETWORK_CHANGED, run 66984) is copied into every test that starts a VM before its
first page, because the tests are docker-cp'd one file at a time. This checks all copies are identical and works.
Run: python3 horcrux-api/tests/hx_goto_check.py"""
import glob, os, re, sys, time
HERE = os.path.dirname(os.path.abspath(__file__))
rx = re.compile(r"# --- hx_goto begin.*?# --- hx_goto end ---\n", re.S)
blocks = {}
for f in sorted(glob.glob(os.path.join(HERE, "*.py"))):
    m = rx.search(open(f).read())
    if m:
        blocks[os.path.basename(f)] = m.group(0)
assert len(set(blocks.values())) == 1 and len(blocks) >= 9, f"copies differ or are missing: {sorted(blocks)}"
block = next(iter(blocks.values()))
# behaviour, against a fake Page
import types
pw = types.ModuleType("playwright"); sa = types.ModuleType("playwright.sync_api")
calls = []
class Page:
    def goto(self, url, **kw):
        calls.append(url)
        if Page.mode == "flaky" and len(calls) < 3: raise RuntimeError("Page.goto: net::ERR_NETWORK_CHANGED at " + url)
        if Page.mode == "other": raise RuntimeError("Page.goto: net::ERR_CONNECTION_REFUSED")
        if Page.mode == "always": raise RuntimeError("Page.goto: net::ERR_NETWORK_CHANGED")
        return "ok"
sa.Page = Page; sys.modules.update({"playwright": pw, "playwright.sync_api": sa})
time.sleep = lambda s: None
exec(block, {"time": time})
for mode, want_calls, ok in (("flaky", 3, True), ("other", 1, False), ("always", 4, False)):
    Page.mode = mode; calls.clear()
    try:
        r = Page().goto("u"); good = r == "ok"
    except RuntimeError:
        good = False
    assert good == ok and len(calls) == want_calls, (mode, calls)
print(f"hx_goto_check: {len(blocks)} identical copies, behaviour ok")
