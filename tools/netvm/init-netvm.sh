#!/bin/sh
# /init of the net VM image (initramfs, RAM only: no disk, no login, no getty, no password, no key, no secret). Output goes to the serial console, which the host
# keeps as a write-only log. One virtio NIC per zone (MAC from hx_zones=) plus the uplink = the card the host passed through (MAC not in the list).
mount -t proc proc /proc; mount -t sysfs sys /sys; mount -t devtmpfs dev /dev 2>/dev/null
echo "netvm: starting"
CMD=$(cat /proc/cmdline)
ZONES=""; HOSTILE=""; ADMIN=""; ADMIN_DEV=""; ADMIN_IP=""; VLAN=""
for w in $CMD; do
	case "$w" in
	hx_zones=*) ZONES=${w#hx_zones=} ;;
	hx_hostile=*) HOSTILE=${w#hx_hostile=} ;;
	hx_admin=*) ADMIN=${w#hx_admin=} ;;
	hx_vlan=*) VLAN=${w#hx_vlan=} ;;
	esac
done
[ -n "$HOSTILE" ] && . /hostile.sh   # present only in the CI test image
ifmac() { for d in /sys/class/net/*; do [ "$(cat $d/address 2>/dev/null)" = "$1" ] && basename $d; done; }
ip link set lo up
UPLINK=""
for d in /sys/class/net/*; do
	n=$(basename $d); [ -e $d/device ] || continue   # lo, sit0 and other stubs have no device behind them
	m=$(cat $d/address); case ";$ZONES;" in *"$m"*) ;; *) UPLINK=$n ;; esac
done
# the uplink may be a tagged VLAN: the card itself carries only tagged frames then
if [ -n "$UPLINK" ] && [ -n "$VLAN" ]; then ip link set $UPLINK up; ip link add link $UPLINK name v$VLAN type vlan id $VLAN && UPLINK=v$VLAN; fi
echo "netvm: uplink=$UPLINK"
if [ -n "$UPLINK" ]; then
	( ip link set $UPLINK up; echo "netvm: link up done" ) &
	sleep 6; echo "netvm: $(dmesg | tail -6 | tr '\n' '|')"
	echo "netvm: uplink $UPLINK $(cat /sys/class/net/$UPLINK/address) carrier=$(cat /sys/class/net/$UPLINK/carrier 2>&1)"
	( timeout 40 udhcpc -i $UPLINK -s /udhcpc.script -q -n -t 8 2>&1 | tail -3; echo "netvm: dhcp done" ) &
	i=0; while [ $i -lt 40 ]; do ip -4 -o addr show $UPLINK | grep -q inet && break; i=$((i+1)); sleep 1; done
	if ip -4 -o addr show $UPLINK | grep -q inet; then echo "netvm: uplink address $(ip -4 -o addr show $UPLINK | tr -s ' ' | cut -d' ' -f4)"; else echo "netvm: NO uplink address"; ip -s link show $UPLINK; dmesg | tail -15; fi
fi
echo 1 > /proc/sys/net/ipv4/ip_forward
echo 0 > /proc/sys/net/ipv4/conf/all/accept_redirects
i=0; NFT=""
OLDIFS=$IFS; IFS=';'
for z in $ZONES; do
	i=$((i+1)); name=${z%%:*}; mac=${z#*:}
	dev=$(ifmac $mac); [ -z "$dev" ] && continue
	ip addr add 10.99.$i.1/24 dev $dev; ip link set $dev up
	# the admin zone is the owner's way into the host: the host sits at .2 on it, nobody else lives there (no DHCP), and the uplink's ssh and API ports lead to it
	if [ "$name" = "$ADMIN" ]; then ADMIN_DEV=$dev; ADMIN_IP=10.99.$i.2; NFT="$NFT $dev"; continue; fi
	printf 'start 10.99.%s.100\nend 10.99.%s.200\ninterface %s\noption subnet 255.255.255.0\noption router 10.99.%s.1\noption dns 10.99.%s.1\nlease_file /tmp/leases.%s\npidfile /tmp/udhcpd.%s.pid\n' $i $i $dev $i $i $i $i > /tmp/udhcpd.$i.conf
	udhcpd /tmp/udhcpd.$i.conf &
	NFT="$NFT $dev"
done
IFS=$OLDIFS
# the net VM routes each zone to the uplink and NEVER between zones; the zone side may not open connections to the net VM itself except DHCP
{
	echo 'table inet hxnet {'
	echo ' chain nv_fwd { type filter hook forward priority 0; policy drop;'
	echo '  ct state established,related accept'
	for dev in $NFT; do echo "  iifname \"$dev\" oifname \"$UPLINK\" accept"; done
	[ -n "$ADMIN_DEV" ] && echo "  iifname \"$UPLINK\" oifname \"$ADMIN_DEV\" ip daddr $ADMIN_IP tcp dport { 22, 8006 } accept"
	echo ' }'
	echo ' chain nv_in { type filter hook input priority 0; policy drop;'
	echo '  iifname "lo" accept; ct state established,related accept'
	for dev in $NFT; do echo "  iifname \"$dev\" udp dport 67 accept"; echo "  iifname \"$dev\" icmp type echo-request accept"; done
	echo ' }'
	echo '}'
	echo 'table ip hxnat {'
	[ -n "$ADMIN_DEV" ] && echo " chain pre { type nat hook prerouting priority -100; policy accept; iifname \"$UPLINK\" tcp dport { 22, 8006 } dnat to $ADMIN_IP; }"
	echo ' chain post {'
	echo '  type nat hook postrouting priority 100; policy accept;'
	echo "  oifname \"$UPLINK\" masquerade"
	echo ' }'
	echo '}'
} > /tmp/rules.nft
nft -f /tmp/rules.nft && echo "netvm: firewall loaded"
[ -n "$HOSTILE" ] && hostile_run
/bin/hx-netvm-agent serve 4041 &
echo "netvm: ready"
while :; do sleep 3600; done
