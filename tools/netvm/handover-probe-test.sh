#!/bin/bash
# Run as root in a throw-away privileged container (own network namespace). Builds a fake LAN with `ip netns` and checks the verdicts of
# horcrux-handover-test: ok, wrong VLAN, no DHCP, gateway silent, no DNS, no link, no such NIC. Needs ip, dnsmasq, dhcpcd (or busybox udhcpc), ping, python3.
H=$(cd "$(dirname "$0")/../.." && pwd)/gentoo/sys-apps/horcrux-occlumency/files/horcrux-handover-test
fail=0
chk() { # name want got
	if [ "$2" = "$3" ]; then echo "ok - $1 -> $3"; else echo "FAIL - $1: wanted $2, got $3"; fail=1; fi; }
lan() { # vlan_of_server dhcp(1/0) icmp(1/0) dns(1/0, default 1: the DHCP answer names a resolver that answers)
	ip netns del srv 2>/dev/null; ip link del hxu0 2>/dev/null; pkill -x dnsmasq 2>/dev/null
	ip netns add srv; ip link add hxu0 type veth peer name hxs0; ip link set hxs0 netns srv; ip link set hxu0 up
	ip netns exec srv ip link set lo up; ip netns exec srv ip link set hxs0 up
	local dev=hxs0
	if [ -n "$1" ]; then ip netns exec srv ip link add link hxs0 name hxs0.$1 type vlan id $1; ip netns exec srv ip link set hxs0.$1 up; dev=hxs0.$1; fi
	ip netns exec srv ip addr add 10.77.0.1/24 dev $dev
	[ "$3" = 0 ] && ip netns exec srv sysctl -qw net.ipv4.icmp_echo_ignore_all=1
	[ "$2" = 1 ] && ip netns exec srv dnsmasq --interface=$dev --bind-interfaces --dhcp-range=10.77.0.50,10.77.0.60,2m --dhcp-option=3,10.77.0.1 --dhcp-option=6,10.77.0.1 $( [ "${4:-1}" = 0 ] && echo --port=5353 ) --address=/gentoo.org/10.77.0.9 --no-resolv --pid-file=/tmp/hxdn.pid --conf-file=/dev/null
	sleep 1
}
export HT_WAIT=5
lan "" 1 1;   chk "plain LAN, DHCP, gateway answers" ok "$(sh $H hxu0)"
lan 20 1 1;   chk "VLAN 20 on both sides" ok "$(sh $H hxu0 20)"
lan 20 1 1;   chk "WRONG VLAN (server 20, probe 30)" no-dhcp "$(sh $H hxu0 30)"
lan 20 1 1;   chk "wrong VLAN: probe untagged" no-dhcp "$(sh $H hxu0)"
lan "" 0 1;   chk "no DHCP server" no-dhcp "$(sh $H hxu0)"
lan "" 1 1 0; chk "DHCP and gateway work, the resolver does not answer" no-dns "$(sh $H hxu0)"
lan "" 1 1 0; chk "same LAN, DNS rehearsal switched off (a LAN with no resolver)" ok "$(HT_NO_DNS=1 sh $H hxu0)"
lan "" 1 0;   chk "DHCP works, gateway silent" gateway-unreachable "$(sh $H hxu0)"
lan "" 1 1;   ip link set hxu0 down; ip netns exec srv ip link set hxs0 down; chk "no link" no-link "$(sh $H hxu0)"
chk "no such NIC" no-such-nic "$(sh $H nope0)"
lan "" 1 1;   HT_GW=10.77.0.1 HT_DNS=10.77.0.1 HT_ADDR=10.77.0.99/24 sh $H hxu0 >/tmp/o; chk "static address and gateway" ok "$(cat /tmp/o)"
# the host's own NIC is untouched: no address, route or link change on hxu0, and the probe interface is gone afterwards
lan "" 1 1; snap() { { ip -o addr show hxu0; ip route; } | sed "s/ tentative//; s/ dadfailed//"; }; before=$(snap); sh $H hxu0 >/dev/null; after=$(snap)
chk "host NIC address and routes unchanged" "$before" "$after"; ip netns list | grep -q hxprobe && chk "probe namespace removed" gone left || chk "probe namespace removed" gone gone
ip netns del srv 2>/dev/null; pkill -x dnsmasq 2>/dev/null
exit $fail
