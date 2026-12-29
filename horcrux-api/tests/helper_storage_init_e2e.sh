#!/bin/bash
# Storage family under the real init systems with REAL ZFS (needs a host kernel with the zfs module: a lab VM, never a CI container).
# systemd or OpenRC in a privileged ubuntu container: the node starts as root with the shipped units, the switch is OFF (API as root,
# in-process operations), a loop-file pool gets the same lifecycle through the REST API, the switch is turned ON (helper + drop-in /
# conf.d), the API runs as the account `horcrux`, the lifecycle repeats, then everything the helper must refuse is asked for, and the
# switch is turned off again. Pools are files (hxpool, hxsys): never a real disk.
# Usage: helper_storage_init_e2e.sh systemd|openrc <horcrux-api> <horcrux-helperd>
set -euo pipefail
MODE=${1:?systemd|openrc}; API=${2:?api binary}; HELPER=${3:?helperd binary}
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
N=hxstor-$MODE-${HX_RUN_TAG:-$$}
IMG=${HX_IMAGE:-ubuntu:24.04}   # the userland should match the host kernel module (ubuntu:26.04 on a 7.0 kernel with ZFS 2.4)
LIM=${HX_DOCKER_LIMITS:---memory 2g}
# ZFS opens a file vdev in the kernel with the HOST view of the path, so the directory with the pool files is bind-mounted at the same path
ZP=${HX_ZP:-/var/tmp/$N-zp}; mkdir -p "$ZP"
# pools live in the host kernel, not in the container: destroy ours (only when this run created them) before the files go away
cleanup() {
  [ -e "$ZP/created" ] && docker exec "$N" sh -c 'zpool destroy -f hxpool; zpool destroy -f hxsys' >/dev/null 2>&1 || true
  docker rm -f "$N" >/dev/null 2>&1 || true; rm -rf "$ZP" 2>/dev/null || true
}
trap cleanup EXIT
if [ "$MODE" = systemd ]; then
  docker run -d --name "$N" --privileged --cgroupns=host --tmpfs /run --tmpfs /run/lock -v /sys/fs/cgroup:/sys/fs/cgroup:rw -v "$ZP:$ZP" $LIM $IMG \
    /bin/sh -c 'apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq systemd systemd-sysv dbus >/dev/null && exec /lib/systemd/systemd' >/dev/null
  for i in $(seq 1 120); do docker exec "$N" systemctl is-system-running 2>/dev/null | grep -qE "running|degraded" && break; sleep 3; done
else
  docker run -d --init --name "$N" --privileged -v "$ZP:$ZP" $LIM $IMG sleep 3000 >/dev/null
