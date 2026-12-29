#!/bin/bash
# GUI kiosk smoke (Horcrux nightly 67544): builds the graphical installer's package stack the way the image gets it (binary packages from the
# official and the CTG binhost, the local cage ebuild, the image's USE) in a container and starts the installer under cage on a headless
# wlroots backend. Red when cage does not resolve its symbols or the installer does not reach its first page. No image build, no VM, ~10 min.
# usage: ci/gui-kiosk-smoke.sh [x86_64|aarch64]   (amd64 stage3 = x86_64; the image's init system is systemd for the smoke: the stack is the same)
set -euo pipefail
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd); ROOT=$(cd "$HERE/.." && pwd)
ARCH=${1:-x86_64}; case "$ARCH" in x86_64) TAG=amd64-systemd;; aarch64) TAG=arm64-systemd;; *) echo "arch?"; exit 2;; esac
IMG="hx-gui-smoke:${HX_RUN_TAG:-$$}"
cleanup() { docker rmi -f "$IMG" >/dev/null 2>&1 || true; }
trap cleanup EXIT
cd "$ROOT/build/live-iso"
docker build -f common/gui-smoke/Dockerfile --build-arg STAGE3_TAG="$TAG" --build-arg ARCH="$ARCH" --build-arg INIT=systemd \
	--build-arg TREE_DATE="$(date -u +%F)" -t "$IMG" . 2>&1 | tail -n 60
docker run --rm --cap-drop ALL --security-opt no-new-privileges --memory 3g --cpus 2 "$IMG"
