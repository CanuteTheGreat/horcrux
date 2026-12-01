#!/bin/bash
# A UEFI VM whose variable store has the 4 MiB layout (what Proxmox
# `efidisk0 ... efitype=4m` and every modern distro create: the first 540672
# bytes of a 1 MiB efidisk volume) boots with the matching 4 MiB OVMF code,
# raw or qcow2 store, and a store no installed firmware matches is refused
# at start instead of crashing OVMF with #GP. Real QEMU (TCG) + real OVMF in a
# throwaway sibling container (ovmf_layout_e2e.py).
# Usage: horcrux-api/tests/ovmf_layout_e2e.sh <horcrux-api binary> [image]
set -euo pipefail
. "$(dirname "${BASH_SOURCE[0]}")/sibling-apt.sh"
BIN=${1:?usage: $0 <horcrux-api binary> [image]}
IMAGE=${2:-catthehacker/ubuntu:act-26.04}
NAME="horcrux-ovmf-e2e-${HX_RUN_TAG:-$$}"

cleanup() { docker rm -f "$NAME" >/dev/null 2>&1 || true; }
trap cleanup EXIT

docker run -d --name "$NAME" --memory 3g "$IMAGE" sleep 1800 >/dev/null
hx_sibling_apt_prep "$NAME"
docker cp "$BIN" "$NAME":/usr/local/bin/horcrux-api
docker cp "$(dirname "$0")/ovmf_layout_e2e.py" "$NAME":/tmp/ovmf_layout_e2e.py
docker exec "$NAME" bash -c 'apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq \
  qemu-system-x86 qemu-system-common qemu-utils iproute2 curl python3 libvirt0 ovmf >/dev/null
  ls /usr/share/OVMF/OVMF_CODE_4M.fd /usr/share/OVMF/OVMF_VARS_4M.fd >/dev/null || { echo "4M OVMF not installable here"; exit 1; }'

docker exec "$NAME" bash -c '
set -euo pipefail
mkdir -p /tmp/dev && cd /tmp/dev
cat > /tmp/dev/start-api.sh <<EOS
HORCRUX_HOST=127.0.0.1 HORCRUX_PORT=8006 HORCRUX_DATA_DIR=/tmp/dev \\
HORCRUX_DATABASE_URL=sqlite:///tmp/dev/horcrux.db HORCRUX_SSL_DIR=/tmp/dev/ssl \\
HORCRUX_VM_STORAGE=/tmp/dev/vms ADMIN_PASSWORD=admin RUST_LOG=info \\
  nohup horcrux-api >> /tmp/dev/api.log 2>&1 &
echo \$! > /tmp/dev/api.pid
for i in \$(seq 1 60); do curl -skf https://127.0.0.1:8006/api/health >/dev/null && exit 0; sleep 1; done
echo "API did not start"; tail -50 /tmp/dev/api.log; exit 1
EOS
bash /tmp/dev/start-api.sh
python3 /tmp/ovmf_layout_e2e.py || { echo "---- api.log"; tail -80 /tmp/dev/api.log; exit 1; }
'
