#!/bin/bash
# build.sh usbvm|audiovm OUTDIR VERSION   -- run INSIDE a gentoo/stage3 container (amd64 openrc): the USB VM's or the audio VM's image from PUBLISHED packages.
#   The same assembly as the net VM's (tools/image/lib.sh): binary packages from the ctg binhost, nothing compiled but our own agent (one C file), the VM's own kernel
#   (HX_KERNEL, built from its profile in tools/kernel). What each VM has, and nothing else:
#     usbvm:   busybox built from the Gentoo source with ONLY the applets /init uses compiled in (`busybox --list` is exactly them; no getty, login, wget, nc in the binary) + hx-usb-agent. No sound, no network device, no disk, no login, no ssh, no key.
#     audiovm: busybox + alsa-utils' aplay, arecord and amixer (and alsa-lib's configuration) + hx-audio-agent. No USB, no network device, no disk, no login.
#   Both: RAM only, no getty, no shell on a console. Lab telemetry lines are printed only when the host puts hx_lab=1 on the kernel command line.
set -euo pipefail
ROLE=${1:?usbvm or audiovm}
HX_SRC=${HX_SRC:-$(cd "$(dirname "$0")/../../.." && pwd)}
. "$HX_SRC/tools/image/lib.sh"
hx_begin "${2:?outdir}" "${3:?version}" "$ROLE-image"
: "${HX_KERNEL:?the own kernel of the VM (HX_KERNEL) is part of its image}"
hx_binhost
case "$ROLE" in
usbvm)
	hx_busybox_only sh mount cat echo tr sed head sleep ls grep readlink basename poweroff
	hx_ownbin hx-usb-agent "$HX_SRC/tools/svcvm/usb-agent.c"
	cp "$HX_SRC/tools/svcvm/init-usbvm.sh" "$R/init" ;;
audiovm)
	hx_install media-sound/alsa-utils
	hx_busybox_only sh mount cat echo tr sed head sleep grep poweroff
	hx_copybin aplay arecord amixer
	mkdir -p "$R/usr/share"; cp -rL /usr/share/alsa "$R/usr/share/alsa"
	# the configuration of ALSA playback to an HDA codec (alsa.conf, cards, pcm): not the USB-audio use-case profiles (ucm2), the DSP firmware topologies, or the init/test samples
	rm -rf "$R/usr/share/alsa/ucm" "$R/usr/share/alsa/ucm2" "$R/usr/share/alsa/topology" "$R/usr/share/alsa/init" "$R/usr/share/alsa/speaker-test" "$R/usr/share/alsa/sndo-mixer.alisp"
	hx_ownbin hx-audio-agent "$HX_SRC/tools/svcvm/audio-agent.c"
	cp "$HX_SRC/tools/svcvm/init-audiovm.sh" "$R/init" ;;
*) echo "unknown role $ROLE" >&2; exit 2 ;;
esac
chmod 755 "$R/init"
# no account at all: nothing in the image logs in, so there is no passwd, no shadow, no shell for anyone
hx_pack
