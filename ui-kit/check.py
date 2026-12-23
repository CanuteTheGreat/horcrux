#!/usr/bin/env python3
"""Gate for ui-kit/kit.{js,css}: size budget, syntax (node), token names (no --gold in the kit)."""
import pathlib, re, shutil, subprocess, sys
D = pathlib.Path(__file__).resolve().parent
bad = []
js, css = (D / "kit.js").read_bytes(), (D / "kit.css").read_text()
if len(js) > 48 * 1024: bad.append(f"kit.js {len(js)} B > 48 KB")
if len(css.encode()) > 32 * 1024: bad.append(f"kit.css {len(css.encode())} B > 32 KB")
if re.search(r"--gold", css) : bad.append("kit.css uses --gold*; shared names are --accent*")
for t in ("--accent:", "--accent-ink:", "--accent-soft:", "--accent-text:"):
    if t not in css: bad.append(f"kit.css lacks {t}")
if shutil.which("node"):
    r = subprocess.run(["node", "--check", str(D / "kit.js")], capture_output=True, text=True)
    if r.returncode: bad.append("node --check kit.js: " + r.stderr[:300])
else: print("node missing: syntax check skipped")
if bad: print("ui-kit check: FAIL\n" + "\n".join(bad)); sys.exit(1)
print(f"ui-kit check: OK (kit.js {len(js)} B, kit.css {len(css.encode())} B)")
