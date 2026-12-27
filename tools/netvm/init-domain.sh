#!/bin/sh
# /init of a domain guest in the nested test (initramfs): DHCP from the net VM, fetch a page from the test harness through it, then count the frames it receives.
mount -t proc proc /proc; mount -t sysfs sys /sys; mount -t devtmpfs dev /dev 2>/dev/null
ip link set lo up
NIC=$(for d in /sys/class/net/*; do [ -e $d/device ] && basename $d; done | head -1)
ip link set $NIC up
echo "OCCD|domain-nic|$NIC $(cat /sys/class/net/$NIC/address)"
for t in 1 2 3 4 5 6 7 8; do
	udhcpc -i $NIC -s /udhcpc.script -q -n -t 3 >/dev/null 2>&1 && break
	sleep 1
done
echo "OCCD|address|$(ip -4 -o addr show $NIC | tr -s ' ' | cut -d' ' -f4)"
GW=$(ip route | sed -n 's/^default via \([0-9.]*\).*/\1/p')
echo "OCCD|gateway|$GW"
# reach the harness through the net VM, forever: one line per try, so an outage and its end are both visible without restarting this guest
PORT=$(cat /proc/cmdline | tr ' ' '\n' | sed -n 's/^hx_port=//p')
(while :; do
	if wget -q -T 4 -O /tmp/hello http://10.0.2.2:$PORT/hello 2>/dev/null; then echo "OCCD|reach|1 $(cat /tmp/hello)"; else echo "OCCD|reach|0"; rm -f /tmp/hello; fi
	sleep 3
done) &
(while :; do echo "OCCD|alive|$(cut -d' ' -f1 /proc/uptime)"; sleep 5; done) &
SN=$(cat /proc/cmdline | tr ' ' '\n' | sed -n 's/^hx_sniff=//p')
[ -n "$SN" ] && while :; do hx-inject sniff $NIC $SN; done
while :; do sleep 3600; done
