#!/bin/bash
# pkg_postinst message rules, run against the real ebuild text (pkg_postinst is cut out of the file and run with stubbed elog/ver_test/use):
#   - first-install text is printed on a first install only (REPLACING_VERSIONS empty), never at an update;
#   - "how to start it" says nothing when the service is already enabled (OpenRC runlevel link or systemd wants link), and names only the
#     init system in use;
#   - an update never enables or disables the manager.
# Usage: gentoo/ci/check-postinst-messages.sh   (from the repo root)
set -u
root=$(cd "$(dirname "$0")/../.." && pwd)
fail=0
BIN=$root/gentoo/app-emulation/horcrux-bin/horcrux-bin-0.1.0.ebuild

# run_case <ebuild> <init: openrc|systemd> <enabled: yes|no> <replacing versions> [USE flags]  -> output in $OUT, state dir in $ER
run_case() {
	local eb=$1 init=$2 enabled=$3 repl=$4 flags=${5:-}
	ER=$(mktemp -d); OUT=$ER.out; : >"$OUT"
	mkdir -p "$ER"/etc/runlevels/default "$ER"/etc/systemd/system/multi-user.target.wants "$ER"/etc/init.d "$ER"/sbin "$ER"/run
	touch "$ER"/etc/init.d/horcrux-ha-fence "$ER"/etc/init.d/horcrux-guests
	if [ "$init" = systemd ]; then mkdir -p "$ER"/run/systemd/system; else printf '#!/bin/sh\n' >"$ER"/sbin/openrc; chmod +x "$ER"/sbin/openrc; fi
	if [ "$enabled" = yes ]; then
		for s in horcrux-api horcrux horcrux-guest-agent; do
			if [ "$init" = systemd ]; then ln -s /x "$ER/etc/systemd/system/multi-user.target.wants/$s.service"; else ln -s /x "$ER/etc/runlevels/default/$s"; fi
		done
	fi
	local fn; fn=$(awk '/^pkg_postinst\(\) \{/,/^\}$/' "$eb")
	(
		EROOT=$ER ROOT="" REPLACING_VERSIONS=$repl T=$ER PVR=0.1.0 PV=0.1.0 EPREFIX="" FLAGS=" $flags "
		elog() { printf '%s\n' "$*" >>"$OUT"; }
		ewarn() { :; }
		optfeature() { :; }
		use() { [[ $FLAGS == *" $1 "* ]]; }
		ver_test() { local a=$1 op=$2 b=$3; [ "$a" = "$b" ] && { [ "$op" = -eq ]; return; }
			local lo; lo=$(printf '%s\n%s\n' "$a" "$b" | sort -V | head -1)
			case $op in -lt) [ "$lo" = "$a" ];; -gt) [ "$lo" = "$b" ];; esac; }
		eval "$fn"
		pkg_postinst
	) >/dev/null 2>&1
}

expect() { # <name> <grep -E pattern> <yes|no>
	local has=no; grep -Eq -- "$2" "$OUT" && has=yes
	[ "$has" = "$3" ] || { echo "FAIL: $CASE: '$2' expected $3, got $has"; sed 's/^/    | /' "$OUT"; fail=1; }
}

