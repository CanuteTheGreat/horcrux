#!/usr/bin/env python3
"""Run the repo's hx_console_android_e2e.py UNCHANGED on the real phone, with two differences of this Samsung
(neither is an app bug) smoothed over in memory:
  1. uiautomator reports a button's text the way it is drawn: the all-caps "SIGN OUT" where the emulator says
     "Sign out". A predicate that does not match is tried again with the capitalised text.
  2. uiautomator reports [0,0][0,0] for the print notice's buttons (they sit in a HorizontalScrollView). Their
     centres are worked out from the filled Print button, found by its colour on the screenshot.
usage: e2e_shim.py PATH_TO_e2e.py"""
import os
import subprocess
import sys

path = sys.argv[1]
src = open(path).read()

HELPERS = '''
import subprocess as _sp, os as _os

def _ci(pred):
    def p(n):
        if pred(n):
            return True
        t = n.get("text") or ""
        if t.isupper() and t != t.capitalize():
            return bool(pred(dict(n, text=t.capitalize())))
        return False
    return p

# row offsets (px, native 1440 wide screen) of the notice's buttons left of the filled Print button
_PRINT_ROW = {"print_print": 0, "print_open": -249, "print_save": -472, "print_dismiss": -716}

def _print_anchor():
    raw = _sp.run(["adb", "-s", _os.environ["ANDROID_SERIAL"], "exec-out", "screencap"], capture_output=True, timeout=60).stdout
    if len(raw) < 16:
        return None
    w, h = int.from_bytes(raw[0:4], "little"), int.from_bytes(raw[4:8], "little")
    px = raw[len(raw) - w * h * 4:]
    xs = ys = n = 0
    for y in range(h * 6 // 10, h, 4):
        for x in range(0, w, 4):
            i = (y * w + x) * 4
            r, g, b = px[i], px[i + 1], px[i + 2]
            if abs(r - 154) <= 14 and abs(g - 107) <= 14 and abs(b - 18) <= 16:
                xs += x; ys += y; n += 1
    return (xs // n, ys // n) if 150 < n < 5000 else None

def _fix_nodes(nodes):
    anchor = None
    for n in nodes:
        rid = (n.get("resource-id") or "").split("/")[-1]
        if rid in _PRINT_ROW and n.get("bounds") == "[0,0][0,0]":
            anchor = anchor or _print_anchor()
            if anchor:
                n["cx"], n["cy"] = anchor[0] + _PRINT_ROW[rid], anchor[1]
    return nodes
'''
a = "def ui_find(pred, timeout=40):\n"
b = "    return nodes\n\n\ndef ui_find"
assert src.count(a) == 1 and src.count(b) == 1, "the e2e changed shape: update e2e_shim.py"
src = src.replace(a, a + "    pred = _ci(pred)\n", 1).replace(b, "    return _fix_nodes(nodes)\n\n\ndef ui_find", 1)
# helpers go first (after a possible shebang/docstring they are harmless at the top)
src = HELPERS + "\n" + src
sys.argv = [path] + sys.argv[2:]
sys.path.insert(0, os.path.dirname(os.path.abspath(path)))
exec(compile(src, path, "exec"), {"__name__": "__main__", "__file__": path})
