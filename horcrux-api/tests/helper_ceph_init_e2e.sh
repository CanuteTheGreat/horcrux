#!/bin/bash
# Run only inside the disposable Gentoo init container created by the lab (see helper_services_init_e2e.sh).
# The Ceph cluster, ceph-volume and the LVM tools are stand-ins that log what they were asked; init (systemd or OpenRC) is real.
set -euo pipefail
test -f /.dockerenv
test ! -e /etc/horcrux
mode=${1:?systemd or openrc}
useradd -U -M horcrux
install -d -m 755 /etc/horcrux/helper /var/log/horcrux /run/ceph-lab
conf=/etc/horcrux/helper
log=/run/ceph-lab/log
stub() { printf '#!/bin/sh\n%s\n' "$2" > "/usr/local/bin/$1"; chmod 755 "/usr/local/bin/$1"; }
stub ceph 'echo "ceph $*" >> /run/ceph-lab/log
case "$*" in
 "osd tree"*) echo "{\"nodes\":[{\"id\":3,\"name\":\"osd.3\",\"type\":\"osd\",\"status\":\"up\",\"reweight\":1.0,\"crush_weight\":1.0,\"pool_weights\":{}}]}";;
 "osd dump"*) if [ -e /run/ceph-lab/purged ]; then echo "{\"osds\":[],\"flags\":\"noout\"}"; else echo "{\"osds\":[{\"osd\":3,\"up\":0,\"in\":0}],\"flags\":\"\"}"; fi;;
 "osd pool ls"*) cat /run/ceph-lab/pools 2>/dev/null;;
 "osd pool create "*) echo "$4" >> /run/ceph-lab/pools;;
 "osd purge "*) touch /run/ceph-lab/purged;;
esac
exit 0'
stub ceph-volume 'echo "ceph-volume $*" >> /run/ceph-lab/log'
stub lvs 'echo "lvs $*" >> /run/ceph-lab/log
case "$*" in *vg_name*ceph-lab/osd-block-lab*) echo "  ceph-lab";; *lv_name*) echo "  osd-block-lab";; esac'
stub pvs 'echo "pvs $*" >> /run/ceph-lab/log; echo "  /dev/lab-pv"'
for t in lvremove vgremove pvremove wipefs; do stub $t "echo \"$t \$*\" >> /run/ceph-lab/log"; done
osd() { # a data directory of osd.3 whose block link names a ceph-volume volume
    rm -rf /var/lib/ceph/osd/ceph-3 /run/ceph-lab/purged /run/ceph-lab/pools "$log" /run/ceph-stops
    install -d -m 755 /var/lib/ceph/osd/ceph-3
    ln -s /dev/ceph-lab/osd-block-lab /var/lib/ceph/osd/ceph-3/block
    : > "$log"
    if [[ $mode == systemd ]]; then
        systemctl start ceph-osd@3.service
    else
        cat >/etc/init.d/ceph-osd.3 <<'UNIT'
#!/sbin/openrc-run
start() { return 0; }
stop() { echo stop 3 >> /run/ceph-stops; return 0; }
UNIT
        chmod 755 /etc/init.d/ceph-osd.3
        rc-service -D ceph-osd.3 start
    fi
}
if [[ $mode == systemd ]]; then
    cp /deploy/systemd/horcrux-helper.service /etc/systemd/system/
    cat > /etc/systemd/system/ceph-osd@.service <<'UNIT'
[Unit]
StartLimitIntervalSec=0
[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/bin/true
ExecStop=/bin/sh -c 'echo stop %i >> /run/ceph-stops'
UNIT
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
    runuser -u horcrux -- env HORCRUX_HELPER=on /usr/bin/ceph_lab "$@"
}
for install in new upgrade; do
    echo "$mode $install"
    osd
    if [[ $install == upgrade ]]; then
        # a policy of an older version: no Ceph keys at all
        echo 'api_user = "horcrux"' > "$conf/policy.toml"
    else
        cp /deploy/helper/policy.toml "$conf/policy.toml"
    fi
    helper start
    remote deny
    test "$(grep -c -E ' (set|create|purge|zap)' "$log" || true)" = 0
    helper stop
    rm -f /run/horcrux-helper/helper.sock
    # the node owner switches the administration on and names the pool
    printf 'ceph_admin = true\nceph_pools = ["labpool"]\n' >> "$conf/policy.toml"
    helper start
    remote strict
    grep -q '^ceph osd set noout' "$log"
    grep -q '^ceph osd pool create labpool 8' "$log"
    ! grep -q 'otherpool' "$log"
    grep -q '^ceph osd purge 3 --yes-i-really-mean-it' "$log"
    if [[ $mode == systemd ]]; then
        grep -q '^ceph-volume lvm zap --osd-id 3 --destroy' "$log"
    else
        grep -q '^lvremove -f /dev/ceph-lab/osd-block-lab' "$log"
        grep -q '^vgremove -f ceph-lab' "$log"
        grep -q '^pvremove -f /dev/lab-pv' "$log"
        grep -q '^wipefs -a /dev/lab-pv' "$log"
    fi
    grep -q 'stop' /run/ceph-stops
    test ! -e /var/lib/ceph/osd/ceph-3
    helper stop
    rm -f /run/horcrux-helper/helper.sock
    # the switch off: the same flow in this process, no policy
    osd
    HORCRUX_HELPER=off /usr/bin/ceph_lab lax
    grep -q '^ceph osd pool create otherpool 8' "$log"
    test ! -e /var/lib/ceph/osd/ceph-3
done
echo CEPH-E2E-OK "$mode"
