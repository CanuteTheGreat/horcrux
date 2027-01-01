#!/bin/bash
# make-l1-base.sh OUT.tar INIT (openrc|systemd): the part of the L1 "host" root filesystem that does not depend on the code under test: Debian (trixie, minbase) + qemu + the tools the
# supervisor shells out to. It is installed ONCE per recipe and saved (ci/svcvm-l1-base.sh puts it in the runner's image store, tools/vmtest/vmtest/imgstore.py: key = this file, the
# init and the day's Debian snapshot is NOT part of it, a weekly fresh run rewrites it); every run unpacks it into its own throw-away tree.
#   openrc:  the lab's own init is PID 1 (tools/svcvm/l1-init.sh), the supervisor is started by it.
#   systemd: real systemd is PID 1 (+ systemd-sysv, udev); make-l1.sh adds the packaged unit and a lab unit that runs l1-init.
set -euo pipefail
TAR=$(realpath -m "${1:?out.tar}"); INIT=${2:?openrc or systemd}
case "$INIT" in openrc|systemd) ;; *) echo "init must be openrc or systemd: $INIT" >&2; exit 2;; esac
SUDO=""; [ "$(id -u)" = 0 ] || SUDO=sudo
R=$(mktemp -d); trap '$SUDO rm -rf "$R"' EXIT
INC=qemu-system-x86,iproute2,acl,util-linux,procps,libvirt0,libpam0g,ca-certificates,kmod,bash,coreutils,gzip,grep,sed,gawk,python3-minimal
[ "$INIT" = systemd ] && INC=$INC,systemd,systemd-sysv,udev
$SUDO debootstrap --variant=minbase --include="$INC" trixie "$R" http://deb.debian.org/debian >/dev/null
if [ "$INIT" = systemd ]; then
	# nothing on this host logs in: no getty on any console (the serial console is the lab's report channel)
	for u in serial-getty@ttyS0.service getty@tty1.service console-getty.service getty.target; do $SUDO ln -sf /dev/null "$R/etc/systemd/system/$u"; done
fi
$SUDO tar cpf "$TAR" -C "$R" .
echo "L1 base ($INIT) -> $TAR ($(du -h "$TAR" | cut -f1))"
