#!/bin/bash
# iOS Simulator proofs of the Horcrux Console app (runs in the macOS CI VM, label macos-xcode-arm64):
#   ci/ios/run-ui-tests.sh <derivedDataPath> <outdir>
# Needs the shared Rust core built (ci/ios/build-core.sh), the project generated (xcodegen) and the QA node secrets in
# the environment (HXC_QA_NODE, HXC_QA_USER, HXC_QA_PASSWORD; see ci/ios/qa-node.py).
# 1. HorcruxConsoleKit tests on the iPhone simulator (incl. the VideoToolbox H.264 decode round trip)
# 2. the QA node: a real Horcrux node with a running VM (created/started when missing), its certificate fingerprint
# 3. XCUITest in the RELEASE configuration on an iPhone and an iPad simulator: sign in to the real node (trust prompt
#    with the fingerprint), VM list, console through the Rust core with input the node counts, trust kept across a
#    restart; gesture checks against the synthetic node; console links
# 4. App Store screenshots from the Release app against the real node (iPhone 6.9", iPad 13"; light + dark): connect,
#    VM list, console
set -euo pipefail
DD=$1; OUT=$2
mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)
HERE=$(cd "$(dirname "$0")/../.." && pwd)
IOS=$HERE/horcrux-ios
BID=solutions.errant.horcrux.console
CONFIG=${HXC_IOS_CONFIG:-Release}
fail() { echo "IOS PROOF FAIL: $*"; exit 1; }
# macOS has no timeout(1): perl's alarm bounds a simctl call so a wedged CoreSimulator cannot hang the job
bounded() { local secs=$1; shift; /usr/bin/perl -e 'alarm shift; exec @ARGV or exit 127' "$secs" "$@"; }

# Only stock runtimes (iOS-<major>-<minor>); the newest runtime wins, then the wanted model.
pick() { # $1 = regex of device names, in order of preference (python list as JSON) -> "udid|name|runtime"
  xcrun simctl list devices available -j | /usr/bin/python3 -c '
import json, re, sys
prefs = json.loads(sys.argv[1])
def ver(rt): return tuple(int(x) for x in re.findall(r"\d+", rt))
cands = []
for rt, ds in json.load(sys.stdin)["devices"].items():
    if not re.search(r"SimRuntime\.iOS-\d+-\d+$", rt): continue
    for d in ds:
        for rank, p in enumerate(prefs):
            if re.fullmatch(p, d["name"]):
                cands.append((ver(rt), -rank, d["name"], d["udid"], rt)); break
cands.sort()
if cands:
    v, r, n, u, rt = cands[-1]
    print(u + "|" + n + "|" + rt)' "$1"
}

boot() { # udid
  local n
  for n in 1 2 3; do
    bounded 60 xcrun simctl boot "$1" 2>/dev/null || true
    if bounded 900 xcrun simctl bootstatus "$1" -b >/dev/null; then return 0; fi
    echo "simulator $1 not booted after 900 s (try $n/3), retrying"
    bounded 90 xcrun simctl shutdown "$1" 2>/dev/null || true
  done
  fail "simulator $1 never finished booting"
}

[ -f "$IOS/Generated/core.yml" ] || fail "the Rust core is not built (ci/ios/build-core.sh)"
NOCORE=0; SKIP=()
MOBILE_ENV="$OUT/.mobile-qa.env"
if [ -e "$IOS/Generated/.no-core" ]; then
  NOCORE=1; SKIP=(-skip-testing:HorcruxConsoleUITests/HorcruxConsoleUITests/testRealNodeSignInTrustConsoleAndInput)
  SKIP+=(-skip-testing:HorcruxConsoleUITests/HorcruxConsoleUITests/testRealMobileParity)
  echo "NO-CORE smoke run: the real-console test and the console screenshots are skipped"
