#!/bin/sh
# /init of the PATRONUS-based net VM image (initramfs, RAM only: no disk, no login, no getty, no password, no key, no secret).
# What comes from Patronus' published packages: patronus-cli (renders and loads the firewall and NAT ruleset from its own store, `apply --phase firewall`),
# nftables, dnsmasq, iproute2, curl, busybox. What is ours here is only the glue below: bring the cards up, tell Patronus which card is the WAN and which
# are the LANs (one per network zone), start the DHCP server per zone, add the net VM's own zone guard, report on vsock.
# Output goes to the serial console, which the host keeps as a write-only log. One virtio NIC per zone (MAC from hx_zones=) plus the uplink.
export PATH=/usr/sbin:/usr/bin:/sbin:/bin
mount -t proc proc /proc; mount -t sysfs sys /sys; mount -t devtmpfs dev /dev 2>/dev/null; mount -t tmpfs tmpfs /tmp; mount -t tmpfs tmpfs /run
mkdir -p /var/lib/patronus /etc/patronus /var/run
echo "netvm: starting (patronus image $(cat /etc/hx-image-version 2>/dev/null))"
ZONES=""
for w in $(cat /proc/cmdline); do case "$w" in
	hx_zones=*) ZONES=${w#hx_zones=} ;;
	# an extra root CA (PEM, base64) for the agent's downloads: given by the HOST on the command line (the lab's update feed has a self-made certificate).
	# Only the host can set it; without it the system CA bundle is all the agent trusts.
	hx_feed_ca=*) mkdir -p /etc/ssl; echo "${w#hx_feed_ca=}" | base64 -d > /etc/ssl/lab-feed.pem 2>/dev/null ;;
esac; done
ifmac() { for d in /sys/class/net/*; do [ "$(cat $d/address 2>/dev/null)" = "$1" ] && basename $d; done; }
ip link set lo up
UPLINK=""
for d in /sys/class/net/*; do
	n=$(basename $d); [ -e $d/device ] || continue
	m=$(cat $d/address); case ";$ZONES;" in *"$m"*) ;; *) UPLINK=$n ;; esac
done
echo "netvm: uplink=$UPLINK"
if [ -n "$UPLINK" ]; then
	ip link set $UPLINK up
	( timeout 40 udhcpc -i $UPLINK -s /udhcpc.script -q -n -t 8 2>&1 | tail -3; echo "netvm: dhcp done" ) &
	i=0; while [ $i -lt 40 ]; do ip -4 -o addr show $UPLINK | grep -q inet && break; i=$((i+1)); sleep 1; done
	if ip -4 -o addr show $UPLINK | grep -q inet; then echo "netvm: uplink address $(ip -4 -o addr show $UPLINK | tr -s ' ' | cut -d' ' -f4)"; else echo "netvm: NO uplink address"; fi
fi
# the zone cards: static address 10.99.N.1/24, a DHCP range, collected for Patronus (LAN roles) and for the zone guard
i=0; LANS=""; DEVS=""
OLDIFS=$IFS; IFS=';'
: > /tmp/dnsmasq.conf
printf 'bind-interfaces\nport=0\nuser=nobody\ngroup=nobody\nleasefile-ro\ndhcp-leasefile=/tmp/dnsmasq.leases\nno-resolv\n' >> /tmp/dnsmasq.conf
for z in $ZONES; do
	i=$((i+1)); mac=${z#*:}
	dev=$(ifmac $mac); [ -z "$dev" ] && continue
	ip addr add 10.99.$i.1/24 dev $dev; ip link set $dev up
	printf 'interface=%s\ndhcp-range=%s,10.99.%s.100,10.99.%s.200,255.255.255.0,12h\ndhcp-option=%s,3,10.99.%s.1\ndhcp-option=%s,6,10.99.%s.1\n' "$dev" "$dev" $i $i "$dev" $i "$dev" $i >> /tmp/dnsmasq.conf
	LANS="$LANS${LANS:+, }\"$dev\""; DEVS="$DEVS $dev"
done
IFS=$OLDIFS
echo 1 > /proc/sys/net/ipv4/ip_forward
echo 0 > /proc/sys/net/ipv4/conf/all/accept_redirects
# Patronus renders and loads the router's firewall and NAT (masquerade out of the uplink, LANs may go out, nothing comes in)
printf '[network]\nwan_interface = "%s"\nlan_interfaces = [%s]\n' "$UPLINK" "$LANS" > /etc/patronus/patronus.toml
patronus-cli apply --phase firewall 2>&1 | grep -v ' INFO ' | tail -6
# the net VM's own zone guard (a separate table: Patronus' ruleset is not edited): a zone never talks to another zone, and may only ask this VM for DHCP and ping
{
	echo 'table inet hxnet_zones {'
	echo ' chain zone_fwd { type filter hook forward priority -10; policy accept;'
	for a in $DEVS; do for b in $DEVS; do [ "$a" != "$b" ] && echo "  iifname \"$a\" oifname \"$b\" drop"; done; done
	echo ' }'
	echo ' chain zone_in { type filter hook input priority -10; policy accept;'
	for a in $DEVS; do echo "  iifname \"$a\" udp dport 67 accept"; echo "  iifname \"$a\" icmp type echo-request accept"; echo "  iifname \"$a\" ct state established,related accept"; echo "  iifname \"$a\" drop"; done
	echo ' }'
	echo '}'
} > /tmp/zones.nft
nft -f /tmp/zones.nft && echo "netvm: zone guard loaded"
dnsmasq -C /tmp/dnsmasq.conf && echo "netvm: dhcp server up"
nft list table inet patronus >/dev/null 2>&1 && echo "netvm: firewall loaded (patronus)"
/bin/hx-netvm-agent serve 4041 &
echo "netvm: ready"
while :; do sleep 3600; done
