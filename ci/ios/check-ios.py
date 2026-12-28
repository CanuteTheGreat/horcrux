#!/usr/bin/env python3
"""Static checks of the iOS app (horcrux-ios), run on Linux in CI (ios-app.yml) and before every push.

- every key code the app sends (KeyMap.swift) is one the node maps (crates/horcrux-vm/src/console/hxc/keymap.rs)
- the app version equals the Horcrux workspace version (Cargo.toml)
- the privacy manifest is a valid plist that declares no tracking and no collected data
- bundle id is the same in project.yml and fastlane/Appfile
- App Store metadata fits Apple's limits (name/subtitle 30, keywords 100, promo 170, description 4000) and the URLs
  are https
- the QA hello fixture's `mobile` block equals the node's MobileSettings defaults (horcrux-common/src/console.rs),
  when the node has them: the app carries no copy of these values, so the tests must use the node's
- the upload lane's switch: off skips with exit 0, on without credentials fails, unknown values fail
- no GitHub Actions workflow anywhere (CI is Forgejo; the GitHub mirror must not run anything on push)
- the Rust core wiring: project.yml includes the generated core.yml, build-core.sh builds the crate the app's
  CoreTransport binds, the workflow builds the core before it generates the project, Generated/ is not committed
"""
import json
import os
import plistlib
import re
import struct
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
IOS = os.path.join(ROOT, "horcrux-ios")
errors = []


def read(*p):
    with open(os.path.join(ROOT, *p), encoding="utf-8") as f:
        return f.read()


def err(msg):
    errors.append(msg)
    print("FAIL:", msg)


# 1. key codes
keymap = set(re.findall(r'"([A-Z][A-Za-z0-9]*)"', read("crates/horcrux-vm/src/console/hxc/keymap.rs")))
swift = read("horcrux-ios/HorcruxConsoleKit/Sources/HorcruxConsoleKit/KeyMap.swift")
codes = set(re.findall(r'"((?:Key|Digit|Numpad|Arrow|Page|(?:Control|Shift|Alt|Meta)(?=Left|Right)|Intl|Bracket|Caps|Num|Scroll|Print|Context)[A-Za-z0-9]*|Enter|Escape|Backspace|Tab|Space|Minus|Equal|Backslash|Semicolon|Quote|Backquote|Comma|Period|Slash|Pause|Insert|Home|End|Delete|F\d+)"', swift))
# generated names: KeyA..KeyZ, Digit0..9, F1..F12, Numpad1..9
codes |= {f"Key{chr(c)}" for c in range(65, 91)} | {f"Digit{i}" for i in range(10)} | {f"F{i}" for i in range(1, 13)}
codes |= {f"Numpad{i}" for i in range(10)}
codes -= {"Key", "Digit", "Numpad"}
unknown = sorted(c for c in codes if c not in keymap)
if unknown:
    err(f"KeyMap.swift sends codes the node does not map: {unknown}")
else:
    print(f"ok: {len(codes)} key codes, all mapped by the node")

# 2. version
ws = subprocess.run([sys.executable, "-I", os.path.join(ROOT, "ci/relkit.py"), "cargo-version"], capture_output=True, text=True, cwd=ROOT).stdout.strip()
ws = re.match(r"(.+)", ws)   # keep the match-object shape below
app = re.search(r"^MARKETING_VERSION\s*=\s*(\S+)", read("horcrux-ios/Config/Version.xcconfig"), re.M)
# MARKETING_VERSION must be X.Y.Z (App Store Connect refuses "0.2.0-dev"): the workspace version in the rules of Apple (ci/relkit.py)
import subprocess
want = subprocess.run([sys.executable, "-I", os.path.join(ROOT, "ci/relkit.py"), "format", "apple", ws.group(1)], capture_output=True, text=True).stdout.strip() if ws else None
if not ws or not app or not want or want != app.group(1):
    err(f"app version {app and app.group(1)} != {want} = Apple form of the workspace version {ws and ws.group(1)} (horcrux-ios/Config/Version.xcconfig)")
else:
    print(f"ok: app version {app.group(1)}")

# 3. privacy manifest
try:
    with open(os.path.join(IOS, "HorcruxConsole/PrivacyInfo.xcprivacy"), "rb") as f:
        pm = plistlib.load(f)
    assert pm["NSPrivacyTracking"] is False, "tracking"
    assert pm["NSPrivacyTrackingDomains"] == [], "tracking domains"
    assert pm["NSPrivacyCollectedDataTypes"] == [], "collected data"
    cats = {a["NSPrivacyAccessedAPIType"] for a in pm["NSPrivacyAccessedAPITypes"]}
    assert {"NSPrivacyAccessedAPICategoryUserDefaults", "NSPrivacyAccessedAPICategorySystemBootTime",
            "NSPrivacyAccessedAPICategoryFileTimestamp"} <= cats, "required-reason API categories (UserDefaults, SystemBootTime, FileTimestamp)"
    assert all(a["NSPrivacyAccessedAPITypeReasons"] for a in pm["NSPrivacyAccessedAPITypes"]), "a category without reason"
    print("ok: privacy manifest")
