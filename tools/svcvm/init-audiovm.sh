#!/bin/sh
# /init of the audio VM (initramfs). The HDA function is passed in by vfio; the agent mixes the streams the host relays and plays them.
# Nothing else runs here: no login, no shell on a console (the console is output only), no network, no capture. `hx_lab=1` on the kernel command line (set by the host's
# svcvm.toml `append`) only makes it print what it found.
mount -t proc proc /proc; mount -t sysfs sys /sys; mount -t devtmpfs dev /dev 2>/dev/null
CMD=$(cat /proc/cmdline)
LAB=$(echo "$CMD" | tr ' ' '\n' | sed -n 's/^hx_lab=//p' | head -1)
for i in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30; do [ -e /dev/snd/pcmC0D0p ] && break; sleep 1; done
[ -n "$LAB" ] && echo "OCCA|snd|cards=$(cat /proc/asound/cards 2>/dev/null | head -2 | tr '\n' ' ') pcm=$([ -e /dev/snd/pcmC0D0p ] && echo yes || echo no) capture-node-used=never"
# an HDA codec comes up with its output amplifiers muted: switch every PLAYBACK control on (never a capture, mic or input control: there is no capture path)
amixer -c0 scontrols 2>/dev/null | sed "s/^Simple mixer control '\(.*\)',[0-9]*$/\1/" | while read -r c; do
	case "$c" in *Capture*|*Mic*|*Input*|*Line*|*CD*|*Aux*|*Beep*) continue;; esac
	amixer -q -c0 sset "$c" 100% unmute 2>/dev/null
done
[ -n "$LAB" ] && amixer -c0 scontents 2>&1 | tr '\n' ' ' | sed 's/Simple mixer control/\nOCCA|mixer|/g' | head -20
hx-audio-agent
echo "OCCA|agent|exited"
poweroff -f
