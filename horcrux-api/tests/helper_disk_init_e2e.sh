#!/bin/bash
# Run only inside the disposable Gentoo init container created by ci/helper-e2e-all.sh (see helper_services_init_e2e.sh).
# Proves, with the real init system (systemd or OpenRC), the real helper daemon, REAL loop block devices and the real wipefs/blkid,
# for a new and an upgraded install, switch on and off, the disk guard of `zpool_create` and `disk_wipe`:
#   - a blank loop device becomes a pool (`zpool create` gets the resolved device path; ZFS is a FAKE logging zpool here);
#   - a loop device with an ext4 file system, a mounted one, one that is not on the policy list: refused, and the fake zpool never sees
#     a `create`; `disk_wipe` of the ext4 disk is refused and the file system is still on it;
#   - the upgraded install (a policy without `pool_devices`) refuses everything;
#   - the switch off (root process) runs the same `zpool create` command line without the guard, as before the helper.
# Not real here: ZFS (no zpool in the image): the guard's zpool/pvs reads see the fake; the loop/wipefs/blkid/mount parts are real.
set -euo pipefail
test -f /.dockerenv
test ! -e /etc/horcrux
mode=${1:?systemd or openrc}
useradd -U -M horcrux
install -d -m 755 /etc/horcrux/helper /var/log/horcrux /run/disk-lab /mnt/lab
conf=/etc/horcrux/helper
log=/run/disk-lab/zpool.log
printf '#!/bin/sh\necho "zpool $*" >> %s\nexit 0\n' "$log" > /usr/local/bin/zpool
chmod 755 /usr/local/bin/zpool
command -v losetup >/dev/null && command -v wipefs >/dev/null && command -v mkfs.ext4 >/dev/null || { echo "SKIP no losetup, wipefs or mkfs.ext4"; exit 0; }
mk() { # a 64 MiB loop device, printed
    local f; f=$(mktemp /run/disk-lab/img.XXXXXX); truncate -s 64M "$f"; losetup -f --show "$f"
}
A=$(mk) || { echo "SKIP no loop device"; exit 0; }
B=$(mk); C=$(mk); D=$(mk)
cleanup() { umount /mnt/lab 2>/dev/null || true; losetup -d "$A" "$B" "$C" "$D" 2>/dev/null || true; }
trap cleanup EXIT
mkfs.ext4 -q -F "$B"
mkfs.ext4 -q -F "$C"; mount "$C" /mnt/lab
if [[ $mode == systemd ]]; then
    cp /deploy/systemd/horcrux-helper.service /etc/systemd/system/
    systemctl daemon-reload
    helper() { systemctl "$1" horcrux-helper; }
elif [[ $mode == openrc ]]; then
    mkdir -p /run/openrc; touch /run/openrc/softlevel
    install -m755 /deploy/openrc/horcrux-helper /etc/init.d/horcrux-helper
    helper() { rc-service -D horcrux-helper "$1"; }
else exit 2; fi
remote() {
    for _ in {1..100}; do [[ -S /run/horcrux-helper/helper.sock ]] && break; sleep .1; done
    runuser -u horcrux -- env HORCRUX_HELPER=on /usr/bin/disk_lab "$@"
}
create() { printf '{"op":"zpool_create","pool":"tank","layout":"stripe","devices":["%s"]}' "$1"; }
wipe() { printf '{"op":"disk_wipe","device":"%s"}' "$1"; }
for install in new upgrade; do
    echo "$mode $install"
    if [[ $install == upgrade ]]; then
        echo 'api_user = "horcrux"' > "$conf/policy.toml"
    else
        { echo 'pool_devices = ["/dev/loop*"]'; echo 'zfs_roots = ["tank/horcrux"]'; cat /deploy/helper/policy.toml; } > "$conf/policy.toml"
    fi
    : > "$log"
    helper start
    if [[ $install == upgrade ]]; then
        for d in "$A" "$B"; do remote refused "$(create "$d")"; done
        ! grep -q ' create ' "$log"
    else
        remote refused "$(create "$B")"            # a file system on it
        remote refused "$(create "$C")"            # mounted
        remote refused "$(create /dev/null)"       # not on the list
        remote refused "$(wipe "$B")"
        wipefs --no-act "$B" | grep -q ext4        # the file system is still there
        ! grep -q ' create ' "$log"
        remote ok "$(create "$A")"
        grep -q "^zpool create .* tank $A\$" "$log"
        remote ok "$(wipe "$A")"                   # blank (the fake zpool wrote no label): the guard passes
        remote ok "$(create "$A")"                 # and a pool can be made on it again
    fi
    helper stop
    rm -f /run/horcrux-helper/helper.sock
    # the switch off: this root process runs the same command line, with no guard (as before the helper)
    : > "$log"
    HORCRUX_HELPER=off /usr/bin/disk_lab ok "$(create "$D")"
    grep -q "^zpool create -o ashift=12 -O compression=lz4 -O atime=off -O xattr=sa tank $D\$" "$log"
done
echo DISK-E2E-OK "$mode"
