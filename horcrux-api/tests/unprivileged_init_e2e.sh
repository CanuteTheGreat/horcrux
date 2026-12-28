#!/bin/bash
# The shipped units under the real init systems: horcrux-helper (root) and horcrux (the API as account `horcrux`, switched on by the
# drop-in / conf.d line) under systemd or OpenRC, then the same checks as unprivileged_api_e2e.py, then switched back.
# Usage: unprivileged_init_e2e.sh systemd|openrc <horcrux-api> <horcrux-helperd>   (run where docker can start a privileged container)
set -euo pipefail
MODE=${1:?systemd|openrc}; API=${2:?api binary}; HELPER=${3:?helperd binary}
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
N=hxinit-$MODE-${HX_RUN_TAG:-$$}
cleanup() { docker rm -f "$N" >/dev/null 2>&1 || true; }
trap cleanup EXIT
if [ "$MODE" = systemd ]; then
  docker run -d --name "$N" --privileged --cgroupns=host --tmpfs /run --tmpfs /run/lock -v /sys/fs/cgroup:/sys/fs/cgroup:rw --memory 3g ubuntu:24.04 \
    /bin/sh -c 'apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq systemd systemd-sysv dbus >/dev/null && exec /lib/systemd/systemd' >/dev/null
  for i in $(seq 1 90); do docker exec "$N" systemctl is-system-running 2>/dev/null | grep -qE "running|degraded" && break; sleep 2; done
else
  docker run -d --init --name "$N" --privileged --memory 3g debian:bookworm sleep 3000 >/dev/null
