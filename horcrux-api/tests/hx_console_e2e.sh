#!/bin/bash
# Horcrux Console (phase C1) end to end: real QEMU guests with the D-Bus
# display, viewed through the node's WebRTC client in headless Chromium
# (hx_console_e2e.py). Single standalone node; KVM when /dev/kvm is usable.
#
# Usage: horcrux-api/tests/hx_console_e2e.sh <horcrux-api binary> [ui dist dir]
# Env:   HXC_CACHE (ISO cache, default ~/.cache/hxc), HXC_WIN_ISO (optional
#        Windows ISO: also view Windows Setup), HXC_OUT (screenshots/results),
#        HXC_PW_PY (python with playwright; installed into /tmp/hxc-pw if unset)
#        HXC_AUDIO_ONLY=1 (only the Alpine audio checks), HXC_DESKTOP_BIN (desktop audio e2e)
set -euo pipefail
BIN=$(readlink -f "${1:?usage: $0 <horcrux-api binary> [ui dist dir]}")
UI=${2:-}
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
CACHE=${HXC_CACHE:-$HOME/.cache/hxc}
OUT=${HXC_OUT:-/tmp/hxc-e2e}
DATA=$(mktemp -d /tmp/hxc-data.XXXXXX)
SUDO=""; [ "$(id -u)" = 0 ] || SUDO=sudo
mkdir -p "$CACHE" "$OUT"

need=()
command -v qemu-system-x86_64 >/dev/null || need+=(qemu-system-x86 qemu-utils)
command -v ffmpeg >/dev/null || need+=(ffmpeg)
command -v curl >/dev/null || need+=(curl)
# a binary built elsewhere (dc2-rust) links libvirt/libpam
ldd "$BIN" 2>/dev/null | grep -q 'libvirt.so.* not found' && need+=(libvirt0)
if command -v qemu-system-x86_64 >/dev/null && ! qemu-system-x86_64 -display help | grep -qx dbus; then
  need+=(qemu-system-modules-opengl)
elif ! command -v qemu-system-x86_64 >/dev/null; then
  need+=(qemu-system-modules-opengl)
