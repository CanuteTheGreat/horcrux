#!/bin/bash
# Runs ON the rw-man node host (rw-man-02: KVM, docker). The Horcrux test node of the phone lane:
# a throwaway container (QEMU guests inside, /dev/kvm) from a horcrux-api binary the lane built here.
# Nothing listens outside the host's loopback: the lane reaches it through an ssh tunnel from the lane host.
#   node-host.sh up BUNDLE_DIR      start (BUNDLE_DIR holds horcrux-api and images/{alpine-virt.iso,debian-test.qcow2,horcrux-guest-tools.iso})
#   node-host.sh ip                 the container's own address (the node's ICE candidate)
#   node-host.sh down               remove the container and its data
set -euo pipefail
NAME=${HXPL_NODE_NAME:-hxphone-node}
PORT=${HXPL_NODE_PORT:-18006}
IMG=hxphone-node:1
case "${1:-}" in
up)
  B=$(readlink -f "${2:?bundle dir}")
  [ -x "$B/horcrux-api" ] || { echo "no $B/horcrux-api" >&2; exit 2; }
  docker rm -f "$NAME" >/dev/null 2>&1 || true
  if ! docker image inspect "$IMG" >/dev/null 2>&1; then
    d=$(mktemp -d)
    cat > "$d/Dockerfile" <<'D'
FROM catthehacker/ubuntu:act-26.04
RUN apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends \
    qemu-system-x86 qemu-utils qemu-system-modules-opengl ffmpeg libvirt0 libpam0g curl ca-certificates iproute2 python3 \
 && rm -rf /var/lib/apt/lists/*
D
    docker build -q -t "$IMG" "$d" >/dev/null
    rm -rf "$d"
  fi
  # a fresh data dir per run: images are mounted read-only and copied in by the node itself
  docker run -d --name "$NAME" --memory="${HXPL_NODE_MEM:-7g}" --cpus="${HXPL_NODE_CPUS:-4}" --device /dev/kvm \
    -p "127.0.0.1:$PORT:8006" -v "$B/horcrux-api:/usr/local/bin/horcrux-api:ro" -v "$B/images:/imgs:ro" \
    -e HORCRUX_HOST=0.0.0.0 -e HORCRUX_PORT=8006 -e HORCRUX_DATA_DIR=/data \
    -e HORCRUX_DATABASE_URL=sqlite:///data/horcrux.db -e HORCRUX_SSL_DIR=/data/ssl -e HORCRUX_VM_STORAGE=/data/vms \
    -e HORCRUX_CONSOLE_SETTINGS=/data/console.json -e ADMIN_PASSWORD="${HXPL_ADMIN_PASSWORD:?}" \
    -e RATE_LIMIT_MAX_REQUESTS=100000 -e AUTH_RATE_LIMIT_MAX_REQUESTS=1000 \
    -e RUST_LOG="${HXPL_RUST_LOG:-info,horcrux_vm::console=debug}" \
    "$IMG" bash -c 'mkdir -p /data/images /data/guest-tools && cp /imgs/alpine-virt.iso /data/images/ && \
      cp /imgs/horcrux-guest-tools.iso /data/guest-tools/ && qemu-img create -q -f qcow2 -b /imgs/debian-test.qcow2 -F qcow2 /data/images/debian-test.qcow2 && \
      exec horcrux-api >> /data/api.log 2>&1' >/dev/null
  for i in $(seq 1 120); do
    curl -skf "https://127.0.0.1:$PORT/api/health" >/dev/null && { echo "node up"; exit 0; }
    sleep 1
  done
  docker logs --tail 30 "$NAME" >&2 || true
  echo "node did not answer" >&2; exit 1 ;;
ip)
  docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$NAME" ;;
down)
  docker exec "$NAME" sh -c 'cat /data/api.log' > "${HXPL_API_LOG:-/dev/null}" 2>/dev/null || true
  docker rm -fv "$NAME" >/dev/null 2>&1 || true
  echo "node removed" ;;
*) echo "usage: $0 up BUNDLE | ip | down" >&2; exit 64 ;;
esac
