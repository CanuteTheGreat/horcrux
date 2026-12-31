#!/bin/bash
# Run only inside the disposable Gentoo init container created by the lab (see helper_services_init_e2e.sh).
# Proves, with the real init system (systemd or OpenRC) and the real helper daemon: the boot verbs of `service_control` act on the
# init system only for a unit on the node policy and never otherwise; `service_control_local` (any service by name) is refused by the
# daemon and served in the process of a root API (switch off) with the same effect on the init system as before.
set -euo pipefail
test -f /.dockerenv
test ! -e /etc/horcrux
mode=${1:?systemd or openrc}
useradd -U -M horcrux
install -d -m 755 /etc/horcrux/helper /var/log/horcrux /run/rest3
conf=/etc/horcrux/helper
if [[ $mode == systemd ]]; then
    cp /deploy/systemd/horcrux-helper.service /etc/systemd/system/
    for u in corosync pacemaker hxlab; do
        cat > /etc/systemd/system/$u.service <<UNIT
[Unit]
StartLimitIntervalSec=0
[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/bin/sh -c 'echo start >> /run/rest3/$u.starts'
[Install]
WantedBy=multi-user.target
UNIT
    done
    systemctl daemon-reload
    helper() { systemctl "$1" horcrux-helper; }
    enabled() { systemctl is-enabled "$1" >/dev/null 2>&1; }
elif [[ $mode == openrc ]]; then
    mkdir -p /run/openrc /etc/runlevels/default
    touch /run/openrc/softlevel
    install -m755 /deploy/openrc/horcrux-helper /etc/init.d/horcrux-helper
    for u in corosync pacemaker hxlab; do
        cat > /etc/init.d/$u <<UNIT
#!/sbin/openrc-run
start() { echo start >> /run/rest3/$u.starts; }
stop() { return 0; }
UNIT
        chmod 755 /etc/init.d/$u
    done
    helper() { rc-service -D horcrux-helper "$1"; }
    enabled() { test -L "/etc/runlevels/default/$1"; }
else exit 2; fi
remote() {
    for _ in {1..100}; do
        if [[ -S /run/horcrux-helper/helper.sock ]]; then break; fi
        sleep .1
    done
    runuser -u horcrux -- env HORCRUX_HELPER=on /usr/bin/rest3_lab "$@"
}
for install in new upgrade; do
    echo "$mode $install"
    rm -f /run/rest3/*.starts
    if [[ $install == upgrade ]]; then
        echo 'api_user = "horcrux"' > "$conf/policy.toml"
    else
        cp /deploy/helper/policy.toml "$conf/policy.toml"
    fi
    helper start
    # nothing listed: refused, the init system is untouched
    remote deny
    ! enabled corosync
    ! enabled hxlab
    test ! -e /run/rest3/hxlab.starts
    helper stop
    rm -f /run/horcrux-helper/helper.sock
    echo 'services = ["corosync"]' >> "$conf/policy.toml"
    helper start
    remote allow
    ! enabled corosync
    ! enabled pacemaker
    ! enabled hxlab
    test ! -e /run/rest3/hxlab.starts
    helper stop
    rm -f /run/horcrux-helper/helper.sock
    # the switch off: this process runs the operations, with no policy and any service name
    HORCRUX_HELPER=off /usr/bin/rest3_lab direct
    ! enabled corosync
    ! enabled hxlab
    test "$(wc -l < /run/rest3/hxlab.starts)" = 1
done
echo REST3-E2E-OK "$mode"