except Exception as e:  # noqa: BLE001
    err(f"PrivacyInfo.xcprivacy: {e}")

# 4. bundle id
proj = read("horcrux-ios/project.yml")
bid = re.search(r"PRODUCT_BUNDLE_IDENTIFIER: (solutions\.errant\.horcrux\.console)\n", proj)
appfile = read("horcrux-ios/fastlane/Appfile")
if not bid or f'app_identifier("{bid.group(1)}")' not in appfile:
    err("bundle id differs between project.yml and fastlane/Appfile")
else:
    print(f"ok: bundle id {bid.group(1)}")

# 4b. icon: 1024 marketing icon is RGB, no alpha (App Store Connect rejects an alpha channel); the lone-icon catalog
ic = os.path.join(IOS, "HorcruxConsole/Assets.xcassets/AppIcon.appiconset/AppIcon-1024.png")
with open(ic, "rb") as f:
    hdr = f.read(33)
w, h, depth, ctype = struct.unpack(">IIBB", hdr[16:26])
if (w, h) != (1024, 1024) or ctype in (4, 6):
    err(f"AppIcon-1024.png must be 1024x1024 without alpha (is {w}x{h}, PNG color type {ctype})")
else:
    print("ok: 1024 icon, no alpha")
# 4c. export compliance: ITSAppUsesNonExemptEncryption is the owner's attestation (README, "Export compliance");
#     it must not be set by an agent
if "ITSAppUsesNonExemptEncryption" in proj:
    err("project.yml sets ITSAppUsesNonExemptEncryption: the export compliance answer is the owner's (horcrux-ios/README.md)")
# 4d. App Review information
ri = os.path.join(IOS, "fastlane/metadata/review_information")
for f in ("first_name.txt", "last_name.txt", "email_address.txt", "notes.txt"):
    if not open(os.path.join(ri, f), encoding="utf-8").read().strip():
        err(f"review_information/{f} is empty")
for f in ("demo_user.txt", "demo_password.txt", "phone_number.txt"):
    if os.path.exists(os.path.join(ri, f)):
        err(f"review_information/{f} must not be committed (demo credentials come from secrets in CI)")

# 5. store metadata
md = os.path.join(IOS, "fastlane/metadata")
limits = {"name.txt": 30, "subtitle.txt": 30, "keywords.txt": 100, "promotional_text.txt": 170,
          "description.txt": 4000, "release_notes.txt": 4000}
for loc in sorted(os.listdir(md)):
    p = os.path.join(md, loc)
    if not os.path.isdir(p) or loc == "review_information":
        continue
    for f, n in limits.items():
        fp = os.path.join(p, f)
        if not os.path.exists(fp):
            err(f"metadata/{loc}/{f} missing")
            continue
        t = open(fp, encoding="utf-8").read().strip()
        if not t or len(t) > n:
            err(f"metadata/{loc}/{f}: {len(t)} characters (1..{n})")
    for f in ("support_url.txt", "privacy_url.txt", "marketing_url.txt"):
        t = open(os.path.join(p, f), encoding="utf-8").read().strip()
        if not t.startswith("https://"):
            err(f"metadata/{loc}/{f} is not an https URL")
    kw = open(os.path.join(p, "keywords.txt"), encoding="utf-8").read().strip()
    if ", " in kw:
        err("keywords: separate with commas only (spaces count against the 100)")
print("ok: store metadata checked" if not any("metadata" in e for e in errors) else "store metadata has errors")
for f in ("Fastfile", "ExportOptions.plist", "app_rating_config.json", "app-privacy.md"):
    if not os.path.exists(os.path.join(IOS, "fastlane", f)):
        err(f"fastlane/{f} missing")
with open(os.path.join(IOS, "fastlane/ExportOptions.plist"), "rb") as f:
    eo = plistlib.load(f)
if eo.get("method") != "app-store-connect" or eo.get("destination") != "upload":
    err("ExportOptions.plist must be app-store-connect + upload")
json.load(open(os.path.join(IOS, "fastlane/app_rating_config.json")))

# 6. QA hello fixture == node defaults
fx = json.load(open(os.path.join(IOS, "HorcruxConsoleKit/Tests/HorcruxConsoleKitTests/Fixtures/hello-desktop.json")))
console_rs = read("horcrux-common/src/console.rs")
m = re.search(r"impl Default for MobileSettings \{.*?MobileSettings \{(.*?)\n\s*\}\s*\n\s*\}", console_rs, re.S)
if not m:
    print("note: horcrux-common has no MobileSettings yet (mobile web client not merged); fixture check skipped")
