#!/usr/bin/env bash
# Headless smoke run of the macOS desktop client build (macOS only; console-desktop-macos.yml).
#   usage: ci/macos-smoke.sh <dir with horcrux-console-*-macos.dmg> <work dir for logs / snapshot>
# Always: the app from the .dmg runs --version, --self-test (VideoToolbox decode of the built-in H.264 stream),
# --print-defaults (decoder = "auto").
# With a throwaway node (env HXD_NODE=https://host:8006, HXD_VM, HXD_CERT_SHA256, HORCRUX_PASSWORD; optional
# HXD_USER=admin, HXD_TYPE_TEXT): the same headless run as the Windows e2e (hx_console_desktop_win_e2e.py):
#   --headless --exercise-input --type-text --snapshot, asserting >= 10 frames decoded, 0 decode errors, a
#   VideoToolbox decoder, the node took the keystrokes, and the decoded snapshot is not blank.
# Without HXD_NODE that part is skipped with a visible notice (never silently green: the summary says so).
set -euo pipefail
[ "$(uname -s)" = Darwin ] || { echo "macos-smoke.sh runs on macOS only" >&2; exit 1; }
DIST=$(cd "${1:?usage: $0 <dist dir> <work dir>}" && pwd)
mkdir -p "${2:?usage: $0 <dist dir> <work dir>}"; OUT=$(cd "$2" && pwd)
DMG=$(ls "$DIST"/horcrux-console-*-macos.dmg | head -1)
M=$(mktemp -d); APPDIR=$(mktemp -d)
cleanup() { hdiutil detach -quiet "$M" 2>/dev/null || true; rm -rf "$M" "$APPDIR"; }
trap cleanup EXIT
hdiutil attach -quiet -nobrowse -readonly -mountpoint "$M" "$DMG"
cp -R "$M/Horcrux Console.app" "$APPDIR/"
BIN="$APPDIR/Horcrux Console.app/Contents/MacOS/horcrux-console"
lipo -archs "$BIN" | grep -q arm64

"$BIN" --version
"$BIN" --self-test > "$OUT/self-test.log" 2>&1 || { cat "$OUT/self-test.log"; exit 1; }
grep -q 'self-test ok' "$OUT/self-test.log"
"$BIN" --print-defaults > "$OUT/defaults.toml"
grep -q '^decoder = "auto"' "$OUT/defaults.toml"
echo "ok - --version, --self-test (VideoToolbox), --print-defaults"

if [ -z "${HXD_NODE:-}" ]; then
  echo "NOTICE: no throwaway node configured (repo variable MACOS_SMOKE_NODE): headless node run SKIPPED"
  exit 0
fi
: "${HXD_VM:?MACOS_SMOKE_VM is not set}" "${HXD_CERT_SHA256:?MACOS_SMOKE_CERT_SHA256 is not set}" "${HORCRUX_PASSWORD:?MACOS_SMOKE_PASSWORD is not set}"
export HORCRUX_PASSWORD RUST_LOG=info
TYPED=${HXD_TYPE_TEXT:-'root\necho horcrux-console-on-macos\n'}
rc=0
"$BIN" --headless --node "$HXD_NODE" --user "${HXD_USER:-admin}" --vm "$HXD_VM" --cert-sha256 "$HXD_CERT_SHA256" \
  --warmup-secs 4 --trials 12 --exercise-input --type-text "$TYPED" --snapshot "$OUT/macos.ppm" \
  > "$OUT/headless.out" 2> "$OUT/headless.err" || rc=$?
[ $rc -eq 0 ] || { echo "FAIL headless run exit $rc"; tail -30 "$OUT/headless.err"; exit 1; }
grep '^{' "$OUT/headless.out" | tail -1 > "$OUT/report.json"
python3 - "$OUT/report.json" "$OUT/macos.ppm" "$OUT/macos.png" <<'PY'
import json, struct, sys, zlib
rep = json.load(open(sys.argv[1]))
st = (rep.get("node") or {}).get("stats") or {}
fails = []
if (rep.get("frames_decoded") or 0) < 10 or rep.get("decode_errors") != 0:
    fails.append(f"frames {rep.get('frames_decoded')}, decode errors {rep.get('decode_errors')} ({rep.get('last_decode_error')})")
if not str(rep.get("decoder", "")).lower().startswith("videotoolbox"):
    fails.append(f"decoder {rep.get('decoder')} is not VideoToolbox")
if (st.get("keys_in") or 0) < 24:
    fails.append(f"node keys_in {st.get('keys_in')} < 24")
d = open(sys.argv[2], "rb").read()                      # binary PPM (P6)
tok, pos = [], 0
while len(tok) < 4:
    while d[pos:pos + 1].isspace(): pos += 1
    s = pos
    while not d[pos:pos + 1].isspace(): pos += 1
    tok.append(d[s:pos])
pos += 1
w, h = int(tok[1]), int(tok[2]); px = d[pos:pos + w * h * 3]
bg = px[:3]; diff = sum(1 for i in range(0, len(px), 3) if px[i:i + 3] != bg)
if diff / (w * h) <= 0.001:
    fails.append(f"snapshot looks blank ({diff / (w * h):.5f} of the picture differs)")
raw = b"".join(b"\0" + px[y * w * 3:(y + 1) * w * 3] for y in range(h))
ch = lambda t, b: struct.pack(">I", len(b)) + t + b + struct.pack(">I", zlib.crc32(t + b))
open(sys.argv[3], "wb").write(b"\x89PNG\r\n\x1a\n" + ch(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)) + ch(b"IDAT", zlib.compress(raw)) + ch(b"IEND", b""))
print(f"headless: {rep.get('frames_decoded')} frames {w}x{h}, decoder {rep.get('decoder')}, path {rep.get('path')}, keys_in {st.get('keys_in')}")
if fails:
    print("FAIL " + "; ".join(fails)); sys.exit(1)
print("ok - headless node run (frames, decoder, keystrokes, snapshot)")
PY
