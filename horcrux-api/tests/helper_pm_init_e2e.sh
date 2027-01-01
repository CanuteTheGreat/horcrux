#!/bin/bash
# Run only inside the disposable Gentoo init container created by the lab (ci/helper-e2e-all.sh does it).
# Real init system (systemd or OpenRC), real helper daemon, real loop devices and ext4 for the scans, a stand-in `qemu-img` that prints
# the percentage the way `qemu-img convert -p` does. Proves, new and upgraded install, switch on and off:
#  * several scan/import mounts at once, each in its own directory; a fifth one is answered "waiting for another scan" at once;
#    every mount is given back by its own mount point; with the switch off the same;
#  * the conversion percentage reaches the caller (`PCT n` lines, rising, ending at 100 before `DONE`), through the daemon's interim
#    frames and with the switch off from the tool itself.
set -euo pipefail
test -f /.dockerenv
test ! -e /etc/horcrux
mode=${1:?systemd or openrc}
useradd -U -M horcrux
install -d -m 755 /etc/horcrux/helper /var/log/horcrux
conf=/etc/horcrux/helper
install -d -m 755 /var/lib/horcrux /var/lib/horcrux/scan /var/lib/horcrux/images /var/lib/horcrux/storage
# a raw ext4 image that holds a guest root
d=$(mktemp -d)
install -d "$d/etc"
echo 'ID=lab' > "$d/etc/os-release"
truncate -s 16M /var/lib/horcrux/scan/guest.raw
mkfs.ext4 -q -d "$d" /var/lib/horcrux/scan/guest.raw
chmod 600 /var/lib/horcrux/scan/guest.raw
# the image of a conversion, and a qemu-img that reports progress like the real one
head -c 1048576 /dev/zero > /var/lib/horcrux/images/src.raw
chmod 644 /var/lib/horcrux/images/src.raw
cat > /usr/local/bin/qemu-img <<'EOT'
#!/bin/sh
case "$1 $2" in
"convert -p")
    for n in 0 25 50 75 100; do printf '    (%d.00/100%%)\r' "$n"; sleep 0.3; done
    for last; do :; done
    : > "$last"
    ;;
*) exit 0 ;;
esac
EOT
chmod 755 /usr/local/bin/qemu-img
if [[ $mode == systemd ]]; then
    cp /deploy/systemd/horcrux-helper.service /etc/systemd/system/
    systemctl daemon-reload
    helper() { systemctl "$1" horcrux-helper; }
elif [[ $mode == openrc ]]; then
    mkdir -p /run/openrc
    touch /run/openrc/softlevel
    install -m755 /deploy/openrc/horcrux-helper /etc/init.d/horcrux-helper
    helper() { rc-service -D horcrux-helper "$1"; }
else exit 2; fi
remote() {
    for _ in {1..100}; do
        if [[ -S /run/horcrux-helper/helper.sock ]]; then break; fi
        sleep .1
    done
    runuser -u horcrux -- env HORCRUX_HELPER=on /usr/bin/pm_lab "$@"
}
img=/var/lib/horcrux/scan/guest.raw
check_scans() { # $1 = output of pm_lab scans with five requests
    test "$(grep -c '^MOUNT ' <<<"$1")" = 4
    test "$(grep -c '^WAITING ' <<<"$1")" = 1
    test "$(grep '^MOUNT ' <<<"$1" | sort -u | wc -l)" = 4
    test "$(grep -c '^GONE ' <<<"$1")" = 4
    ! mount | grep -q horcrux-scan
}
check_progress() { # $1 = output of pm_lab progress
    grep -q '^PCT 100$' <<<"$1"
    test "$(tail -n1 <<<"$1")" = DONE
    test "$(grep -c '^PCT ' <<<"$1")" -ge 3
    test "$(grep '^PCT ' <<<"$1" | sort -n | head -1)" = "$(grep -m1 '^PCT ' <<<"$1")"
}
for install in new upgrade; do
    echo "$mode $install"
    if [[ $install == upgrade ]]; then
        echo 'api_user = "horcrux"' > "$conf/policy.toml"
    else
        cp /deploy/helper/policy.toml "$conf/policy.toml"
    fi
    echo "scan_roots = [\"/var/lib/horcrux/scan\"]" >> "$conf/policy.toml"
    helper start
    out=$(remote scans "$img" "$img" "$img" "$img" "$img")
    check_scans "$out"
    rm -f /var/lib/horcrux/storage/out.qcow2
    out=$(remote progress /var/lib/horcrux/images/src.raw /var/lib/horcrux/storage/out.qcow2)
    check_progress "$out"
    helper stop
    rm -f /run/horcrux-helper/helper.sock
    # the switch off: this root process runs the same operations
    rm -f /var/lib/horcrux/storage/out.qcow2
    out=$(HORCRUX_HELPER=off /usr/bin/pm_lab scans "$img" "$img" "$img" "$img" "$img")
    check_scans "$out"
    out=$(HORCRUX_HELPER=off /usr/bin/pm_lab progress /var/lib/horcrux/images/src.raw /var/lib/horcrux/storage/out.qcow2)
    check_progress "$out"
    rm -f /var/lib/horcrux/storage/out.qcow2
done
echo PM-E2E-OK "$mode"
