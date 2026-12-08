#!/bin/bash
# write-stub.sh: write the Horcrux netinstall BOOT STUB image (read from STDIN) to a USB stick, refusing every other disk.
#
#   write-stub.sh check /dev/disk/by-id/usb-...                     guard only (exit 0 = this stick may be written)
#   write-stub.sh write /dev/disk/by-id/usb-... SIZE SHA256 < horcrux-netinstall-stub.img
#
# The stub is generic (no secret, no machine name): any 2 GB stick will do and a lost stub reveals nothing. Run as root on the
# machine the stick is plugged into; a remote caller passes this script as an argument, nothing is stored there:
#   ssh host "sudo -n bash -c \"\$(echo <base64 of this file> | base64 -d)\" write-stub write <by-id> SIZE SHA" < stub.img
# Guard = the lab answer-stick writer's (tools/answer-stick/write-stick.sh, duplicated so this file runs alone): a /dev/disk/by-id/
# link to a WHOLE removable USB disk <= 128 GB and >= the image, blank or carrying only our labels (ALLOWED_LABELS, incl. HXNETSTUB),
# re-checked right before dd; udisks is told to ignore it while writing (tmpfs rule). After dd: read-back sha256 must be SHA256
# and the first partition must be the FAT32 volume HXNETSTUB.
set -u
MAX_BYTES=$((128 * 1000 * 1000 * 1000))
ALLOWED_LABELS="HORCRUX_LIVE HORCRUX-ANSWERS HORCRUX-PROFILE EFIBOOT HXNETSTUB"
die() { echo "write-stub: REFUSED: $*" >&2; exit 3; }
log() { echo "write-stub: $*" >&2; }

guard() {   # guard <by-id path> [image size]; sets DEV, MODEL, SERIAL, BYTES
	local link=$1 need=${2:-0} name p lab fst
	case "$link" in /dev/disk/by-id/*) ;; *) die "$link is not a /dev/disk/by-id/ path";; esac
	[ -L "$link" ] || die "$link does not exist"
	DEV=$(readlink -f "$link"); name=${DEV#/dev/}
	case "$name" in sd[a-z]|sd[a-z][a-z]) ;; *) die "$DEV is not a whole SCSI/USB disk (sdX)";; esac
	[ -e "/sys/class/block/$name/partition" ] && die "$DEV is a partition"
	[ "$(cat /sys/class/block/$name/removable 2>/dev/null)" = 1 ] || die "$DEV is not removable (RM=0)"
	[ "$(lsblk -dno TRAN "$DEV" 2>/dev/null | tr -d ' ')" = usb ] || die "$DEV is not on the USB transport"
	BYTES=$(lsblk -bdno SIZE "$DEV" | tr -d ' ')
	[ "$BYTES" -gt 0 ] && [ "$BYTES" -le "$MAX_BYTES" ] || die "$DEV size $BYTES is not within 1..128 GB"
	[ "$BYTES" -ge "$need" ] || die "$DEV ($BYTES bytes) is smaller than the image ($need bytes)"
	MODEL=$(lsblk -dno VENDOR,MODEL "$DEV" | sed 's/  */ /g;s/^ //;s/ $//'); SERIAL=$(lsblk -dno SERIAL "$DEV" | tr -d ' ')
	# content: whole-disk signature (a raw file system or a partition table), then every partition
	local pt; pt=$(blkid -p -o value -s PTTYPE "$DEV" 2>/dev/null)
	fst=$(blkid -p -o value -s TYPE "$DEV" 2>/dev/null); lab=$(blkid -p -o value -s LABEL "$DEV" 2>/dev/null)
	LABELS_BEFORE=""
	if [ -n "$fst" ] && [ "$fst" != iso9660 ]; then die "$DEV holds a whole-disk $fst file system (label '${lab}')"; fi
	[ -n "$lab" ] && LABELS_BEFORE="$lab"
	[ "$fst" = iso9660 ] && { allowed "$lab" || die "$DEV is an ISO9660 image labelled '$lab', not ours"; }
	for p in $(lsblk -nrpo NAME "$DEV" | tail -n +2); do
		fst=$(blkid -p -o value -s TYPE "$p" 2>/dev/null); lab=$(blkid -p -o value -s LABEL "$p" 2>/dev/null)
		[ -z "$fst" ] && [ -z "$lab" ] && continue           # empty partition / unrecognised raw data inside our layout
		allowed "$lab" || die "$p holds $fst labelled '${lab}': not one of ours ($ALLOWED_LABELS)"
		LABELS_BEFORE="$LABELS_BEFORE ${lab}"
	done
	[ -z "$pt" ] && [ -z "$LABELS_BEFORE" ] && LABELS_BEFORE="(blank)"
	return 0
}
allowed() { local l; for l in $ALLOWED_LABELS; do [ "$1" = "$l" ] && return 0; done; return 1; }