fi
xcrun simctl list runtimes | grep -i ios || fail "no iOS simulator runtime in this Xcode image"
xcrun simctl list devices available > "$OUT/simulator-devices.txt" 2>&1 || true
IPHONE=$(pick '["iPhone \\d+ Pro Max", "iPhone \\d+ Plus", "iPhone \\d+ Pro", "iPhone \\d+"]')
IPAD=$(pick '["iPad Pro 13-inch.*", "iPad Pro \\(12\\.9-inch\\).*", "iPad Air 13-inch.*", "iPad.*"]')
[ -n "$IPHONE" ] || fail "no iPhone simulator"
[ -n "$IPAD" ] || fail "no iPad simulator"
echo "iPhone: $IPHONE"; echo "iPad: $IPAD"
printf 'iphone|%s\nipad|%s\nxcode|%s\n' "$IPHONE" "$IPAD" "$(xcodebuild -version | tr '\n' ' ')" > "$OUT/devices.txt"
U=${IPHONE%%|*}; UP=${IPAD%%|*}
boot "$U"

# 1. Kit tests on the simulator (VideoToolbox, Security, CryptoKit paths included)
(cd "$IOS/HorcruxConsoleKit" && xcodebuild test -scheme HorcruxConsoleKit -destination "id=$U" \
  -derivedDataPath "$DD/kit" -resultBundlePath "$OUT/kit-tests.xcresult" CODE_SIGNING_ALLOWED=NO) > "$OUT/kit-tests.log" 2>&1 \
  || { tail -80 "$OUT/kit-tests.log"; fail "HorcruxConsoleKit tests"; }
grep -E "Executed [0-9]+ tests|HXC-IOS-DECODE" "$OUT/kit-tests.log" | tail -5
grep -q "HXC-IOS-DECODE frames=60" "$OUT/kit-tests.log" || fail "decoder round trip did not report 60 frames"

# 2. the real node
# The real node is ONE machine that can be off, moved or retired (it was a VM on a lab host at a DHCP address). A lane
# must not turn red because a lab machine is down: when the secrets are unset or the node does not answer on its port,
# the real-node journey, the mobile parity test and the screenshots are SKIPPED with a plain line in the log
# ("IOS-REAL-NODE: skipped, node down"); everything that needs no node (Kit tests, the gesture journey on the synthetic
# node, the Release archive) still runs and still fails the lane when it breaks.
NODE_DOWN=""
for v in HXC_QA_NODE HXC_QA_USER HXC_QA_PASSWORD; do
  [ -n "${!v:-}" ] || NODE_DOWN="$v is not set (repository secret; see ci/ios/qa-node-provision.sh)"
done
if [ -z "$NODE_DOWN" ]; then
  /usr/bin/python3 - <<'PY' || NODE_DOWN="the QA node does not answer on its port"
import os, socket, sys, time, urllib.parse
u = urllib.parse.urlsplit(os.environ["HXC_QA_NODE"].strip())
for i in range(3):
    try:
        socket.create_connection((u.hostname, u.port or 443), timeout=10).close()
        sys.exit(0)
    except OSError as e:
        print(f"probe {i + 1}/3: {e}", flush=True)
        time.sleep(5)
sys.exit(1)
PY
fi
if [ -n "$NODE_DOWN" ]; then
  echo "IOS-REAL-NODE: skipped, node down ($NODE_DOWN)"
  echo "IOS-REAL-NODE: not run: real sign-in/console journey, mobile parity, App Store screenshots"
  SKIP+=(-skip-testing:HorcruxConsoleUITests/HorcruxConsoleUITests/testRealNodeSignInTrustConsoleAndInput)
  SKIP+=(-skip-testing:HorcruxConsoleUITests/HorcruxConsoleUITests/testRealMobileParity)
  HXC_QA_NODE=""; HXC_QA_USER=""; HXC_QA_PASSWORD=""; HXC_QA_MOBILE_IMAGE=""
  HXC_QA_FP=""; HXC_QA_VM=""
fi
# The node is usually reached by a LAN address. Screenshots, UI test logs and artifacts of this public repository show
# the node's name, so the job reaches it under a neutral name (.test is reserved for testing) mapped in /etc/hosts of
# this throwaway VM; the certificate is pinned by fingerprint, so the name does not need to match it.
ALIAS=${HXC_QA_ALIAS:-qa-node.horcrux.test}
eval "$(/usr/bin/python3 - <<'PY'
import ipaddress, os, urllib.parse
u = urllib.parse.urlsplit(os.environ["HXC_QA_NODE"].strip())
try:
    ipaddress.ip_address(u.hostname)
    print(f"QA_ADDR={u.hostname}; QA_PORT={u.port or 443}")
