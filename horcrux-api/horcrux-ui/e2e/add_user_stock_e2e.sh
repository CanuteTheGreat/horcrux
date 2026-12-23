#!/bin/bash
# Add User on a STOCK install (no ADMIN_PASSWORD, accounts are the host's system users):
# horcrux-api runs as root in a sibling container with a PAM service and one administrator
# account; add_user_stock_e2e.py then drives the real web UI (Chromium) to add users, set a
# password, roles and a second factor, and signs in as each new user.
# Usage: add_user_stock_e2e.sh <horcrux-api binary> <built UI dir> [image] ; needs the Playwright
# venv at $PW_PY (default /tmp/pw/bin/python), like the UI E2E job.
set -euo pipefail
. "$(dirname "${BASH_SOURCE[0]}")/../../tests/sibling-apt.sh"
API=${1:?usage: $0 <horcrux-api> <ui dist dir> [image]}
UI=${2:?usage: $0 <horcrux-api> <ui dist dir> [image]}
IMAGE=${3:-catthehacker/ubuntu:act-26.04}
PW_PY=${PW_PY:-/tmp/pw/bin/python}
ID="hxus${HX_RUN_TAG:-$$}"
NET="$ID-net"
ME=$(hostname)   # this (job) container: it must reach the sibling, and a job runs on a network of its own
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)

cleanup() {
  rc=$?
  if [ $rc -ne 0 ]; then
    echo "::group::horcrux-api log"; docker exec "$ID" tail -80 /tmp/hx/api.log 2>/dev/null || true; echo "::endgroup::"
  fi
  docker rm -f "$ID" >/dev/null 2>&1 || true
  docker network disconnect "$NET" "$ME" >/dev/null 2>&1 || true
  docker network rm "$NET" >/dev/null 2>&1 || true
  exit $rc
}
trap cleanup EXIT

docker network create "$NET" >/dev/null
docker run -d --name "$ID" --network "$NET" --memory 2g "$IMAGE" sleep 3600 >/dev/null
docker network connect "$NET" "$ME"
hx_sibling_apt_prep "$ID"
docker cp "$API" "$ID":/usr/local/bin/horcrux-api
docker cp "$UI" "$ID":/tmp/ui
docker exec "$ID" bash -c '
set -e
(ldconfig -p | grep -q libvirt.so.0) || (for i in 1 2 3 4; do o="-o Acquire::Retries=5 -o Acquire::http::Timeout=20"; timeout 120 apt-get update -qq $o >/dev/null 2>&1 || true; DEBIAN_FRONTEND=noninteractive timeout 300 apt-get install -y -qq $o libvirt0 qemu-utils >/dev/null && exit 0; sleep $((i * 15)); done; exit 1)
# the way an install is set up: one administrator account in horcrux-admin, a PAM service, NO ADMIN_PASSWORD
groupadd -f horcrux-admin
id hxadmin >/dev/null 2>&1 || useradd -m -G horcrux-admin hxadmin
echo "hxadmin:stock-admin-pass-1" | chpasswd
printf "auth required pam_unix.so\naccount required pam_unix.so\n" > /etc/pam.d/horcrux
mkdir -p /tmp/hx/cni/bin /tmp/hx/cni/conf
cd /tmp/hx
HORCRUX_HOST=0.0.0.0 HORCRUX_PORT=8006 HORCRUX_HTTP_REDIRECT_PORT=0 \
HORCRUX_DATA_DIR=/tmp/hx HORCRUX_SSL_DIR=/tmp/hx/ssl HORCRUX_DATABASE_URL=sqlite:///tmp/hx/horcrux.db \
HORCRUX_UI_DIR=/tmp/ui HORCRUX_CNI_BIN_DIR=/tmp/hx/cni/bin HORCRUX_CNI_CONF_DIR=/tmp/hx/cni/conf \
RATE_LIMIT_MAX_REQUESTS=100000 AUTH_RATE_LIMIT_MAX_REQUESTS=100000 RUST_LOG=info \
  nohup horcrux-api > /tmp/hx/api.log 2>&1 &
for i in $(seq 1 60); do curl -skf https://localhost:8006/api/health >/dev/null && exit 0; sleep 1; done
echo "horcrux-api did not come up"; exit 1
'
IP=$(docker inspect -f "{{(index .NetworkSettings.Networks \"$NET\").IPAddress}}" "$ID")
BASE_URL="https://$IP:8006" SIBLING="$ID" ADMIN_USER=hxadmin ADMIN_PASS=stock-admin-pass-1 \
  "$PW_PY" "$HERE/add_user_stock_e2e.py"