unmount_all() {
	local p
	for p in $(lsblk -nrpo NAME "$DEV"); do
		if findmnt -rn -S "$p" >/dev/null 2>&1; then
			udisksctl unmount --no-user-interaction -b "$p" >/dev/null 2>&1 || umount "$p" || die "cannot unmount $p"
			log "unmounted $p"
		fi
	done
	findmnt -rn -S "$DEV" >/dev/null 2>&1 && die "$DEV is mounted"
	grep -q "^$DEV" /proc/swaps && die "$DEV is in use as swap"
	return 0
}

hide_from_desktop() {   # tmpfs udev rule (vanishes at reboot): udisks ignores the stick, so no automount and no notification
	mkdir -p /run/udev/rules.d
	printf 'ENV{ID_SERIAL_SHORT}=="%s", ENV{UDISKS_IGNORE}="1", ENV{UDISKS_AUTO}="0"\n' "$SERIAL" > /run/udev/rules.d/90-write-stub-hide.rules
	udevadm control --reload 2>/dev/null; return 0
}

cmd=${1:-}; link=${2:-}
[ "$(id -u)" = 0 ] || die "must run as root"
case "$cmd" in
check)
	guard "$link" 0
	log "OK $link -> $DEV model '$MODEL' serial $SERIAL size $BYTES labels: $LABELS_BEFORE"
	;;
write)
	size=${3:-}; want=${4:-}
	[[ "$size" =~ ^[0-9]+$ ]] && [ "$size" -gt 0 ] && [ "$size" -le $((64 * 1024 * 1024)) ] && [[ "$want" =~ ^[0-9a-f]{64}$ ]] \
		|| die "usage: write <by-id> SIZE(<=64 MiB) SHA256 < horcrux-netinstall-stub.img"
	guard "$link" "$size"
	log "target $link -> $DEV model '$MODEL' serial $SERIAL size $BYTES; before: $LABELS_BEFORE"
	[ "$SERIAL" ] && hide_from_desktop
	unmount_all
	guard "$link" "$size"           # again, right before dd (the device could have been swapped meanwhile)
	tmp=$(mktemp /run/write-stub.XXXXXX); chmod 600 "$tmp"
	head -c "$size" > "$tmp"
	inhash=$(sha256sum "$tmp" | cut -d' ' -f1)
	[ "$inhash" = "$want" ] || { rm -f "$tmp"; die "the image's sha256 $inhash is not the expected $want: nothing written"; }
	[ "$(blkid -p -o value -s LABEL -O 1048576 "$tmp" 2>/dev/null)" = HXNETSTUB ] || { rm -f "$tmp"; die "the image is not a netinstall stub (no HXNETSTUB volume at 1 MiB): nothing written"; }
	dd if="$tmp" of="$DEV" bs=4M oflag=direct conv=fsync status=none || { rm -f "$tmp"; die "dd failed"; }
	rm -f "$tmp"
	# whatever followed the image on the stick (an old, bigger image) is not ours to leave readable: clear the first MiB after it
	dd if=/dev/zero of="$DEV" bs=1M count=1 seek="$size" oflag=direct,seek_bytes conv=fsync status=none 2>/dev/null || true
	sync; blockdev --flushbufs "$DEV" 2>/dev/null
	back=$(dd if="$DEV" bs=4M iflag=direct,count_bytes count="$size" status=none | sha256sum | cut -d' ' -f1)
	[ "$back" = "$want" ] || die "read-back sha256 $back differs from $want"
	partprobe "$DEV" 2>/dev/null; udevadm settle 2>/dev/null
	lab=$(lsblk -nrpo NAME,LABEL "$DEV" | awk 'NR==2 {print $2}')
	[ "$lab" = HXNETSTUB ] || die "partition 1 of $DEV is labelled '$lab' after the write, not HXNETSTUB"
	log "WRITTEN boot stub ($size bytes) to $DEV ($MODEL, $SERIAL); read-back sha256 $back matches; volume HXNETSTUB"
	;;
*) die "usage: write-stub.sh check|write /dev/disk/by-id/... [SIZE SHA256]";;
esac
