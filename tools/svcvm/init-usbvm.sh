#!/bin/sh
# /init of the USB VM (initramfs). The kernel starts every device unauthorized; the host approves through hx-usb-agent (vsock 4300).
mount -t proc proc /proc; mount -t sysfs sys /sys; mount -t devtmpfs dev /dev 2>/dev/null
CMD=$(cat /proc/cmdline)
opt() { echo "$CMD" | tr ' ' '\n' | sed -n "s/^$1=//p" | head -1; }
LAB=$(opt hx_lab); HOSTILE=$(opt hx_hostile)
[ -n "$LAB" ] && echo "OCCU|boot|hostile=${HOSTILE:-none} authorized_default=$(cat /sys/module/usbcore/parameters/authorized_default 2>/dev/null)"
if [ -n "$LAB" ]; then
	# lab telemetry: one line per device whenever anything changes: the device's `authorized`, how many of its interfaces have a driver, and the input / disk
	# nodes of this VM. It is how the nested test sees whether the kernel in THIS VM bound a driver to a device the host did not approve.
	( last=""
	while :; do
		cur=""
		for d in /sys/bus/usb/devices/[0-9]*-[0-9]*; do
			case "$d" in *:*) continue;; esac
			[ -d "$d" ] || continue
			n=$(basename "$d"); a=$(cat "$d/authorized" 2>/dev/null); drv=0
			for i in "$d":*; do [ -e "$i/driver" ] && drv=$((drv+1)); done
			ia=""; for i in "$d":*; do [ -e "$i/authorized" ] && ia="$ia$(cat "$i/authorized")"; done
			cur="$cur$n serial=$(cat "$d/serial" 2>/dev/null) auth=$a bound=$drv ifauth=${ia:--};"
		done
		inp=$(for i in /sys/class/input/input*; do readlink -f "$i" 2>/dev/null; done | grep -c /usb); blk=$(ls /sys/block 2>/dev/null | grep -c '^sd')
		cur="$cur input=$inp sd=$blk"
		[ "$cur" != "$last" ] && echo "OCCU|state|$cur" && last="$cur"
		sleep 1
	done ) &
fi
case "$HOSTILE" in crash) echo "OCCU|hostile|crash: leaving"; poweroff -f;; esac
hx-usb-agent "${HOSTILE:-normal}"
echo "OCCU|agent|exited"
poweroff -f