fi
if [ ${#need[@]} -gt 0 ]; then
  for i in 1 2 3; do
    $SUDO apt-get update -qq >/dev/null 2>&1 || true
    apt-cache policy ffmpeg | grep -q 'Candidate: [0-9]' && break
    sleep 10
  done
  $SUDO env DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends "${need[@]}" python3-venv >/dev/null
fi
qemu-system-x86_64 -display help | grep -qx dbus || { echo "FAIL QEMU has no D-Bus display module"; exit 1; }
echo "ok - QEMU $(qemu-system-x86_64 --version | head -1) with the D-Bus display"

PY=${HXC_PW_PY:-}
# HXC_DRIVER: the Python driver (hx_console_e2e.py; hx_console_mobile_e2e.py
# for phones and tablets, which also needs webkit in HXC_PW_BROWSERS)
DRIVER=${HXC_DRIVER:-hx_console_e2e.py}
BROWSERS=${HXC_PW_BROWSERS:-chromium}
if [ -z "$PY" ]; then
  if [ ! -x /tmp/hxc-pw/bin/python ]; then
    python3 -m venv /tmp/hxc-pw
    /tmp/hxc-pw/bin/pip install -q playwright
  fi
  # shellcheck disable=SC2086
  $SUDO /tmp/hxc-pw/bin/playwright install-deps $BROWSERS >/dev/null
  # shellcheck disable=SC2086
  /tmp/hxc-pw/bin/playwright install $BROWSERS >/dev/null
  PY=/tmp/hxc-pw/bin/python
fi

# Tiny Core Linux: a ~25 MB ISO that boots to an X desktop (test fixture,
# downloaded at test time; GPL, not shipped).
mkdir -p "$DATA/images"
if [ "${HXC_AUDIO_ONLY:-0}" != 1 ]; then
  ISO="$CACHE/TinyCore-current.iso"
  if [ ! -s "$ISO" ]; then
    for v in 17.x 16.x 15.x; do
      if curl -fsSL --retry 3 -o "$ISO.part" "http://tinycorelinux.net/$v/x86/release/TinyCore-current.iso"; then
        mv "$ISO.part" "$ISO"; break
      fi
    done
  fi
  [ -s "$ISO" ] || { echo "FAIL cannot download the Tiny Core ISO"; exit 1; }
  cp "$ISO" "$DATA/images/tinycore.iso"
fi
# Alpine "virt" ISO (~70 MB, root console without a password): the in-OS
# keyboard, pointer and click checks read /dev/input/mice in the guest.
# Tiny Core's X server ignores QEMU's pointer devices, so it only serves the
# pre-OS (boot loader) check. Version and checksum come from Alpine's own
# latest-releases.yaml (overridable: HXC_ALPINE_MIRROR).
AMIRROR=${HXC_ALPINE_MIRROR:-https://dl-cdn.alpinelinux.org/alpine/latest-stable/releases/x86_64}
AISO="$CACHE/alpine-virt.iso"
if [ ! -s "$AISO" ]; then
  meta=$(curl -fsSL --retry 3 "$AMIRROR/latest-releases.yaml")
  afile=$(printf '%s\n' "$meta" | awk '/flavor: alpine-virt/{f=1} f&&/file:/{print $2; exit}')
  asum=$(printf '%s\n' "$meta" | awk '/flavor: alpine-virt/{f=1} f&&/sha256:/{print $2; exit}')
  curl -fsSL --retry 3 -o "$AISO.part" "$AMIRROR/$afile"
  echo "$asum  $AISO.part" | sha256sum -c --quiet || { echo "FAIL Alpine ISO checksum"; exit 1; }
  mv "$AISO.part" "$AISO"
fi
cp "$AISO" "$DATA/images/alpine-virt.iso"

# Enable the native Xvfb checks when a desktop app was built. The same Alpine
# guest drives the virtio-gpu cursor plane from a small static test program.
if [ -n "${HXC_DESKTOP_BIN:-}" ] && [ "${HXC_AUDIO_ONLY:-0}" != 1 ]; then
  cc -Wall -Wextra -Werror -static -I/usr/include/libdrm \
    "$HERE/hx_console_cursor_guest.c" -o "$DATA/hxcursor"
  xorriso -indev "$AISO" -outdev "$DATA/images/alpine-cursor.iso" \
    -boot_image any replay -map "$DATA/hxcursor" /hxcursor >/dev/null 2>&1
  export HXC_CURSOR_ISO="$DATA/images/alpine-cursor.iso"
fi

# Guest-originated audio: the same Alpine ISO with alsa-utils and its
# dependencies added under /hxapk (the test VMs have no NIC), for the
# branch the ISO itself names. Off with HXC_AUDIO=0.
if [ "${HXC_AUDIO:-1}" = 1 ]; then
  command -v xorriso >/dev/null || $SUDO env DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends xorriso >/dev/null
  vol=$(xorriso -indev "$AISO" -pvd_info 2>/dev/null | awk -F': *' '/^Volume Id/{print $2}')
  branch=v$(printf '%s\n' "$vol" | grep -oE '[0-9]+\.[0-9]+' | head -1)
  AAUDIO="$CACHE/alpine-virt-audio-${branch}-$(sha256sum "$HERE/hx_console_audio_play.sh" | cut -c1-8).iso"
  if [ ! -s "$AAUDIO" ]; then
    rm -rf "$DATA/hxapk"
    python3 "$HERE/alpine_apks.py" "${HXC_ALPINE_PKG_MIRROR:-https://dl-cdn.alpinelinux.org/alpine}" "$branch" \
      "$DATA/hxapk" alsa-utils >/dev/null
    cp "$HERE/hx_console_audio_play.sh" "$DATA/hxapk/play.sh"
    xorriso -indev "$AISO" -outdev "$AAUDIO.part" -boot_image any replay -map "$DATA/hxapk" /hxapk >/dev/null 2>&1
    mv "$AAUDIO.part" "$AAUDIO"
  fi
  cp "$AAUDIO" "$DATA/images/alpine-virt-audio.iso"
  export HXC_AUDIO_ISO="$DATA/images/alpine-virt-audio.iso"
  echo "ok - Alpine ISO with alsa-utils for the guest-audio check ($vol, $branch)"
fi

cleanup() {
  [ -f "$DATA/api.pid" ] && kill "$(cat "$DATA/api.pid")" 2>/dev/null || true
  pkill -f "[q]emu-system-x86_64.*$DATA" 2>/dev/null || true
  sleep 1
  rm -rf "$DATA"
}
trap cleanup EXIT

ui_env=()
[ -n "$UI" ] && ui_env=(HORCRUX_UI_DIR="$(readlink -f "$UI")")
env HORCRUX_HOST=127.0.0.1 HORCRUX_PORT=8006 HORCRUX_HTTP_REDIRECT_PORT=0 HORCRUX_DATA_DIR="$DATA" \
  HORCRUX_DATABASE_URL="sqlite://$DATA/horcrux.db" HORCRUX_SSL_DIR="$DATA/ssl" \
  HORCRUX_VM_STORAGE="$DATA/vms" HORCRUX_CONSOLE_SETTINGS="$DATA/console.json" \
  ADMIN_PASSWORD=admin RATE_LIMIT_MAX_REQUESTS=100000 AUTH_RATE_LIMIT_MAX_REQUESTS=1000 \
  RUST_LOG="${HXC_RUST_LOG:-info,horcrux_vm::console=debug}" "${ui_env[@]}" \
  nohup "$BIN" >> "$DATA/api.log" 2>&1 &
echo $! > "$DATA/api.pid"
for i in $(seq 1 90); do curl -skf https://127.0.0.1:8006/api/health >/dev/null && break; sleep 1; done
curl -skf https://127.0.0.1:8006/api/health >/dev/null || { echo "FAIL API did not start"; tail -50 "$DATA/api.log"; exit 1; }

# the Windows ISO goes into the ISO library too (hard link when possible)
if [ -n "${HXC_WIN_ISO:-}" ] && [ -s "$HXC_WIN_ISO" ]; then
  ln "$HXC_WIN_ISO" "$DATA/images/windows.iso" 2>/dev/null || cp "$HXC_WIN_ISO" "$DATA/images/windows.iso"
  export HXC_WIN_ISO="$DATA/images/windows.iso"
fi

rc=0
HXC_LINUX_ISO="$DATA/images/tinycore.iso" HXC_ALPINE_ISO="$DATA/images/alpine-virt.iso" HXC_OUT="$OUT" HXC_UI=$([ -n "$UI" ] && echo 1 || echo 0) \
  "$PY" -u "$HERE/$DRIVER" || rc=$?
if [ $rc -ne 0 ]; then
  echo "---- api.log (tail)"; tail -120 "$DATA/api.log"
fi
cp "$DATA/api.log" "$OUT/api.log" 2>/dev/null || true
exit $rc
