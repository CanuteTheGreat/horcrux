#!/bin/sh
# /init of the audio VM (initramfs). The HDA function is passed in by vfio; the agent mixes the streams the host relays and plays them.
mount -t proc proc /proc; mount -t sysfs sys /sys; mount -t devtmpfs dev /dev 2>/dev/null
CMD=$(cat /proc/cmdline)
LAB=$(echo "$CMD" | tr ' ' '\n' | sed -n 's/^hx_lab=//p' | head -1)
HOSTILE=$(echo "$CMD" | tr ' ' '\n' | sed -n 's/^hx_hostile=//p' | head -1)
for i in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30; do [ -e /dev/snd/pcmC0D0p ] && break; sleep 1; done
[ -n "$LAB" ] && echo "OCCA|snd|cards=$(cat /proc/asound/cards 2>/dev/null | head -2 | tr '\n' ' ') pcm=$([ -e /dev/snd/pcmC0D0p ] && echo yes || echo no) capture-node-used=never"
case "$HOSTILE" in crash) echo "OCCA|hostile|crash"; poweroff -f;; esac
hx-audio-agent
echo "OCCA|agent|exited"
poweroff -f
