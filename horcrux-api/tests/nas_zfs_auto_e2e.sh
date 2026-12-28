#!/bin/bash
# NAS snapshot policies and replication tasks on REAL ZFS (file-backed pools, the host's ZFS kernel module):
#  - a policy makes snapshots on its cron schedule and prunes only its own, keeping held and foreign ones;
#  - a replication task copies a dataset into a second pool of the same node, and over ssh into a second node
#    (a second container with its own sshd and network namespace), full first, then incremental;
#  - the pages' data (last run, result, message) is what the API returns; rows survive an API restart.
# Why the pool files are bind-mounted at the same path in both containers: the kernel opens a file vdev in the HOST's
# mount namespace. Pool names are unique to this run (the ZFS module is shared by every container of the host).
# HX_REQUIRE_ZFS=1 (CI) turns "this runner cannot do ZFS" into a failure; without it the test prints a NOTICE and exits 0.
# Usage: nas_zfs_auto_e2e.sh <horcrux-api binary (built with --features nas,nas-zfs)> [image]
set -euo pipefail
. "$(dirname "${BASH_SOURCE[0]}")/sibling-apt.sh"
BIN=${1:?usage: $0 <horcrux-api binary> [image]}
IMAGE=${2:-catthehacker/ubuntu:act-26.04}
NAME="horcrux-nas-auto-${HX_RUN_TAG:-$$}"
NODEB="$NAME-b"
NET="$NAME-net"
TAG=$(printf '%s' "$NAME" | sha256sum | cut -c1-8)
PA="hxa$TAG"; PB="hxb$TAG"; PC="hxc$TAG"
ZP="/var/tmp/$NAME-zp"
cleanup() {
  for p in $PA $PB $PC; do
    docker exec "$NAME" zpool destroy -f "$p" >/dev/null 2>&1 || true
  done
  docker exec "$NAME" bash -c "rm -rf $ZP/*; true" >/dev/null 2>&1 || true
  docker rm -f "$NAME" "$NODEB" >/dev/null 2>&1 || true
  docker network rm "$NET" >/dev/null 2>&1 || true
  docker run --rm -v /var/tmp:/vt "$IMAGE" rmdir "/vt/$NAME-zp" >/dev/null 2>&1 || true
}
trap cleanup EXIT
mkdir -p "$ZP" 2>/dev/null || docker run --rm -v /var/tmp:/vt "$IMAGE" mkdir -p "/vt/$NAME-zp"
docker network create "$NET" >/dev/null
for c in "$NAME" "$NODEB"; do
  docker run -d --name "$c" --network "$NET" --memory 2g --privileged -v "$ZP:$ZP" "$IMAGE" sleep 3000 >/dev/null
done
hx_sibling_apt_prep "$NAME" "$NODEB"
docker exec "$NAME" bash -c 'apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq zfsutils-linux openssh-client curl python3 libvirt0 >/dev/null 2>&1; command -v zfs' >/dev/null \
  || NOZFS=1
docker exec "$NODEB" bash -c 'apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq zfsutils-linux openssh-server >/dev/null 2>&1; command -v zfs' >/dev/null \
  || NOZFS=1
if [ -z "${NOZFS:-}" ]; then
  docker exec "$NAME" bash -c "truncate -s 256M $ZP/a.img $ZP/c.img && zpool create -f $PA $ZP/a.img && zpool create -f $PC $ZP/c.img" >/dev/null 2>&1 || NOZFS=1
  docker exec "$NODEB" bash -c "truncate -s 256M $ZP/b.img && zpool create -f $PB $ZP/b.img" >/dev/null 2>&1 || NOZFS=1
fi
if [ -n "${NOZFS:-}" ]; then
  if [ "${HX_REQUIRE_ZFS:-0}" = 1 ]; then echo "FAIL this runner cannot do ZFS (userland or kernel module)"; exit 1; fi
  echo "NOTICE no ZFS here: the real-pool checks are NOT claimed"; exit 0
fi
# node B: sshd with the key of node A
docker exec "$NAME" bash -c 'mkdir -p /root/.ssh && ssh-keygen -q -t ed25519 -N "" -f /root/.ssh/id_ed25519'
docker exec "$NAME" cat /root/.ssh/id_ed25519.pub | docker exec -i "$NODEB" bash -c 'mkdir -p /root/.ssh /run/sshd && chmod 700 /root/.ssh && cat > /root/.ssh/authorized_keys && chmod 600 /root/.ssh/authorized_keys && ssh-keygen -A >/dev/null && (/usr/sbin/sshd -o PermitRootLogin=prohibit-password)'
docker cp "$BIN" "$NAME":/usr/local/bin/horcrux-api
docker cp "$(dirname "$0")/nas_zfs_auto_e2e.py" "$NAME":/tmp/nas_zfs_auto_e2e.py
docker exec -e PA="$PA" -e PB="$PB" -e PC="$PC" -e NODEB="$NODEB" "$NAME" bash -c '
set -euo pipefail
mkdir -p /tmp/iso && cd /tmp/iso
cat > /tmp/iso/start-api.sh <<EOS2
HORCRUX_HOST=127.0.0.1 HORCRUX_PORT=8006 HORCRUX_HTTP_REDIRECT_PORT=0 HORCRUX_DATA_DIR=/tmp/iso \\
HORCRUX_DATABASE_URL=sqlite:///tmp/iso/horcrux.db HORCRUX_SSL_DIR=/tmp/iso/ssl \\
HORCRUX_VM_STORAGE=/tmp/iso/vms ADMIN_PASSWORD=admin RUST_LOG=info \\
  nohup horcrux-api >> /tmp/iso/api.log 2>&1 &
echo \$! > /tmp/iso/api.pid
for i in \$(seq 1 60); do curl -skf https://127.0.0.1:8006/api/health >/dev/null && exit 0; sleep 1; done
echo "API did not start"; tail -50 /tmp/iso/api.log; exit 1
EOS2
bash /tmp/iso/start-api.sh
python3 /tmp/nas_zfs_auto_e2e.py || { echo "---- api.log"; tail -80 /tmp/iso/api.log; exit 1; }
'
