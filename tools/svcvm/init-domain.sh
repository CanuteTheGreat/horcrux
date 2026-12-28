#!/bin/sh
# /init of a lab domain (initramfs): play a tone to the host's sound relay and, with hx_probe=PORT, check that a refused service is closed by the host. Then power off.
mount -t proc proc /proc; mount -t sysfs sys /sys; mount -t devtmpfs dev /dev 2>/dev/null
CMD=$(cat /proc/cmdline)
opt() { echo "$CMD" | tr ' ' '\n' | sed -n "s/^$1=//p" | head -1; }
F=$(opt hx_tone); S=$(opt hx_secs); P=$(opt hx_probe)
sleep 2
[ -n "$F" ] && hx-pcm "$F" "${S:-5}"
[ -n "$P" ] && hx-pcm probe "$P"
echo "OCCD|domain|finished"
poweroff -f
