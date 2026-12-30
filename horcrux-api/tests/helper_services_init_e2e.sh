#!/bin/bash
# Run only inside the disposable Gentoo init container created by the lab.
set -euo pipefail
test -f /.dockerenv
test ! -e /etc/horcrux
mode=${1:?systemd or openrc}
useradd -U -M horcrux
install -d -m 755 /etc/horcrux/helper /var/log/horcrux
conf=/etc/horcrux/helper
printf '[lab]\nagent="libvirt"\naddress="lab-vm"\n' > "$conf/fence.toml"
chmod 600 "$conf/fence.toml"
if [[ $mode == systemd ]]; then
    cp /deploy/systemd/horcrux-helper.service /etc/systemd/system/
    cat > /etc/systemd/system/corosync.service <<'UNIT'
[Unit]
StartLimitIntervalSec=0
[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/bin/sh -c 'echo start >> /run/starts'
UNIT
    systemctl daemon-reload
    helper() { systemctl "$1" horcrux-helper; }
elif [[ $mode == openrc ]]; then
    mkdir -p /run/openrc
    touch /run/openrc/softlevel
    install -m755 /deploy/openrc/horcrux-helper /etc/init.d/horcrux-helper
    cat >/etc/init.d/corosync <<'UNIT'
#!/sbin/openrc-run
start() { echo start >> /run/starts; }
stop() { return 0; }
UNIT
    chmod 755 /etc/init.d/corosync
    helper() { rc-service -D horcrux-helper "$1"; }
else exit 2; fi
# network family: a bridge, fake DHCP/management/rollback tools that log their calls
mkdir -p /run/net-lab
ip link add hxbr0 type bridge
cat > /usr/sbin/dnsmasq <<'TOOL'
#!/bin/bash
echo "$@" >> /run/net-lab/dnsmasq.log
conf="${1#--conf-file=}"
pidfile=$(sed -n 's/^pid-file=//p' "$conf")
cp "$conf" /run/net-lab/dnsmasq.conf
( exec -a dnsmasq sh -c 'echo $$ > "$0"; sleep 600; exit 0' "$pidfile" "$@" ) >/dev/null 2>&1 &
for _ in 1 2 3 4 5 6 7 8 9 10; do [ -s "$pidfile" ] && exit 0; sleep 0.1; done
exit 1
TOOL
for t in /usr/bin/console-menu:mgmt /usr/sbin/horcrux-netguard:guard; do
    printf '#!/bin/sh\necho "$*" >> /run/net-lab/%s.log\ncat > /dev/null\necho "{\\"ok\\": true}"\n' "${t#*:}" > "${t%:*}"
done
chmod 755 /usr/sbin/dnsmasq /usr/bin/console-menu /usr/sbin/horcrux-netguard
lines() { if [[ -s /run/net-lab/$1.log ]]; then wc -l < /run/net-lab/$1.log; else echo 0; fi; }
remote() {
    for _ in {1..100}; do
        if [[ -S /run/horcrux-helper/helper.sock ]]; then break; fi
        sleep .1
    done
    runuser -u horcrux -- env HORCRUX_HELPER=on /usr/bin/service_lab "$@"
}
net_checks() {
    # switch on: refusals leave every fake log empty, then the operations run through the daemon
    rm -f /run/net-lab/*.log
    remote netdeny /var/lib/horcrux/dhcp
    test "$(lines dnsmasq)$(lines mgmt)$(lines guard)" = 000
    remote net /var/lib/horcrux/dhcp
    test "$(lines dnsmasq)$(lines mgmt)$(lines guard)" = 112
    grep -q 'dhcp-range=192.0.2.100,192.0.2.150,255.255.255.0,12h' /run/net-lab/dnsmasq.conf
    ! grep -qE 'conf-dir|dhcp-script|^user=' /run/net-lab/dnsmasq.conf
    test ! -e /var/lib/horcrux/dhcp/hxbr0.pid
    # switch off: the same operations in this process, in a directory of its own
    rm -f /run/net-lab/*.log
    HORCRUX_HELPER=off /usr/bin/service_lab net /run/net-lab/dhcp-off
    test "$(lines dnsmasq)$(lines mgmt)$(lines guard)" = 112
}
for install in new upgrade; do
    echo "$mode $install"
    : > /run/starts
    if [[ $install == upgrade ]]; then
        echo 'api_user = "horcrux"' > "$conf/policy.toml"
        helper start
        remote deny
        helper stop
        rm -f /run/horcrux-helper/helper.sock
        test ! -s /run/starts
    else
        cp /deploy/helper/policy.toml "$conf/policy.toml"
    fi
    HORCRUX_HELPER=off /usr/bin/service_lab
    echo 'services = ["corosync"]' >> "$conf/policy.toml"
    echo 'interface_addresses = ["hxbr0 192.0.2.1/24"]' >> "$conf/policy.toml"
    helper start
    remote
    net_checks
    helper stop
    rm -f /run/horcrux-helper/helper.sock
    HORCRUX_HELPER=off /usr/bin/service_lab
    test "$(wc -l < /run/starts)" = 3
done
