#!/usr/bin/env bash
# Run the real Sandbox e2e in a capped throwaway sibling container.
# Usage: sandbox_e2e.sh HORCRUX_API HORCRUX_GUEST_TOOLS.deb [runner image]
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
. "$here/sibling-apt.sh"
bin=${1:?provide the horcrux-api binary}
tools=${2:?provide the Horcrux guest tools .deb}
image=${3:-catthehacker/ubuntu:act-26.04}
name="horcrux-sandbox-e2e-${HX_RUN_TAG:-$$}"
trap 'docker rm -f "$name" >/dev/null 2>&1 || true' EXIT

devices=()
if [ -e /dev/kvm ]; then
  devices+=(--device /dev/kvm)
fi
docker run -d --name "$name" --privileged "${devices[@]}" --memory "${HX_SANDBOX_TEST_MEMORY:-7g}"   --sysctl net.ipv4.ip_forward=1 "$image" sleep 7200 >/dev/null
hx_sibling_apt_prep "$name"
bash "$root/ci/sysctl-guard.sh" harden "$name"

docker exec "$name" mkdir -p /hx
docker cp "$bin" "$name":/hx/horcrux-api
docker cp "$tools" "$name":/hx/guest-tools.deb
docker cp "$root/tools/sandbox/build-debian-xfce.sh" "$name":/hx/build-debian-xfce.sh
docker cp "$here/sandbox_e2e.py" "$name":/hx/sandbox_e2e.py
docker cp "$here/hx_qga.py" "$name":/hx/hx_qga.py

ui=()
if [ -n "${HX_SANDBOX_UI_DIR:-}" ]; then
  docker cp "$HX_SANDBOX_UI_DIR" "$name":/hx/ui
  ui=(-e HORCRUX_UI_DIR=/hx/ui)
fi
docker exec "${ui[@]}" "$name" bash -ec '
  apt-get update -qq
  export DEBIAN_FRONTEND=noninteractive
  apt-get install -y --no-install-recommends     linux-image-virtual libguestfs-tools qemu-system-x86 qemu-system-modules-opengl     qemu-utils libvirt0 ffmpeg iproute2 nftables python3-venv curl >/hx/apt.log 2>&1 ||
    { tail -100 /hx/apt.log; exit 1; }
  python3 -m venv /hx/browser
  /hx/browser/bin/pip install -q playwright
  /hx/browser/bin/playwright install --with-deps chromium >/hx/browser.log 2>&1 ||
    { tail -100 /hx/browser.log; exit 1; }
  LIBGUESTFS_BACKEND=direct bash /hx/build-debian-xfce.sh /hx/guest-tools.deb /hx/golden.qcow2
  /hx/browser/bin/python -u /hx/sandbox_e2e.py /hx/horcrux-api /hx/golden.qcow2
'
