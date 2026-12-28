#!/usr/bin/env python3
"""The Apple version fields: Info.plist of the console client (rendered like ci/build-console-pkg.sh does), the iOS MARKETING_VERSION and
the pkgbuild version: plain numbers (CFBundleShortVersionString: up to three integers), for the workspace version and for the chain."""
import os
import plistlib
import re
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
rk = lambda *a: subprocess.run([sys.executable, "-I", ROOT + "/ci/relkit.py", *a], capture_output=True, text=True, check=True).stdout.strip()  # noqa: E731
ok = True
console = subprocess.run(["bash", ROOT + "/ci/console-version.sh"], capture_output=True, text=True, cwd=ROOT).stdout.strip()
tpl = open(ROOT + "/packaging/macos/Info.plist").read()
for ver, build in ((console, "202612281330"), (rk("format", "apple"), "202612281330"), (rk("format", "apple", "0.2.0"), "7")):
    p = plistlib.loads(tpl.replace("@VERSION@", ver).replace("@BUILD@", build).encode())
    short, bundle = p["CFBundleShortVersionString"], p["CFBundleVersion"]
    good = re.fullmatch(r"\d+(\.\d+){0,2}", short) and re.fullmatch(r"\d+(\.\d+){0,2}", bundle)
    print("%-8s CFBundleShortVersionString=%s CFBundleVersion=%s %s" % (ver, short, bundle, "ok" if good else "<-- NOT numeric"))
    ok &= bool(good)
mv = re.search(r"^MARKETING_VERSION\s*=\s*(\S+)", open(ROOT + "/horcrux-ios/Config/Version.xcconfig").read(), re.M).group(1)
print("iOS MARKETING_VERSION", mv, "= Apple form of", rk("cargo-version"), "->", rk("format", "apple"))
ok &= mv == rk("format", "apple") and bool(re.fullmatch(r"\d+\.\d+\.\d+", mv))
sys.exit(0 if ok else 1)
