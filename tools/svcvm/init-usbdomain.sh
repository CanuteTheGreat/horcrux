#!/bin/sh
# /init of the lab's USB-receiving domain (initramfs): starts hx-usb-domain (it only LISTENS; the host decides) and prints, when something changes, what this domain's
# kernel sees as USB storage: `OCCD|usbdev|sd=<n> <first bytes>`. hx_usbwrite=1 writes a marker to the first disk that appears (proves the write path).
mount -t proc proc /proc; mount -t sysfs sys /sys; mount -t devtmpfs dev /dev 2>/dev/null
CMD=$(cat /proc/cmdline)
opt() { echo "$CMD" | tr ' ' '\n' | sed -n "s/^$1=//p" | head -1; }
echo "OCCD|boot|usbdomain vhci=$([ -d /sys/devices/platform/vhci_hcd.0 ] && echo yes || echo no)"
hx-usb-domain 2>&1 &
W=$(opt hx_usbwrite); wrote=""; last=""
while :; do
	cur="sd=$(ls /sys/block 2>/dev/null | grep -c '^sd')"
	if [ -e /dev/sda ]; then
		cur="$cur size=$(cat /sys/block/sda/size 2>/dev/null) head=$(dd if=/dev/sda bs=16 count=1 2>/dev/null | tr -c 'A-Za-z0-9' '.')"
		if [ -n "$W" ] && [ -z "$wrote" ]; then
			printf 'DOMAIN-WROTE-THIS' | dd of=/dev/sda bs=1 seek=4096 conv=notrunc 2>/dev/null; sync; wrote=1
			echo "OCCD|usbdev|wrote"
		fi
	fi
	[ "$cur" != "$last" ] && echo "OCCD|usbdev|$cur" && last="$cur"
	sleep 1
done
