#!/bin/bash
# Domains under a REAL init system: horcrux-api runs as the service the repo ships (gentoo/app-emulation/horcrux/files/
# horcrux-api.service for systemd, horcrux-api.initd for OpenRC) in a privileged container whose PID 1 is that init.
# A disposable domain is running when the service is restarted and when horcrux-api is killed with SIGKILL: after the
# service is back nothing of it is left, the persistent domains are still there and start again.
# The container is Ubuntu 26.04 for systemd and Debian trixie for OpenRC (openrc-init), both with a glibc new enough for CI's binary, NOT a Gentoo stage3: it proves that the
# shipped unit files and the domain code work under each init, not Gentoo's own service dependency set.
# Usage: domains_init_e2e.sh <horcrux-api binary> systemd|openrc
set -euo pipefail
BIN=${1:?usage: $0 <horcrux-api binary> systemd|openrc}
INIT=${2:?systemd|openrc}
# systemd: Ubuntu, the userland of CI's image (a binary built there needs its glibc 2.39+; Debian bookworm cannot run it, which is
# what turned the first CI run red). OpenRC is not packaged in Ubuntu 26.04: Debian trixie (glibc 2.41) is the newest userland that has it.
if [ "$INIT" = openrc ]; then BASE=${HX_INIT_BASE:-debian:trixie}; else BASE=${HX_INIT_BASE:-ubuntu:26.04}; fi
HERE=$(cd "$(dirname "$0")" && pwd)
FILES=$HERE/../../gentoo/app-emulation/horcrux/files
[ -d "$FILES" ] || FILES=$HERE/files
NAME="horcrux-dom-init-${INIT}-${HX_RUN_TAG:-$$}"
TAG="hxdom-init:${INIT}-${HX_RUN_TAG:-$$}"
CTX=$(mktemp -d)
cleanup() { docker rm -f "$NAME" >/dev/null 2>&1 || true; docker rmi -f "$TAG" >/dev/null 2>&1 || true; rm -rf "$CTX"; }
trap cleanup EXIT
case "$INIT" in
systemd) PKGS="systemd systemd-sysv dbus"; PID1=/sbin/init; WANT=systemd ;;
openrc) PKGS="openrc"; PID1=/sbin/openrc-init; WANT=openrc-init ;;
*) echo "init must be systemd or openrc"; exit 2 ;;
esac
cat > "$CTX/Dockerfile" <<EOD
FROM ${BASE}
RUN apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends \
    $PKGS qemu-system-x86 qemu-system-arm qemu-utils iproute2 curl python3 libvirt0 acl util-linux ca-certificates procps >/dev/null
EOD
docker build -q -t "$TAG" "$CTX" >/dev/null
RUNOPTS=(--privileged --memory 3g)
[ "$INIT" = systemd ] && RUNOPTS+=(--cgroupns=host -v /sys/fs/cgroup:/sys/fs/cgroup:rw --tmpfs /run --tmpfs /run/lock)
docker run -d --name "$NAME" "${RUNOPTS[@]}" "$TAG" "$PID1" >/dev/null
docker cp "$BIN" "$NAME":/usr/bin/horcrux-api
docker exec "$NAME" mkdir -p /opt
docker cp "$HERE/domains_init_e2e.py" "$NAME":/opt/domains_init_e2e.py
ENVS='HORCRUX_HOST=127.0.0.1 HORCRUX_PORT=8006 HORCRUX_HTTP_REDIRECT_PORT=0 HORCRUX_DATA_DIR=/var/lib/horcrux HORCRUX_DATABASE_URL=sqlite:///var/lib/horcrux/horcrux.db HORCRUX_SSL_DIR=/var/lib/horcrux/ssl HORCRUX_VM_STORAGE=/var/lib/horcrux/vms ADMIN_PASSWORD=admin RUST_LOG=info'
docker exec "$NAME" mkdir -p /var/lib/horcrux /usr/bin
if [ "$INIT" = systemd ]; then
  docker cp "$FILES/horcrux-api.service" "$NAME":/etc/systemd/system/horcrux-api.service
  docker exec "$NAME" bash -c "mkdir -p /etc/systemd/system/horcrux-api.service.d && printf '[Service]\n' > /etc/systemd/system/horcrux-api.service.d/env.conf && for e in $ENVS; do echo \"Environment=\$e\" >> /etc/systemd/system/horcrux-api.service.d/env.conf; done"
  # wait until systemd is up as PID 1
  for i in $(seq 1 60); do docker exec "$NAME" systemctl is-system-running --wait >/dev/null 2>&1 && break; sleep 1; done
  docker exec "$NAME" systemctl daemon-reload
  docker exec "$NAME" systemctl start horcrux-api || true
else
  docker cp "$FILES/horcrux-api.initd" "$NAME":/etc/init.d/horcrux-api
  docker exec "$NAME" chmod 755 /etc/init.d/horcrux-api
  # the unit's `need net`: this container has its network from Docker, so a stub provides it
  docker exec "$NAME" bash -c "printf '#!/sbin/openrc-run\ndepend() { provide net; }\nstart() { return 0; }\nstop() { return 0; }\n' > /etc/init.d/net && chmod 755 /etc/init.d/net"
  docker exec "$NAME" bash -c "mkdir -p /etc/conf.d; for e in $ENVS; do echo \"export \$e\" >> /etc/conf.d/horcrux-api; done"
  docker exec "$NAME" rc-service horcrux-api start || true
fi
for i in $(seq 1 60); do docker exec "$NAME" curl -skf https://127.0.0.1:8006/api/health >/dev/null && break; sleep 1; done
docker exec "$NAME" bash -c "ps -p 1 -o comm= | grep -qx '$WANT' && echo 'PID 1 is $WANT'"
docker exec -e INIT="$INIT" "$NAME" python3 /opt/domains_init_e2e.py
