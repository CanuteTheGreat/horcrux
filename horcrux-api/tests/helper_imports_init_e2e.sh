#!/bin/bash
# Run only inside the disposable Gentoo init container created by the lab (see helper_services_init_e2e.sh).
# `zfs`, `virsh`, `qemu-img` and `rbd` are logging stand-ins in /usr/local/bin (the tests need no pool, libvirt or cluster); the init
# system (systemd or OpenRC) and the helper daemon are real. What is proven: with the node's policy, adoption of Proxmox datasets, the
# libvirt cleanup and the RBD import are refused (and leave no tool call) until the owner lists the datasets; after an upgrade (a policy
# of an older version) the same; with the switch off the calls run as before without any policy.
set -euo pipefail
test -f /.dockerenv
test ! -e /etc/horcrux
mode=${1:?systemd or openrc}
useradd -U -M horcrux
install -d -m 755 /etc/horcrux/helper /var/log/horcrux /run/imp-lab /srv
conf=/etc/horcrux/helper
log=/run/imp-lab/log
echo qcow2 > /srv/imp-src.qcow2
chmod 755 /srv /srv/imp-src.qcow2
cat > /usr/local/bin/zfs <<'EOT'
#!/bin/sh
echo "zfs $*" >> /run/imp-lab/log
for a; do last=$a; done
case "$*" in
 *"-o value type"*) echo filesystem;;
 *"-s local"*) printf 'compression\tlz4\nmountpoint\t/x\n';;
 *"name,value,source"*) printf '%s\t1\tlocal\n' "$last";;
 *"name,type,mounted"*) printf '%s\tfilesystem\tno\n' "$last";;
esac
exit 0
EOT
cat > /usr/local/bin/virsh <<'EOT'
#!/bin/sh
echo "virsh $*" >> /run/imp-lab/log
case "$3" in domstate) if [ -e /run/imp-lab/running ]; then echo running; else echo "shut off"; fi;; esac
exit 0
EOT
for t in qemu-img rbd; do
    printf '#!/bin/sh\necho "%s $*" >> /run/imp-lab/log\nexit 0\n' "$t" > /usr/local/bin/$t
done
chmod 755 /usr/local/bin/zfs /usr/local/bin/virsh /usr/local/bin/qemu-img /usr/local/bin/rbd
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
    runuser -u horcrux -- env HORCRUX_HELPER=on /usr/bin/imports_lab "$@"
}
reset() { : > "$log"; rm -f /run/imp-lab/running; }
for install in new upgrade; do
    echo "$mode $install"
    reset
    if [[ $install == upgrade ]]; then
        echo 'api_user = "horcrux"' > "$conf/policy.toml"
    else
        cp /deploy/helper/policy.toml "$conf/policy.toml"
    fi
    helper start
    # a domain that runs, and nothing listed: every call refused, no tool call at all except the domain's state
    touch /run/imp-lab/running
    remote deny
    ! grep -Eq '^(zfs|rbd|qemu-img) ' "$log"
    ! grep -q undefine "$log"
    helper stop
    rm -f /run/horcrux-helper/helper.sock
    # the owner lists the datasets and the pool
    printf 'zfs_roots = ["tank/hx"]\nadopt_sources = ["rpool/data"]\nceph_pools = ["vmpool"]\n' >> "$conf/policy.toml"
    reset
    helper start
    remote allow
    grep -q 'zfs clone -o horcrux:guest=g1 -o horcrux:managed=1 -o mountpoint=none -o compression=lz4 -- rpool/data/vm-1-disk-0@s tank/hx/g1' "$log"
    grep -q 'zfs destroy -- tank/hx/g1' "$log"
    grep -q 'virsh -c qemu:///system undefine vm1 --keep-nvram --keep-tpm' "$log"
    ! grep -q 'ROOT' "$log"
    ! grep -q 'tank/other' "$log"
    # the RBD import needs a managed image
    : > "$log"
    remote rbd 2>/dev/null && echo "rbd import ran on an image the helper did not make" && exit 1
    ! grep -Eq '^(rbd resize|qemu-img)' "$log"
    helper stop
    rm -f /run/horcrux-helper/helper.sock
    # the switch off: the same calls in this process, no policy
    reset
    HORCRUX_HELPER=off /usr/bin/imports_lab direct
    grep -q 'zfs clone ' "$log"
    grep -q 'zfs destroy ' "$log"
    grep -q 'qemu-img convert -n -f qcow2 -O raw /srv/imp-src.qcow2 rbd:vmpool/img1' "$log"
    grep -q 'virsh -c qemu:///system undefine vm1' "$log"
done
echo IMPORTS-E2E-OK "$mode"
