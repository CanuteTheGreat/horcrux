#!/bin/bash
# Occlumency domains end to end with real QEMU (TCG) and real qemu-img in a throwaway privileged
# sibling container: root rebuilt from the template at every start, home kept, template update applies
# at the next start, disposable domain leaves nothing on disk, vault has no NIC, label forgery refused.
# ZFS: when the container can use it (host kernel module + zfsutils) the same checks, plus a crash in the middle of start and
# of stop, run on a file-backed zpool with a name unique to this run and real `zfs clone`; otherwise that part prints a NOTICE
# and is not claimed. HX_REQUIRE_ZFS=1 (CI) turns the NOTICE into a failure.
# Why the pool file is bind-mounted at the same path: the kernel opens a file vdev in the HOST's mount namespace.
# Why a device-node loop: the sibling has no udev, so /dev/zvol/... is made by it (zvol_id names the volume).
# HX_ZFS_REPEAT=N repeats the ZFS restart cycle N times (rounds are counted, not fatal), HX_ZFS_LOAD=K runs K CPU + K disk loops beside it.
# Usage: domains_e2e.sh <horcrux-api binary> [image]
set -euo pipefail
. "$(dirname "${BASH_SOURCE[0]}")/sibling-apt.sh"
BIN=${1:?usage: $0 <horcrux-api binary> [image]}
IMAGE=${2:-catthehacker/ubuntu:act-26.04}
NAME="horcrux-dom-e2e-${HX_RUN_TAG:-$$}"
POOL="hxe2e$(printf '%s' "$NAME" | sha256sum | cut -c1-8)"
ZP="/var/tmp/$NAME-zp"
cleanup() {
  docker exec "$NAME" bash -c "zpool destroy -f $POOL 2>/dev/null; rm -rf $ZP/*; true" >/dev/null 2>&1 || true
  docker rm -f "$NAME" >/dev/null 2>&1 || true
  docker run --rm -v /var/tmp:/vt "$IMAGE" rmdir "/vt/$NAME-zp" >/dev/null 2>&1 || true
}
trap cleanup EXIT
mkdir -p "$ZP" 2>/dev/null || docker run --rm -v /var/tmp:/vt "$IMAGE" mkdir -p "/vt/$NAME-zp"
docker run -d --name "$NAME" --memory 3g --shm-size 256m --privileged -v "$ZP:$ZP" \
  -e HX_ZFS_REPEAT="${HX_ZFS_REPEAT:-1}" -e HX_ZFS_LOAD="${HX_ZFS_LOAD:-0}" -e HX_ZPOOL="$POOL" -e HX_ZIMG="$ZP/pool.img" -e HX_REQUIRE_ZFS="${HX_REQUIRE_ZFS:-0}" -e HX_SKIP_BASE="${HX_SKIP_BASE:-}" "$IMAGE" sleep 3000 >/dev/null
hx_sibling_apt_prep "$NAME"
docker cp "$BIN" "$NAME":/usr/local/bin/horcrux-api
docker cp "$(dirname "$0")/domains_e2e.py" "$NAME":/tmp/domains_e2e.py
docker cp "$(dirname "$0")/domains_crypt_e2e.py" "$NAME":/tmp/domains_crypt_e2e.py
docker exec "$NAME" bash -c 'apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq \
  qemu-system-x86 qemu-system-arm qemu-utils iproute2 curl python3 libvirt0 acl util-linux coreutils >/dev/null'
# ZFS userland is optional: only useful where the host kernel has the module.
docker exec "$NAME" bash -c 'DEBIAN_FRONTEND=noninteractive apt-get install -y -qq zfsutils-linux >/dev/null 2>&1 || true'
# test helpers for ZFS: device nodes for zvols (no udev here) and a `zfs` wrapper that can stop before/after a subcommand
docker exec "$NAME" bash -c 'mkdir -p /hostdev /dev/zvol && mount -t devtmpfs devtmpfs /hostdev 2>/dev/null || true
cat > /usr/local/bin/zvoldev.sh <<"EOS"
#!/bin/bash
# stand-in for udev: mirror /hostdev/zdN into /dev and link /dev/zvol/<pool>/<name> -> /dev/zdN, remove what is gone
declare -A want names
while true; do
  want=()
  for n in /hostdev/zd[0-9]*; do
    [ -b "$n" ] || continue; b=$(basename "$n"); case "$b" in zd*p*) continue;; esac
    [ -e "/dev/$b" ] || cp -a "$n" "/dev/$b"
    k="$b:$(stat -c %.9Z "$n")"
    [ -n "${names[$k]:-}" ] || names[$k]=$(/lib/udev/zvol_id "/dev/$b" 2>/dev/null || true)
    [ -n "${names[$k]}" ] && want["/dev/zvol/${names[$k]}"]="/dev/$b"
  done
  for c in /dev/zd[0-9]*; do [ -e "$c" ] && { [ -e "/hostdev/$(basename "$c")" ] || rm -f "$c"; }; done
  while read -r l; do [ "${want[$l]:-}" = "$(readlink "$l")" ] || rm -f "$l"; done < <(find /dev/zvol -type l 2>/dev/null)
  for l in "${!want[@]}"; do mkdir -p "$(dirname "$l")"; ln -sfn "${want[$l]}" "$l"; done
  sleep 0.1
done
EOS
chmod 755 /usr/local/bin/zvoldev.sh; nohup /usr/local/bin/zvoldev.sh >/dev/null 2>&1 &
cat > /usr/local/bin/zfs <<"EOS"
#!/bin/bash
# test hook: /tmp/iso/hang = "before|after <subcommand>": stop there (write our pid to /tmp/iso/hung) so the test can kill the API
h=$(cat /tmp/iso/hang 2>/dev/null); set -- "$@"
if [ -n "$h" ] && [ "$1" = "${h#* }" ]; then
  if [ "${h%% *}" = before ]; then echo $$ > /tmp/iso/hung; exec sleep 3600; fi
  /usr/sbin/zfs "$@"; rc=$?; echo $$ > /tmp/iso/hung; exec sleep 3600
fi
exec /usr/sbin/zfs "$@"
EOS
chmod 755 /usr/local/bin/zfs'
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
# soak helper (HX_ZFS_REPEAT / HX_ZFS_LOAD): busy loops and disk writes beside the test, to make a slow udev / slow ZFS visible
for i in $(seq 1 ${HX_ZFS_LOAD:-0}); do (while :; do :; done) >/dev/null 2>&1 & (while :; do dd if=/dev/zero of=/tmp/iso/load.$i bs=1M count=64 conv=fsync 2>/dev/null; done) >/dev/null 2>&1 & done
{ [ -n "${HX_SKIP_BASE:-}" ] || python3 /tmp/domains_e2e.py; } && python3 /tmp/domains_crypt_e2e.py || { echo "---- api.log"; tail -80 /tmp/iso/api.log; for f in /var/run/horcrux-vm-*.qemu.log; do echo "---- $f"; tail -20 "$f"; done; exit 1; }
'
