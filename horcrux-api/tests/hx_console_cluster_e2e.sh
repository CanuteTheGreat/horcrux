#!/bin/bash
# Horcrux Console in a cluster (phase C4) end to end, for real: three
# Horcrux nodes in throwaway sibling containers (own network namespaces, one
# docker network, a shared docker volume at /shared standing in for shared
# storage, each node with its OWN token secret) running the built
# horcrux-api with real QEMU guests and the D-Bus display, plus a client
# container running the Horcrux desktop client headless and the web client
# in headless Chromium. Every client talks to the cluster's floating address
# only. See hx_console_cluster_e2e.py for the checks.
#
# Usage: horcrux-api/tests/hx_console_cluster_e2e.sh <horcrux-api> <horcrux-console (desktop) binary> [image]
# Env:   HXC_CACHE (ISO cache, default ~/.cache/hxc), HXCC_OUT (evidence dir)
set -euo pipefail
. "$(dirname "${BASH_SOURCE[0]}")/sibling-apt.sh"
BIN=$(readlink -f "${1:?usage: $0 <horcrux-api> <horcrux-console> [image]}")
DESK=$(readlink -f "${2:?usage: $0 <horcrux-api> <horcrux-console> [image]}")
IMAGE=${3:-catthehacker/ubuntu:act-26.04}
HERE=$(cd "$(dirname "$0")" && pwd)
CACHE=${HXC_CACHE:-$HOME/.cache/hxc}
OUT=${HXCC_OUT:-/tmp/hxcc-e2e}
TAG="${HXCC_TAG:-hxcc-${HX_RUN_TAG:-$$}}"
NET="$TAG-net"
VOL="$TAG-shared"
NODES=("$TAG-n1" "$TAG-n2" "$TAG-n3")
CLIENT="$TAG-client"
mkdir -p "$CACHE" "$OUT"
WORK=$(mktemp -d /tmp/hxcc.XXXXXX)

cleanup() {
  if [ "${KEEP:-0}" != 1 ]; then
    for n in "${NODES[@]}" "$CLIENT"; do docker rm -f "$n" >/dev/null 2>&1 || true; done
    docker network rm "$NET" >/dev/null 2>&1 || true
    docker volume rm "$VOL" >/dev/null 2>&1 || true
  fi
  rm -rf "$WORK"
}
trap cleanup EXIT

# Alpine "virt" ISO (~70 MB, boots to a text console): the guest. Version and
# checksum from Alpine's own latest-releases.yaml (overridable mirror).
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

DEV=(--device /dev/net/tun)
if [ -e /dev/kvm ]; then DEV+=(--device /dev/kvm); echo "KVM: yes"; else echo "KVM: no (TCG)"; fi
docker network create "$NET" >/dev/null
docker volume create "$VOL" >/dev/null
i=0
for n in "${NODES[@]}"; do
  i=$((i+1))
  docker run -d --name "$n" --hostname "node$i" --network "$NET" --cap-add NET_ADMIN "${DEV[@]}" \
    --memory 2g -v "$VOL":/shared "$IMAGE" sleep 7200 >/dev/null
  hx_sibling_apt_prep "$n"
done
docker run -d --name "$CLIENT" --hostname client --network "$NET" --memory 2g "$IMAGE" sleep 7200 >/dev/null
hx_sibling_apt_prep "$CLIENT"

declare -a IPS
for k in 1 2 3; do
  ip=$(docker inspect -f "{{(index .NetworkSettings.Networks \"$NET\").IPAddress}}" "${NODES[$((k-1))]}")
  IPS[$k]=$ip
  echo "node$k=$ip"
  export "IP$k=$ip" "N$k=${NODES[$((k-1))]}"
done
SUBNET=$(docker network inspect -f '{{(index .IPAM.Config 0).Subnet}}' "$NET")
# The floating address: a free host address of the test network.
VIP=$(python3 -c "import ipaddress,sys; n=ipaddress.ip_network(sys.argv[1]); print(f'{n[250]}/{n.prefixlen}')" "$SUBNET")
echo "network $SUBNET, floating address $VIP"
export VIP NET CLIENT
NAME=console.hxcc.test