else:
    node = {}
    for k, v in re.findall(r"(\w+):\s*([^,\n]+),", m.group(1)):
        v = v.strip()
        if v.startswith("TouchMode::") or v.startswith("AutoSwitch::"):
            node[k] = v.split("::")[1].lower()
        elif v in ("true", "false"):
            node[k] = v == "true"
        else:
            node[k] = int(v.replace("_", ""))
    if node != fx["mobile"]:
        err(f"QA hello fixture mobile block {fx['mobile']} != node defaults {node}")
    else:
        print(f"ok: QA fixture equals the node's {len(node)} mobile defaults")

# 7. upload switch
up = os.path.join(ROOT, "ci/ios/appstore-upload.sh")
base_env = {k: v for k, v in os.environ.items() if k not in ("APPLE_TEAM_ID", "ASC_KEY_ID", "ASC_ISSUER_ID", "ASC_KEY_P8")}
for mode, want in (("off", 0), ("", 0), ("testflight", 1), ("bogus", 1)):
    r = subprocess.run(["bash", up, "/tmp/dd", "/tmp/out"], env=dict(base_env, IOS_UPLOAD=mode), capture_output=True, text=True)
    if r.returncode != want:
        err(f"appstore-upload.sh with IOS_UPLOAD={mode!r}: exit {r.returncode}, want {want}: {r.stdout}{r.stderr}")
    elif want == 0 and "IOS-UPLOAD: skipped" not in r.stdout:
        err("appstore-upload.sh off: no 'skipped' notice")
print("ok: upload switch (off skips, on without credentials fails)")

# 8. no GitHub Actions
gh = os.path.join(ROOT, ".github", "workflows")
if os.path.isdir(gh) and os.listdir(gh):
    err(f".github/workflows must stay empty (CI is Forgejo): {os.listdir(gh)}")

# 9. Rust core wiring
proj = read("horcrux-ios/project.yml")
if not re.search(r"include:\s*\n\s*- path: Generated/core\.yml\s*\n\s*relativePaths: false", proj):
    err("project.yml must include Generated/core.yml with relativePaths: false")
bc = read("ci/ios/build-core.sh")
crate = re.search(r"^CRATE=(\S+)", bc, re.M)
if not crate:
    err("build-core.sh: no CRATE=")
elif not os.path.exists(os.path.join(ROOT, "crates", crate.group(1), "Cargo.toml")):
    print(f"note: crates/{crate.group(1)} is not in this tree yet (the shared core lands with the Android app)")
wf = read(".forgejo/workflows/ios-app.yml")
if not (0 <= wf.find("ci/ios/build-core.sh") < wf.find("xcodegen generate")):
    err("ios-app.yml must build the core (ci/ios/build-core.sh) before xcodegen generate")
if "Generated/" not in read("horcrux-ios/.gitignore"):
    err("horcrux-ios/.gitignore must ignore Generated/")
ct = read("horcrux-ios/HorcruxConsole/CoreTransport.swift")
for shared in ("PadState", "Session", "Node", "ConsoleListener"):
    # these names exist in both HorcruxConsoleKit and the core bindings (or may later): always qualified
    for m in re.finditer(r"(?<![\w.])" + shared + r"\b(?=[(.])", ct):
        err(f"CoreTransport.swift: unqualified {shared} at offset {m.start()} (write HorcruxClientCore.{shared})")
print("ok: Rust core wiring")

# 10. ATS: the node's self-signed certificate under a DNS name needs ATS off (the app pins certificates itself);
# NSAllowsLocalNetworking next to NSAllowsArbitraryLoads makes iOS ignore the latter
ats = re.search(r"NSAppTransportSecurity:\n((?:\s{10}\S.*\n)+)", proj)
if not ats or "NSAllowsArbitraryLoads: true" not in ats.group(1) or "NSAllowsLocalNetworking" in ats.group(1) \
        or "NSAllowsArbitraryLoadsInWebContent" in ats.group(1) or "NSAllowsArbitraryLoadsForMedia" in ats.group(1):
    err("project.yml NSAppTransportSecurity must be exactly NSAllowsArbitraryLoads: true")
if 'plain http is not supported' not in read("horcrux-ios/HorcruxConsoleKit/Sources/HorcruxConsoleKit/NodeAPI.swift"):
    err("NodeAPI.baseURL must refuse plain http (ATS is off)")
print("ok: ATS")

if errors:
    print(f"{len(errors)} problem(s)")
    sys.exit(1)
print("all iOS checks passed")