except ValueError:
    print(f"QA_ADDR=; QA_PORT={u.port or 443}")
PY
)"
if [ -z "$NODE_DOWN" ] && [ -n "$QA_ADDR" ]; then
  sudo -n /usr/bin/sed -i '' "/ $ALIAS\$/d" /etc/hosts && printf '%s %s\n' "$QA_ADDR" "$ALIAS" | sudo -n /usr/bin/tee -a /etc/hosts >/dev/null \
    || fail "cannot map $ALIAS in /etc/hosts (needs sudo in the CI VM)"
  export HXC_QA_NODE="https://$ALIAS:$QA_PORT"
fi
unset QA_ADDR
if [ -z "$NODE_DOWN" ]; then
  /usr/bin/python3 "$HERE/ci/ios/qa-node.py" ensure "$OUT/.qa.env" || fail "the QA node is not usable"
  set -a; . "$OUT/.qa.env"; set +a
  rm -f "$OUT/.qa.env"
fi
if [ -n "$NODE_DOWN" ]; then
  [ "${HXC_QA_REQUIRE_MOBILE:-false}" != true ] || fail "mobile parity was required but the QA node is down"
elif [ "$NOCORE" = 0 ] && [ -n "${HXC_QA_MOBILE_IMAGE:-}" ]; then
  export HXC_QA_MOBILE_VM="ios-mobile-$(/usr/bin/uuidgen | tr -d '-' | tr '[:upper:]' '[:lower:]' | cut -c1-12)"
  cleanup_mobile() {
    if [ -f "$MOBILE_ENV" ]; then
      rm -f "$MOBILE_ENV"
      /usr/bin/python3 "$HERE/ci/ios/qa-node.py" cleanup-mobile
    fi
  }
  trap cleanup_mobile EXIT
  /usr/bin/python3 "$HERE/ci/ios/qa-node.py" ensure-mobile "$MOBILE_ENV"
else
  [ "${HXC_QA_REQUIRE_MOBILE:-false}" != true ] || fail "the disposable mobile QA image is unavailable (HXC_QA_MOBILE_IMAGE)"
  SKIP+=(-skip-testing:HorcruxConsoleUITests/HorcruxConsoleUITests/testRealMobileParity)
fi
HELLO=$(/usr/bin/python3 -c 'import json,sys; print(json.dumps(json.load(open(sys.argv[1]))))' \
  "$IOS/HorcruxConsoleKit/Tests/HorcruxConsoleKitTests/Fixtures/hello-desktop.json")

# 3. UI tests, Release build, iPhone + iPad
boot "$UP"
for d in "$U" "$UP"; do xcrun simctl ui "$d" appearance light; done
TEST_RUNNER_HXC_QA_NODE=${HXC_QA_NODE:-} TEST_RUNNER_HXC_QA_FP=${HXC_QA_FP:-} TEST_RUNNER_HXC_QA_USER=${HXC_QA_USER:-} \
TEST_RUNNER_HXC_QA_PASSWORD=${HXC_QA_PASSWORD:-} TEST_RUNNER_HXC_QA_VM=${HXC_QA_VM:-} TEST_RUNNER_HXC_QA_HELLO=$HELLO \
TEST_RUNNER_HXC_QA_MOBILE_VM=${HXC_QA_MOBILE_VM:-} \
  xcodebuild test -project "$IOS/HorcruxConsole.xcodeproj" -scheme HorcruxConsole -configuration "$CONFIG" \
  -destination "id=$U" -destination "id=$UP" -disable-concurrent-destination-testing ${SKIP[@]+"${SKIP[@]}"} \
  -derivedDataPath "$DD" -resultBundlePath "$OUT/ui-tests.xcresult" CODE_SIGN_IDENTITY=- > "$OUT/ui-tests.log" 2>&1 \
  && ui_rc=0 || ui_rc=$?