for init in openrc systemd; do
	if [ $init = systemd ]; then on='systemctl enable --now libvirtd horcrux-api'; off='rc-update|rc-service'; else on='rc-update add horcrux-api default'; off='systemctl'; fi
	CASE="horcrux-bin first install, not enabled, $init"; run_case "$BIN" $init no ""
	expect x 'turned off' yes; expect x 'personal computer' yes; expect x "$on" yes; expect x "$off" no
	expect x 'Web UI login' yes; expect x 'MIGRATION' no
	[ ! -e "$ER/etc/runlevels/default/horcrux-api" ] || { echo "FAIL: $CASE enabled the manager"; fail=1; }
	CASE="horcrux-bin first install, enabled, $init"; run_case "$BIN" $init yes ""
	expect x 'turned off|NOT started|enable --now|rc-update add horcrux-api|rc-service horcrux-api' no; expect x 'Web UI login' yes
	CASE="horcrux-bin update, enabled, $init"; run_case "$BIN" $init yes "0.1.0_p202612231841"
	# (the fence/guests companions of an enabled manager may still be reported; nothing else)
	expect x 'turned off|NOT started|enable --now|rc-update|rc-service|Web UI login|MIGRATION|installed' no
	CASE="horcrux-bin update, not enabled, $init"; run_case "$BIN" $init no "0.1.0_p202612231841"
	[ ! -s "$OUT" ] || { echo "FAIL: $CASE printed text"; sed 's/^/    | /' "$OUT"; fail=1; }
	for l in "$ER"/etc/runlevels/default/horcrux-api "$ER"/etc/systemd/system/multi-user.target.wants/horcrux-api.service; do
		[ ! -e "$l" ] || { echo "FAIL: $CASE enabled the manager"; fail=1; }; done
	CASE="horcrux-bin update from a release before PAM logins, $init"; run_case "$BIN" $init no "0.1.0_p202611100000"
	expect x 'MIGRATION' yes; expect x 'Web UI login' yes; expect x 'turned off|NOT started' no
done

# the same rules for the other packages
chk() { # <ebuild> <flags> ; first-install shows the how-to for the init in use, update is silent
	local eb=$root/$1 flags=${2:-}
	for init in openrc systemd; do
		CASE="$1 first install, $init"; run_case "$eb" $init no "" "$flags"
		if [ $init = systemd ]; then expect x 'rc-update|rc-service' no; expect x 'systemctl' yes
		else expect x 'systemctl' no; expect x 'rc-update|rc-service' yes; fi
		CASE="$1 update, $init"; run_case "$eb" $init no "1" "$flags"
		[ ! -s "$OUT" ] || { echo "FAIL: $CASE printed text"; sed 's/^/    | /' "$OUT"; fail=1; }
	done
	CASE="$1 first install, already enabled"; run_case "$eb" openrc yes "" "$flags"
}
# the release bot bumps this ebuild's version on every agent release: take the one that is there
for eb in "$root"/gentoo/app-admin/rustinion-agent/rustinion-agent-*.ebuild; do chk "${eb#"$root"/}"; done
chk gentoo/sys-apps/horcrux-idle-gate/horcrux-idle-gate-1.ebuild
chk gentoo/app-emulation/horcrux-guest-tools/horcrux-guest-tools-9999.ebuild
CASE="guest-tools enabled"; run_case "$root/gentoo/app-emulation/horcrux-guest-tools/horcrux-guest-tools-9999.ebuild" openrc yes ""; expect x 'rc-update|systemctl' no

# source ebuild: the init system comes from USE=systemd
for eb in gentoo/app-emulation/horcrux/horcrux-0.1.0.ebuild gentoo/app-emulation/horcrux/horcrux-9999.ebuild deploy/gentoo/horcrux-0.1.0.ebuild deploy/gentoo/horcrux-9999.ebuild; do
	CASE="$eb first install openrc"; run_case "$root/$eb" openrc no "" "monitoring"; expect x 'rc-update add horcrux default' yes; expect x 'systemctl enable --now horcrux$' no
	CASE="$eb first install systemd"; run_case "$root/$eb" systemd no "" "systemd monitoring"; expect x 'systemctl enable --now horcrux$' yes; expect x 'rc-update add horcrux ' no
	CASE="$eb first install enabled"; run_case "$root/$eb" openrc yes "" "monitoring"; expect x 'Start service' no
	CASE="$eb update not enabled"; run_case "$root/$eb" openrc no "0.0.9" "monitoring"; expect x 'Start service|rc-update|systemctl|Web UI login' no
	CASE="$eb update enabled"; run_case "$root/$eb" systemd yes "0.0.9" "systemd"; expect x 'Start service|rc-update|systemctl enable' no
done
[ $fail = 0 ] && echo "postinst message checks: ok"
exit $fail