fi
docker cp "$API" "$N":/usr/bin/horcrux-api; docker cp "$HELPER" "$N":/usr/bin/horcrux-helperd
docker cp "$ROOT/deploy" "$N":/deploy; docker cp "$ROOT/horcrux-api/tests/unprivileged_api_e2e.py" "$N":/tmp/unprivileged_api_e2e.py
docker exec -e MODE="$MODE" "$N" bash -c '
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive
pk="qemu-system-x86 qemu-utils iproute2 nftables curl python3 libvirt0 acl util-linux procps"
[ "$MODE" = openrc ] && pk="$pk openrc"
apt-get update -qq >/dev/null; apt-get install -y -qq $pk >/dev/null
mkdir -p /var/lib/horcrux/vms /var/lib/horcrux-data /var/log/horcrux /var/run/qemu-server /etc/horcrux/helper
useradd --system --no-create-home --home-dir /var/empty --shell /usr/sbin/nologin horcrux
chmod 755 /etc/horcrux /etc/horcrux/helper
install -m 644 -o root -g root /deploy/helper/policy.toml /etc/horcrux/helper/policy.toml
ip link add isobr0 type bridge; ip link set isobr0 up
ENVS="HORCRUX_HOST=127.0.0.1 HORCRUX_PORT=8006 HORCRUX_HTTP_REDIRECT_PORT=0 HORCRUX_DATA_DIR=/var/lib/horcrux-data HORCRUX_DATABASE_URL=sqlite:///var/lib/horcrux-data/horcrux.db HORCRUX_SSL_DIR=/var/lib/horcrux-data/ssl HORCRUX_VM_STORAGE=/var/lib/horcrux/vms ADMIN_PASSWORD=admin RUST_LOG=info"
wait_api() { for i in $(seq 1 60); do curl -skf https://127.0.0.1:8006/api/health >/dev/null && return 0; sleep 1; done; echo "API did not start"; return 1; }
sock() { for i in $(seq 1 50); do [ -S /run/horcrux-helper/helper.sock ] && break; sleep 0.2; done; ls -l /run/horcrux-helper/helper.sock; }
who_runs() { local p; p=$(pgrep -x horcrux-api | head -1); ps -o user= -p "$p"; }
if [ "$MODE" = systemd ]; then
  cp /deploy/systemd/horcrux.service /deploy/systemd/horcrux-helper.service /etc/systemd/system/
  mkdir -p /etc/systemd/system/horcrux.service.d
  { echo "[Service]"; echo "ReadWritePaths=/var/lib/horcrux-data /var/run /run"; for e in $ENVS; do echo "Environment=$e"; done; } > /etc/systemd/system/horcrux.service.d/layout.conf
  systemctl daemon-reload
  START() { systemctl restart horcrux; }; STOP() { systemctl stop horcrux; }
  HSTOP="systemctl stop horcrux-helper"
  echo "== systemd: phase A (API as root, packaged unit)"
  START; wait_api; echo "API runs as: $(who_runs)"
  python3 /tmp/unprivileged_api_e2e.py prepare
  STOP
  echo "== systemd: switch on (helper + drop-in)"
  chown -R horcrux:horcrux /var/lib/horcrux-data; chown -R root:root /var/lib/horcrux; chmod 755 /var/lib/horcrux /var/lib/horcrux/vms
  cp /deploy/systemd/horcrux-unprivileged.conf /etc/systemd/system/horcrux.service.d/unprivileged.conf
  systemctl daemon-reload; systemctl start horcrux-helper
  systemctl is-active horcrux-helper; sock
  START; wait_api; echo "API runs as: $(who_runs)"
  [ "$(who_runs)" = horcrux ] || { echo "FAIL the API is not running as horcrux"; exit 1; }
  HX_STOP_HELPER="$HSTOP" python3 /tmp/unprivileged_api_e2e.py run
  echo "== systemd: switch back"
  STOP; rm /etc/systemd/system/horcrux.service.d/unprivileged.conf; systemctl daemon-reload
  chown -R root:root /var/lib/horcrux-data
  START; wait_api; echo "API runs as: $(who_runs)"
  [ "$(who_runs)" = root ] || { echo "FAIL the API did not go back to root"; exit 1; }
  echo "SYSTEMD OK"
else
  cp /deploy/openrc/horcrux-helper /etc/init.d/horcrux-helper; cp /deploy/openrc/horcrux /etc/init.d/horcrux
  # Debian'"'"'s openrc package has dpkg'"'"'s start-stop-daemon, not OpenRC'"'"'s own (no --stdout, no background logging): in THIS container the shipped
  # script is run under supervise-daemon (as horcrux-relay'"'"'s script is); everything else in the script is the shipped text.
  printf "\nunset command_background\nsupervisor=supervise-daemon\nrespawn_max=0\n" >> /etc/init.d/horcrux
  chmod 755 /etc/init.d/horcrux-helper /etc/init.d/horcrux
  printf "#!/sbin/openrc-run\nstart() { return 0; }\n" > /etc/init.d/localmount; printf "#!/sbin/openrc-run\nstart() { return 0; }\n" > /etc/init.d/net
  printf "#!/sbin/openrc-run\nstart() { return 0; }\n" > /etc/init.d/firewall; chmod 755 /etc/init.d/localmount /etc/init.d/net /etc/init.d/firewall
  mkdir -p /run/openrc /etc/conf.d; touch /run/openrc/softlevel
  conf() { { for e in $ENVS; do echo "export $e"; done; [ "${1:-}" = on ] && echo "HORCRUX_UNPRIVILEGED=yes"; true; } > /etc/conf.d/horcrux; }
  START() { rc-service horcrux restart >/dev/null 2>&1 || rc-service horcrux start; }; STOP() { rc-service horcrux stop >/dev/null 2>&1 || true; }
  HSTOP="rc-service horcrux-helper stop"
  echo "== openrc: phase A (API as root)"
  conf off; START; wait_api; echo "API runs as: $(who_runs)"
  python3 /tmp/unprivileged_api_e2e.py prepare
  STOP; sleep 1
  echo "== openrc: switch on (helper + conf.d)"
  chown -R horcrux:horcrux /var/lib/horcrux-data; chown -R root:root /var/lib/horcrux; chmod 755 /var/lib/horcrux /var/lib/horcrux/vms
  rc-service horcrux-helper start; sock
  conf on; START; wait_api; echo "API runs as: $(who_runs)"
  [ "$(who_runs)" = horcrux ] || { echo "FAIL the API is not running as horcrux"; tail -20 /var/log/horcrux/horcrux*.log; exit 1; }
  HX_STOP_HELPER="$HSTOP" python3 /tmp/unprivileged_api_e2e.py run
  echo "== openrc: switch back"
  STOP; sleep 1; chown -R root:root /var/lib/horcrux-data
  conf off; START; wait_api; echo "API runs as: $(who_runs)"
  [ "$(who_runs)" = root ] || { echo "FAIL the API did not go back to root"; exit 1; }
  echo "OPENRC OK"
fi
' 2>&1 | tail -${HX_TAIL:-80}
