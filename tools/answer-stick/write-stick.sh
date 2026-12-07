#!/bin/bash
# write-stick.sh: write an install-stick image (read from STDIN) to a USB stick, refusing every other disk.
#
#   write-stick.sh check  /dev/disk/by-id/usb-...            guard only (exit 0 = this stick may be written)
#   write-stick.sh write  /dev/disk/by-id/usb-... SIZE SHA256 MACHINE[,MACHINE...] [--multi-machine] < stick.img
#
# Run as root on the machine the stick is plugged into. The image is stdin, so a remote caller passes this script as an argument:
#   ssh host "sudo -n bash -c \"\$(echo <base64 of this file> | base64 -d)\" write-stick write <by-id> SIZE SHA" < stick.img
# (nothing is stored on that machine).
# Guard (re-checked immediately before dd): the path is a /dev/disk/by-id/ link to a WHOLE disk (not a partition) with
# removable=1, transport usb, size <= 128 GB and >= the image; its current content is blank (no partition table, no file system)
# or carries only our labels (ALLOWED_LABELS); anything else is refused. Mounted partitions of an allowed stick are unmounted first.
# While writing, a /run/udev rule (tmpfs, gone at reboot) sets UDISKS_IGNORE for the stick, so a desktop shows no mount/popup.
# After dd: the written region is read back with O_DIRECT and its sha256 compared with SHA256, and the answer volume's machines/
# entries (listed with debugfs, nothing mounted) must be exactly MACHINE[,...]. One machine per stick unless --multi-machine; on a
# mismatch the answer partition is zero-filled (it may hold another machine's passphrase) and the write fails.
set -u
MAX_BYTES=$((128 * 1000 * 1000 * 1000))
ALLOWED_LABELS="HORCRUX_LIVE HORCRUX-ANSWERS HORCRUX-PROFILE EFIBOOT"
die() { echo "write-stick: REFUSED: $*" >&2; exit 3; }
log() { echo "write-stick: $*" >&2; }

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
	printf 'ENV{ID_SERIAL_SHORT}=="%s", ENV{UDISKS_IGNORE}="1", ENV{UDISKS_AUTO}="0"\n' "$SERIAL" > /run/udev/rules.d/90-write-stick-hide.rules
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
	size=${3:-}; want=${4:-}; machines=${5:-}; multi=${6:-}
	[[ "$size" =~ ^[0-9]+$ ]] && [[ "$want" =~ ^[0-9a-f]{64}$ ]] && [[ "$machines" =~ ^[a-z0-9-]+(,[a-z0-9-]+)*$ ]] \
		|| die "usage: write <by-id> SIZE SHA256 MACHINE[,MACHINE...] [--multi-machine] < image"
	case "$multi" in ""|--multi-machine) ;; *) die "unknown option $multi";; esac
	[[ "$machines" == *,* ]] && [ "$multi" != --multi-machine ] && die "several machines ($machines): one machine per stick unless --multi-machine"
	command -v debugfs >/dev/null || die "debugfs (e2fsprogs) is needed to verify the answer volume"
	guard "$link" "$size"
	log "target $link -> $DEV model '$MODEL' serial $SERIAL size $BYTES; before: $LABELS_BEFORE"
	[ "$SERIAL" ] && hide_from_desktop
	unmount_all
	guard "$link" "$size"           # again, right before dd (the device could have been swapped meanwhile)
	rm -f /run/write-stick.in.sha
	got=$(head -c "$size" | tee >(sha256sum | cut -d' ' -f1 > /run/write-stick.in.sha) | dd of="$DEV" bs=4M iflag=fullblock oflag=direct conv=fsync status=none; echo rc=$?)
	for _ in $(seq 30); do [ -s /run/write-stick.in.sha ] && break; sleep 1; done   # the tee side hash finishes just after dd
	inhash=$(cat /run/write-stick.in.sha 2>/dev/null); rm -f /run/write-stick.in.sha
	[ "$got" = rc=0 ] || die "dd failed ($got)"
	[ "$inhash" = "$want" ] || die "the stream's sha256 $inhash is not the expected $want (the stick holds a broken image: rewrite it)"
	sync; blockdev --flushbufs "$DEV" 2>/dev/null
	back=$(dd if="$DEV" bs=4M iflag=direct,count_bytes count="$size" status=none | sha256sum | cut -d' ' -f1)
	[ "$back" = "$want" ] || die "read-back sha256 $back differs from $want"
	partprobe "$DEV" 2>/dev/null; udevadm settle 2>/dev/null
	ans=$(blkid -o device -t PARTLABEL=HORCRUX-ANSWERS "$DEV"* 2>/dev/null | head -1)
	[ -n "$ans" ] || ans=$(lsblk -nrpo NAME,LABEL "$DEV" | awk '$2 ~ /-ANSWERS$/ {print $1; exit}')
	[ -n "$ans" ] || die "no answer partition on $DEV after the write"
	got_m=$(debugfs -R "ls -p /machines" "$ans" 2>/dev/null | awk -F/ '$6 != "." && $6 != ".." && $6 != "" && $3 ~ /^04/ {print $6}' | sort | paste -sd,)
	want_m=$(echo "$machines" | tr , '\n' | sort | paste -sd,)
	if [ "$got_m" != "$want_m" ]; then
		dd if=/dev/zero of="$ans" bs=1M oflag=direct status=none 2>/dev/null; sync
		die "answer volume holds machines '$got_m', expected '$want_m': answer partition $ans zero-filled, rewrite with the right image"
	fi
	log "answer volume $ans holds exactly: $got_m"
	after=$(lsblk -nrpo LABEL "$DEV" | tr '\n' ' ')
	log "WRITTEN $size bytes to $DEV ($MODEL, $SERIAL); read-back sha256 $back matches; labels after: $after"
	;;
*) die "usage: write-stick.sh check|write /dev/disk/by-id/... [SIZE SHA256 MACHINE[,...] [--multi-machine]]";;
esac