fi
docker cp "$API" "$N":/usr/bin/horcrux-api; docker cp "$HELPER" "$N":/usr/bin/horcrux-helperd
docker cp "$ROOT/deploy" "$N":/deploy; docker cp "$ROOT/horcrux-api/tests/helper_storage_e2e.py" "$N":/opt/helper_storage_e2e.py
docker exec -e MODE="$MODE" -e ZP="$ZP" "$N" bash -c '
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive
pk="zfsutils-linux e2fsprogs iproute2 nftables curl python3 libvirt0 acl util-linux procps kmod qemu-utils libpam0g"
[ "$MODE" = openrc ] && pk="$pk openrc"
[ -f /etc/apt/sources.list.d/debian.sources ] && sed -i "s/^Components: main\$/Components: main contrib/" /etc/apt/sources.list.d/debian.sources
apt-get update -qq >/dev/null; apt-get install -y -qq $pk >/dev/null
# the root mount of a container is private: a mount made later by docker exec must show in the namespace of the helper, as it does on a host
mount --make-rshared / 2>/dev/null || true
# no udev in a container: a small loop makes /dev/zdN and /dev/zvol/<dataset> from sysfs, the way the 60-zvol rules would
cat > /usr/local/bin/hx-zvol-nodes <<"EOS"
#!/bin/bash
while :; do
  for b in /sys/block/zd*; do [ -e "$b/dev" ] || continue; n=${b##*/}
    [ -e /dev/$n ] || { IFS=: read ma mi < $b/dev; mknod /dev/$n b $ma $mi; }
    name=$(/usr/lib/udev/zvol_id /dev/$n 2>/dev/null)
    if [ -n "$name" ] && [ ! -e /dev/zvol/$name ]; then mkdir -p /dev/zvol/$(dirname $name); ln -sf /dev/$n /dev/zvol/$name; fi
  done
  for l in $(find /dev/zvol -type l 2>/dev/null); do t=$(readlink $l); [ -e /sys/block/${t##*/} ] || { rm -f $l; rm -f $t; }; done
  sleep 0.3
done
EOS
chmod 755 /usr/local/bin/hx-zvol-nodes; (setsid /usr/local/bin/hx-zvol-nodes >/dev/null 2>&1 < /dev/null &)
mkdir -p /var/lib/horcrux/vms /var/lib/horcrux-data /var/log/horcrux /var/run/qemu-server /etc/horcrux/helper
useradd --system --no-create-home --home-dir /var/empty --shell /usr/sbin/nologin horcrux
chmod 755 /etc/horcrux /etc/horcrux/helper
install -m 644 -o root -g root /deploy/helper/policy.toml /etc/horcrux/helper/policy.toml
echo "zfs_roots = [\"hxpool/horcrux\"]" >> /etc/horcrux/helper/policy.toml
# two loop-file pools: hxpool (Horcrux has a root in it, another product has data beside it) and hxsys (stands for the system pool)
truncate -s 3G $ZP/hxpool.img; truncate -s 300M $ZP/hxsys.img
zpool create -f -m none hxpool $ZP/hxpool.img; zpool create -f -m none hxsys $ZP/hxsys.img; touch $ZP/created
zfs create -o mountpoint=none hxpool/horcrux; zfs create -o mountpoint=none hxpool/decoy; zfs create -V 16M hxpool/decoy/data
zfs create -o mountpoint=none hxsys/ROOT; zfs create -o mountpoint=none hxsys/ROOT/os
ENVS="HORCRUX_HOST=127.0.0.1 HORCRUX_PORT=8006 HORCRUX_HTTP_REDIRECT_PORT=0 HORCRUX_DATA_DIR=/var/lib/horcrux-data HORCRUX_DATABASE_URL=sqlite:///var/lib/horcrux-data/horcrux.db HORCRUX_SSL_DIR=/var/lib/horcrux-data/ssl HORCRUX_VM_STORAGE=/var/lib/horcrux/vms ADMIN_PASSWORD=admin RUST_LOG=info"
wait_api() { for i in $(seq 1 180); do curl -skf https://127.0.0.1:8006/api/health >/dev/null && return 0; sleep 1; done; echo "API did not start"; return 1; }
sock() { for i in $(seq 1 50); do [ -S /run/horcrux-helper/helper.sock ] && break; sleep 0.2; done; ls -l /run/horcrux-helper/helper.sock; }
who_runs() { local p; p=$(pgrep -x horcrux-api | head -1); ps -o user= -p "$p"; }
if [ "$MODE" = systemd ]; then
  cp /deploy/systemd/horcrux.service /deploy/systemd/horcrux-helper.service /etc/systemd/system/
  mkdir -p /etc/systemd/system/horcrux.service.d
  { echo "[Service]"; echo "ReadWritePaths=/var/lib/horcrux-data /var/run /run"; for e in $ENVS; do echo "Environment=$e"; done; } > /etc/systemd/system/horcrux.service.d/layout.conf
  systemctl daemon-reload
  START() { systemctl restart horcrux; }; STOP() { systemctl stop horcrux; }
  echo "== systemd: switch OFF (API as root, in-process operations)"
  START; wait_api; echo "API runs as: $(who_runs)"
  python3 /opt/helper_storage_e2e.py prepare
  STOP
  echo "== systemd: switch ON (helper + drop-in)"
  chown -R horcrux:horcrux /var/lib/horcrux-data; chown -R root:root /var/lib/horcrux; chmod 755 /var/lib/horcrux /var/lib/horcrux/vms
  cp /deploy/systemd/horcrux-unprivileged.conf /etc/systemd/system/horcrux.service.d/unprivileged.conf
  systemctl daemon-reload; systemctl start horcrux-helper
  systemctl is-active horcrux-helper; sock
  START; wait_api; echo "API runs as: $(who_runs)"
  [ "$(who_runs)" = horcrux ] || { echo "FAIL the API is not running as horcrux"; exit 1; }
  HX_STOP_HELPER="systemctl stop horcrux-helper" python3 /opt/helper_storage_e2e.py run
  echo "== systemd: switch back"
  STOP; rm /etc/systemd/system/horcrux.service.d/unprivileged.conf; systemctl daemon-reload
  chown -R root:root /var/lib/horcrux-data
  START; wait_api; [ "$(who_runs)" = root ] || { echo "FAIL the API did not go back to root"; exit 1; }
  echo "SYSTEMD STORAGE OK"
else
  cp /deploy/openrc/horcrux-helper /etc/init.d/horcrux-helper; cp /deploy/openrc/horcrux /etc/init.d/horcrux
  printf "\nunset command_background\nsupervisor=supervise-daemon\nrespawn_max=0\n" >> /etc/init.d/horcrux
  chmod 755 /etc/init.d/horcrux-helper /etc/init.d/horcrux
  for s in localmount net firewall; do printf "#!/sbin/openrc-run\nstart() { return 0; }\n" > /etc/init.d/$s; chmod 755 /etc/init.d/$s; done
  mkdir -p /run/openrc /etc/conf.d; touch /run/openrc/softlevel
  conf() { { for e in $ENVS; do echo "export $e"; done; [ "${1:-}" = on ] && echo "HORCRUX_UNPRIVILEGED=yes"; true; } > /etc/conf.d/horcrux; }
  START() { rc-service horcrux restart >/dev/null 2>&1 || rc-service horcrux start; }; STOP() { rc-service horcrux stop >/dev/null 2>&1 || true; }
  echo "== openrc: switch OFF"
  conf off; START; wait_api; echo "API runs as: $(who_runs)"
  python3 /opt/helper_storage_e2e.py prepare
  STOP; sleep 1
  echo "== openrc: switch ON (helper + conf.d)"
  chown -R horcrux:horcrux /var/lib/horcrux-data; chown -R root:root /var/lib/horcrux; chmod 755 /var/lib/horcrux /var/lib/horcrux/vms
  rc-service horcrux-helper start; sock
  conf on; START; wait_api; echo "API runs as: $(who_runs)"
  [ "$(who_runs)" = horcrux ] || { echo "FAIL the API is not running as horcrux"; tail -20 /var/log/horcrux/horcrux*.log; exit 1; }
  HX_STOP_HELPER="rc-service horcrux-helper stop" python3 /opt/helper_storage_e2e.py run
  echo "== openrc: switch back"
  STOP; sleep 1; chown -R root:root /var/lib/horcrux-data
  conf off; START; wait_api; [ "$(who_runs)" = root ] || { echo "FAIL the API did not go back to root"; exit 1; }
  echo "OPENRC STORAGE OK"
fi
' 2>&1 | tail -${HX_TAIL:-120}
