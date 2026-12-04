#!/bin/bash
# Horcrux Console for system containers (C6) end to end:
#
#   hx_console_container_e2e.sh <horcrux-api> <ui dist> <guest-tools .deb> [horcrux-console]
#
# Starts the API + UI with a real Incus daemon in a privileged sibling
# (incus_e2e.sh serve), then hx_console_container_e2e.py creates a Debian
# system container through the API, installs the job-built .deb, Xvfb, a
# window manager and terminals in it (the documented "desktop container"
# recipe), and views it through the real UI in headless Chromium (and the
# native desktop client when its binary is given). Results: `ok - ...` /
# `FAIL ...` lines, LATENCY/RESULTS lines, $HXC_OUT/container-e2e.json.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
API_BIN=${1:?horcrux-api binary required}
UI_DIST=${2:?ui dist dir required}
DEB=${3:?guest tools .deb required}
DESK=${4:-}
OUT=${HXC_OUT:-/tmp/hxct-e2e}
mkdir -p "$OUT"

# uinput must never be used in a container: the runner's input devices
# before and after (the kernel's list is not namespaced).
cat /proc/bus/input/devices > "$OUT/input-devices-before.txt" 2>/dev/null || : > "$OUT/input-devices-before.txt"

rc=0
INCUS_E2E_RUST_LOG=${INCUS_E2E_RUST_LOG:-info,horcrux_vm::console=debug,horcrux_api::api::hx_console=debug} bash "$HERE/incus_e2e.sh" serve "$API_BIN" "$UI_DIST" 8011 || rc=$?
if [ $rc -eq 0 ]; then
  SIB=$(cat /tmp/horcrux-incus-e2e.name)
  docker cp "$DEB" "$SIB":/tmp/horcrux-guest-tools.deb
  HXC_BASE=$(cat /tmp/horcrux-incus-e2e.url) HXC_OUT="$OUT" HXCT_SIBLING="$SIB" \
    HXCT_DESKTOP_BIN="$DESK" HXCT_INCUS="bash $HERE/incus_e2e.sh exec" \
    ${PY:-python3} -u "$HERE/hx_console_container_e2e.py" || rc=$?
  docker exec "$SIB" cat /tmp/api.log > "$OUT/api.log" 2>/dev/null || true
  [ $rc -eq 0 ] || { echo "--- node log (console)"; grep -iE "hxc|console|proxy|ice|webrtc|session|guest|agent" "$OUT/api.log" | grep -v "Audit event" | tail -80 | cut -c1-400; docker exec "$SIB" sh -c 'ip -br addr; ss -lunp | head -20' || true; }
fi
bash "$HERE/incus_e2e.sh" stop || true
exit $rc
