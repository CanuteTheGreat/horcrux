#!/bin/bash
# Run only inside the disposable Gentoo init container created by the lab (see helper_services_init_e2e.sh).
# The kernel is real (a dummy uplink; bridge, VLAN, 802.1ad and VXLAN links in the container's network namespace); `ip` and `bridge`
# are wrappers that log what they were asked and run the real tool. init (systemd or OpenRC) is real.
set -euo pipefail
test -f /.dockerenv
test ! -e /etc/horcrux
mode=${1:?systemd or openrc}
useradd -U -M horcrux
install -d -m 755 /etc/horcrux/helper /var/log/horcrux /run/sdn-lab
conf=/etc/horcrux/helper
log=/run/sdn-lab/log
for t in ip bridge; do
    real=$(command -v $t)
    printf '#!/bin/sh\necho "%s $*" >> /run/sdn-lab/log\nexec %s "$@"\n' "$t" "$real" > /usr/local/bin/$t
    chmod 755 /usr/local/bin/$t
done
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
    runuser -u horcrux -- env HORCRUX_HELPER=on /usr/bin/sdn_lab "$@"
}
reset() { for l in vn1v10 qs200 vx7 vx8 vn1 vn2 other; do ip link del "$l" 2>/dev/null || true; done; ip link del hxd0 2>/dev/null || true; ip link add hxd0 type dummy; ip link set hxd0 up; : > "$log"; }
vxlan_ok() { ip link add hxprobe type vxlan id 4000 dstport 4789 2>/dev/null && ip link del hxprobe; }
checks_flow() {
    test "$(cat /proc/sys/net/ipv6/conf/vn1/disable_ipv6)" = 1
    ip -d link show qs200 | grep -q '802.1ad'
    ip -d link show vn1v10 | grep -q 'vlan protocol 802.1Q id 10'
    test "$(cat /sys/class/net/vn1v10/mtu)" = 1400
    test "$(cat /sys/class/net/vn1v10/master/uevent | grep -c vn1)" -ge 1
    ip -4 addr show dev vn1 | grep -q '10.77.0.1/24'
    # the bridge was made down and only brought up by the last step
    ip -d link show vx7 | grep -q 'vxlan id 7'
    bridge fdb show dev vx7 | grep -q '00:00:00:00:00:00 dst 192.0.2.10'
    ! bridge fdb show dev vx7 | grep -q 'dst 192.0.2.9'
    test "$(cat /proc/sys/net/ipv4/ip_forward)" = 1
}
if ! vxlan_ok; then echo "SKIP: this kernel has no VXLAN"; exit 0; fi
ip link add hxd0 type dummy 2>/dev/null || { echo "SKIP: no dummy links"; exit 0; }
ip link del hxd0
for install in new upgrade; do
    echo "$mode $install"
    reset
    if [[ $install == upgrade ]]; then
        # a policy of an older version: no SDN key at all
        echo 'api_user = "horcrux"' > "$conf/policy.toml"
    else
        cp /deploy/helper/policy.toml "$conf/policy.toml"
    fi
    echo 0 > /proc/sys/net/ipv4/ip_forward
    helper start
    remote deny
    test ! -e /sys/class/net/vx7
    test "$(cat /proc/sys/net/ipv4/ip_forward)" = 0
    ! ip -4 addr show dev vn1 2>/dev/null | grep -q 10.77
    helper stop
    rm -f /run/horcrux-helper/helper.sock
    # the node owner lists the zone bridges
    echo 'sdn_bridges = ["vn*"]' >> "$conf/policy.toml"
    reset
    echo 0 > /proc/sys/net/ipv4/ip_forward
    helper start
    remote flow
    checks_flow
    remote refuse
    remote teardown
    test ! -e /sys/class/net/vx7
    helper stop
    rm -f /run/horcrux-helper/helper.sock
    # the switch off: the same flow in this process, no policy
    reset
    echo 0 > /proc/sys/net/ipv4/ip_forward
    HORCRUX_HELPER=off /usr/bin/sdn_lab flow
    checks_flow
    HORCRUX_HELPER=off /usr/bin/sdn_lab teardown
done
echo SDN-E2E-OK "$mode"
