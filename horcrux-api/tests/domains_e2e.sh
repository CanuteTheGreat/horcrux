#!/bin/bash
# Occlumency domains end to end with real QEMU (TCG) and real qemu-img in a throwaway privileged
# sibling container: root rebuilt from the template at every start, home kept, template update applies
# at the next start, disposable domain leaves nothing on disk, vault has no NIC, label forgery refused.
# When the container can use ZFS (host kernel module + zfsutils), the same checks run on a file-backed
# zpool with real `zfs clone`; otherwise that part prints a NOTICE and is not claimed.
# Usage: domains_e2e.sh <horcrux-api binary> [image]
set -euo pipefail
. "$(dirname "${BASH_SOURCE[0]}")/sibling-apt.sh"
BIN=${1:?usage: $0 <horcrux-api binary> [image]}
IMAGE=${2:-catthehacker/ubuntu:act-26.04}
NAME="horcrux-dom-e2e-${HX_RUN_TAG:-$$}"
cleanup() { docker exec "$NAME" bash -c 'zpool destroy -f hxe2e 2>/dev/null; true' >/dev/null 2>&1 || true; docker rm -f "$NAME" >/dev/null 2>&1 || true; }
trap cleanup EXIT
docker run -d --name "$NAME" --memory 3g --shm-size 256m --privileged "$IMAGE" sleep 3000 >/dev/null
hx_sibling_apt_prep "$NAME"
docker cp "$BIN" "$NAME":/usr/local/bin/horcrux-api
docker cp "$(dirname "$0")/domains_e2e.py" "$NAME":/tmp/domains_e2e.py
docker exec "$NAME" bash -c 'apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq \
  qemu-system-x86 qemu-utils iproute2 curl python3 libvirt0 acl util-linux >/dev/null'
# ZFS userland is optional: only useful where the host kernel has the module.
docker exec "$NAME" bash -c 'DEBIAN_FRONTEND=noninteractive apt-get install -y -qq zfsutils-linux >/dev/null 2>&1 || true'
docker exec "$NAME" bash -c '
set -euo pipefail
mkdir -p /tmp/iso && cd /tmp/iso
cat > /tmp/iso/start-api.sh <<EOS
HORCRUX_HOST=127.0.0.1 HORCRUX_PORT=8006 HORCRUX_HTTP_REDIRECT_PORT=0 HORCRUX_DATA_DIR=/tmp/iso \\
HORCRUX_DATABASE_URL=sqlite:///tmp/iso/horcrux.db HORCRUX_SSL_DIR=/tmp/iso/ssl \\
HORCRUX_VM_STORAGE=/tmp/iso/vms ADMIN_PASSWORD=admin RUST_LOG=info \\
  nohup horcrux-api >> /tmp/iso/api.log 2>&1 &
echo \$! > /tmp/iso/api.pid
for i in \$(seq 1 60); do curl -skf https://127.0.0.1:8006/api/health >/dev/null && exit 0; sleep 1; done
echo "API did not start"; tail -50 /tmp/iso/api.log; exit 1
EOS
bash /tmp/iso/start-api.sh
python3 /tmp/domains_e2e.py || { echo "---- api.log"; tail -80 /tmp/iso/api.log; for f in /var/run/horcrux-vm-*.qemu.log; do echo "---- $f"; tail -20 "$f"; done; exit 1; }
'
