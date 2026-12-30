#!/bin/sh
# normalize-fs-perms.sh [--check] <rootfs-dir>
# Image build gate: no directory or file under <root>/etc and <root>/usr is writable by group or others, and the directories every login depends on
# have their standard modes: / /etc /etc/ssh /usr 0755, /root 0700.
# Cause: the overlay layers (project/overlay, common/overlay, the app payload) come out of a git checkout, which keeps no directory modes, so they carry
# the build host's umask (0775 directories, 0664 files under a CI umask 002), and a Docker `COPY dir/ /` puts the mode of the copied directory onto the
# image's existing /etc, /usr, /usr/bin, /usr/lib ... (found 2026-12-30 on an installed system: /etc and /usr 0775, plus conf.d, init.d, profile.d, usr/bin, usr/lib,
# usr/share ... and 36 config files and init scripts 0664/0775). sshd refuses certificate logins when /etc is group-writable.
# Entries with the sticky bit, and directories with the setgid bit (a deliberate shared-group directory), are left alone; so are symlinks (chmod would follow them).
# --check changes nothing and exits 1 (listing the first offenders) when something is still wrong.
set -eu
check=0
[ "${1:-}" = "--check" ] && { check=1; shift; }
root=${1:?usage: normalize-fs-perms.sh [--check] <rootfs-dir>}
root=${root%/}
[ -d "$root/" ] || { echo "normalize-fs-perms: no $root"; exit 2; }

# offenders: group/other-writable, not a symlink, not sticky, not a setgid directory, not a setuid/setgid file
offenders() {
	for t in etc usr; do
		[ -d "$root/$t" ] || continue
		find "$root/$t" ! -type l \( \( -type d ! -perm -2000 \) -o \( -type f ! -perm /6000 \) \) ! -perm -1000 -perm /022 -print
	done
}
bad_named() {
	for d in "" /etc /etc/ssh /usr; do
		[ -d "$root$d/" ] || continue
		m=$(stat -c %a "$root$d/"); case "$m" in 755|0755) ;; *) echo "$root$d $m (want 0755)";; esac
	done
	if [ -d "$root/root" ]; then m=$(stat -c %a "$root/root"); case "$m" in 700|0700) ;; *) echo "$root/root $m (want 0700)";; esac; fi
}

if [ "$check" = 1 ]; then
	n=$( { offenders; bad_named; } | wc -l)
	if [ "$n" -ne 0 ]; then
		echo "normalize-fs-perms: $n entries are not as they must be, first ones:" >&2
		{ offenders; bad_named; } | head -20 >&2
		exit 1
	fi
	echo "normalize-fs-perms: modes ok under ${root:-/}"
	exit 0
fi

n=$(offenders | wc -l)
offenders | while IFS= read -r p; do chmod go-w "$p"; done
chmod 0755 "$root/" "$root/etc" "$root/usr"
[ ! -d "$root/etc/ssh" ] || chmod 0755 "$root/etc/ssh"
[ ! -d "$root/root" ] || chmod 0700 "$root/root"
echo "normalize-fs-perms: fixed $n group/other-writable entries under /etc and /usr"
sh "$0" --check "${root:-/}"