# the tests' screenshots (XCTAttachment) come out of the result bundle either way
mkdir -p "$OUT/ui-attachments"
xcrun xcresulttool export attachments --path "$OUT/ui-tests.xcresult" --output-path "$OUT/ui-attachments" >/dev/null 2>&1 || true
[ -n "$NODE_DOWN" ] || /usr/bin/python3 "$HERE/ci/ios/qa-node.py" sessions > "$OUT/node-sessions.json" 2>&1 || true
[ "$ui_rc" = 0 ] || { grep -E "error:|failed|XCTAssert|Fail" "$OUT/ui-tests.log" | tail -40; fail "UI tests"; }
grep -E "Executed [0-9]+ tests|Test Case .* (passed|failed)" "$OUT/ui-tests.log" | tail -12
grep -o 'HXC-IOS-REAL .*' "$OUT/ui-tests.log" | tee "$OUT/real-node-stats.txt" || true  # no match is fine here (node down); the counts are checked below
grep -o 'HXC-IOS-UITEST .*' "$OUT/ui-tests.log" | tee "$OUT/ui-stats.txt" || true  # no match is fine here (node down); the counts are checked below
[ "$NOCORE" = 1 ] || [ -n "$NODE_DOWN" ] || [ "$(grep -c . "$OUT/real-node-stats.txt")" -ge 2 ] || fail "the real-node journey did not report on both devices"
if [ -f "$MOBILE_ENV" ]; then
  [ "$(grep -c 'HXC-IOS-MOBILE PASS' "$OUT/ui-tests.log")" -ge 2 ] || fail "mobile parity did not pass on both devices"
fi
[ -n "$NODE_DOWN" ] || [ "$(grep -c . "$OUT/ui-stats.txt")" -ge 2 ] || fail "the gesture journey did not report on both devices"

# 4. App Store screenshots: the Release app, the real node, the real picture
if [ -n "$NODE_DOWN" ]; then
  mkdir -p "$OUT/screenshots"
  echo "IOS-REAL-NODE: skipped, node down: no App Store screenshots in this run"
  bounded 120 xcrun simctl shutdown "$U" || true
  bounded 120 xcrun simctl shutdown "$UP" || true
  exit 0
fi
APP=$(find "$DD/Build/Products" -name HorcruxConsole.app -path "*$CONFIG-iphonesimulator*" -type d | head -1)
[ -n "$APP" ] || fail "HorcruxConsole.app ($CONFIG) not found"
shots() { # udid prefix
  local D=$1 P=$2 mode
  xcrun simctl install "$D" "$APP"
  for mode in light dark; do
    xcrun simctl ui "$D" appearance $mode
    run() { xcrun simctl terminate "$D" "$BID" >/dev/null 2>&1 || true
      xcrun simctl launch "$D" "$BID" -qaNode "$HXC_QA_NODE" -qaUser "$HXC_QA_USER" "$@" >/dev/null; }
    snap() { sleep "$2"; xcrun simctl io "$D" screenshot --type=png "$OUT/screenshots/$P-$mode-$1.png" >/dev/null
      echo "shot $P-$mode-$1 $(/usr/bin/sips -g pixelWidth -g pixelHeight "$OUT/screenshots/$P-$mode-$1.png" | awk '/pixel/ {printf "%s ", $2}')"; }
    run; snap 01-connect 6
    run -qaPassword "$HXC_QA_PASSWORD" -qaAutoConnect YES -qaTrust "$HXC_QA_FP"; snap 02-vms 8
    [ "$NOCORE" = 1 ] || { run -qaPassword "$HXC_QA_PASSWORD" -qaAutoConnect YES -qaTrust "$HXC_QA_FP" -qaOpenVM "$HXC_QA_VM"; snap 03-console 15; }
  done
  xcrun simctl terminate "$D" "$BID" >/dev/null 2>&1 || true
  xcrun simctl ui "$D" appearance light
}
mkdir -p "$OUT/screenshots"
shots "$U" iphone
shots "$UP" ipad
bounded 120 xcrun simctl shutdown "$U" || true
bounded 120 xcrun simctl shutdown "$UP" || true
ls -la "$OUT/screenshots"