i=0
for n in "${NODES[@]}"; do
  i=$((i+1))
  docker exec "$n" mkdir -p /hx /var/lib/hx/ssl /shared/vms
  docker cp "$BIN" "$n":/usr/local/bin/horcrux-api
  docker cp "$HERE/hx_node.py" "$n":/hx/hx_node.py
  SECRET=$(head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n')
  cat > "$WORK/start-api.sh" <<EOS
#!/bin/bash
# (re)start this node's API with fast HA timings
set -e
if [ -f /var/lib/hx/api.pid ]; then kill \$(cat /var/lib/hx/api.pid) 2>/dev/null || true; sleep 2; fi
HORCRUX_HOST=0.0.0.0 HORCRUX_PORT=8006 HORCRUX_HTTP_REDIRECT_PORT=0 HORCRUX_DATA_DIR=/var/lib/hx \\
HORCRUX_DATABASE_URL=sqlite:///var/lib/hx/horcrux.db HORCRUX_SSL_DIR=/var/lib/hx/ssl \\
HORCRUX_VM_STORAGE=/shared/vms HORCRUX_CONSOLE_SETTINGS=/var/lib/hx/console.json \\
ADMIN_PASSWORD=admin JWT_SECRET=$SECRET \\
RATE_LIMIT_MAX_REQUESTS=100000 AUTH_RATE_LIMIT_MAX_REQUESTS=100000 RUST_LOG=info,horcrux_api::api::hx_cluster=debug \\
HORCRUX_CLUSTER_POLL_SECS=2 HORCRUX_CLUSTER_STALE_SECS=6 HORCRUX_HA_TICK_SECS=2 \\
HORCRUX_HA_SELF_FENCE_SECS=8 HORCRUX_HA_RECOVERY_MARGIN_SECS=4 \\
  nohup horcrux-api >> /var/lib/hx/api.log 2>&1 &
echo \$! > /var/lib/hx/api.pid
rm -f /tmp/hx-token-*
for i in \$(seq 1 60); do curl -skf https://127.0.0.1:8006/api/health >/dev/null && exit 0; sleep 1; done
echo "API did not start"; tail -50 /var/lib/hx/api.log; exit 1
EOS
  docker cp "$WORK/start-api.sh" "$n":/hx/start-api.sh
done
# The ISO library of every node has the guest's ISO at the same path, so the
# guest starts wherever HA or a migration puts it.
for n in "${NODES[@]}"; do
  docker exec "$n" mkdir -p /var/lib/hx/images
  docker cp "$AISO" "$n":/var/lib/hx/images/alpine-virt.iso
done

for n in "${NODES[@]}"; do
  docker exec "$n" bash -c 'apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends \
    qemu-system-x86 qemu-utils qemu-system-modules-opengl ffmpeg ovmf iproute2 nftables curl python3 libvirt0 libpam0g procps >/dev/null' &
done
# The client: the desktop client (system FFmpeg decoder) and Chromium.
docker cp "$DESK" "$CLIENT":/usr/local/bin/horcrux-console
docker cp "$HERE/hx_console_cluster_browser.py" "$CLIENT":/usr/local/bin/hxcc-browser.py
docker exec "$CLIENT" bash -c 'apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends \
  ffmpeg python3-venv iproute2 curl >/dev/null && python3 -m venv /opt/pw && /opt/pw/bin/pip install -q playwright \
  && /opt/pw/bin/playwright install-deps chromium >/dev/null && /opt/pw/bin/playwright install chromium >/dev/null' &
wait
for n in "${NODES[@]}"; do
  docker exec "$n" bash -c 'qemu-system-x86_64 -display help | grep -qx dbus' || { echo "FAIL QEMU in $n has no D-Bus display"; exit 1; }
  docker exec "$n" bash /hx/start-api.sh
done
docker exec "$CLIENT" /opt/pw/bin/python -c 'import playwright' || { echo "FAIL no playwright in the client"; exit 1; }

rc=0
HXCC_OUT="$OUT" HXCC_NAME="$NAME" python3 -u "$HERE/hx_console_cluster_e2e.py" || rc=$?
for n in "${NODES[@]}"; do
  docker exec "$n" cat /var/lib/hx/api.log > "$OUT/$(echo "$n" | sed 's/.*-//')-api.log" 2>/dev/null || true
done
docker exec "$CLIENT" sh -c 'cat /tmp/hxcc-*.err /tmp/hxcc-browser.log 2>/dev/null' > "$OUT/client.log" 2>/dev/null || true
if [ $rc -ne 0 ]; then
  for n in "${NODES[@]}"; do echo "---- $n api.log (console lines)"; docker exec "$n" sh -c 'grep -iE "console|hxc|floating|ha:|HA " /var/lib/hx/api.log | tail -60' || true; done
  echo "---- client"; tail -80 "$OUT/client.log" || true
fi
exit $rc
