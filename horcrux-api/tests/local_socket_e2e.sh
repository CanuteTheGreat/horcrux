#!/bin/bash
# The `horcrux` CLI as root over the local admin socket against a real
# horcrux-api, with a real CirrOS VM under QEMU: list, start, exec (dead
# agent and answering agent), shutdown with a guest agent that does not
# answer, start, restart, stop, plus one command of every other CLI command
# group. See local_socket_e2e.py for what is checked. API and CLI run as root
# in a throwaway privileged sibling container (KVM when the runner has it);
# nothing on the runner host is touched.
#
# Usage: horcrux-api/tests/local_socket_e2e.sh <horcrux-api binary> <horcrux CLI binary> [image]
set -euo pipefail
. "$(dirname "${BASH_SOURCE[0]}")/sibling-apt.sh"
BIN=${1:?usage: $0 <horcrux-api binary> <horcrux cli binary> [image]}
CLI=${2:?usage: $0 <horcrux-api binary> <horcrux cli binary> [image]}
IMAGE=${3:-catthehacker/ubuntu:act-26.04}
HERE=$(cd "$(dirname "$0")" && pwd)
NAME="horcrux-ls-e2e-${HX_RUN_TAG:-$$}"
CIRROS_URL=${CIRROS_URL:-https://download.cirros-cloud.net/0.6.2/cirros-0.6.2-x86_64-disk.img}

cleanup() { [ "${KEEP:-0}" = 1 ] || docker rm -f "$NAME" >/dev/null 2>&1 || true; rm -f /tmp/$NAME-cirros.img; }
trap cleanup EXIT

DEV=(--device /dev/net/tun)
if [ -e /dev/kvm ] && [ "${HX_NO_KVM:-0}" != 1 ]; then DEV+=(--device /dev/kvm); echo "KVM: yes"; else echo "KVM: no (TCG)"; fi
docker run -d --name "$NAME" --hostname lsnode --privileged "${DEV[@]}" \
  --memory 4g ${HX_SIBLING_ARGS:-} "$IMAGE" sleep 7200 >/dev/null   # HX_SIBLING_ARGS: e.g. --cpuset-cpus 0-3 for a loaded-host series
hx_sibling_apt_prep "$NAME"
# Never let this container change host-global sysctls (see ci/sysctl-guard.sh).
bash "$HERE/../../ci/sysctl-guard.sh" harden "$NAME"
curl -sfL --retry 3 -o /tmp/$NAME-cirros.img "$CIRROS_URL"
docker exec "$NAME" mkdir -p /hx /var/lib/hx/images /var/lib/hx/vms
docker cp "$BIN" "$NAME":/usr/local/bin/horcrux-api
docker cp "$CLI" "$NAME":/usr/local/bin/horcrux
docker cp "$HERE/hx_node.py" "$NAME":/hx/hx_node.py
docker cp /tmp/$NAME-cirros.img "$NAME":/var/lib/hx/images/cirros.img
docker exec "$NAME" bash -c 'apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq \
  qemu-system-x86 qemu-utils iproute2 curl python3 libvirt0 >/dev/null'

# The API runs as root, so it serves /run/horcrux-incus-admin.sock (the real
# path); no HORCRUX_SERVER, no login and no token anywhere in this container.
cat > /tmp/$NAME-env.sh <<'EOS'
export HORCRUX_HOST=127.0.0.1 HORCRUX_PORT=8006 HORCRUX_HTTP_REDIRECT_PORT=0 HORCRUX_DATA_DIR=/var/lib/hx
export HORCRUX_DATABASE_URL=sqlite:///var/lib/hx/horcrux.db HORCRUX_SSL_DIR=/var/lib/hx/ssl
export HORCRUX_VM_STORAGE=/var/lib/hx/vms ADMIN_PASSWORD=admin RUST_LOG=info
export RATE_LIMIT_MAX_REQUESTS=100000 AUTH_RATE_LIMIT_MAX_REQUESTS=100000
EOS
cat > /tmp/$NAME-start-api.sh <<'EOS'
#!/bin/bash
. /hx/env.sh
nohup horcrux-api >> /var/lib/hx/api.log 2>&1 &
echo $! > /var/lib/hx/api.pid
for i in $(seq 1 60); do curl -skf https://127.0.0.1:8006/api/health >/dev/null && [ -S /run/horcrux-incus-admin.sock ] && exit 0; sleep 1; done
echo "API did not start"; tail -50 /var/lib/hx/api.log; exit 1
EOS
docker cp /tmp/$NAME-env.sh "$NAME":/hx/env.sh
docker cp /tmp/$NAME-start-api.sh "$NAME":/hx/start-api.sh
rm -f /tmp/$NAME-env.sh /tmp/$NAME-start-api.sh
docker exec "$NAME" bash /hx/start-api.sh

rc=0
N1="$NAME" python3 "${HX_E2E_PY:-$HERE/local_socket_e2e.py}" || rc=$?
if [ $rc -ne 0 ]; then echo "---- api.log"; docker exec "$NAME" tail -150 /var/lib/hx/api.log || true; fi
exit $rc
