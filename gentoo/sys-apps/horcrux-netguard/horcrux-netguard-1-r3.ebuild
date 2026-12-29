# Copyright 2026 Errant Solutions
# Distributed under the terms of the GNU General Public License v2

EAPI=8

inherit systemd

DESCRIPTION="Horcrux management network guard: boot-time self-check and repair, last known good fallback, rollback timer, horcrux doctor"
HOMEPAGE="https://github.com/CanuteTheGreat/horcrux"
S="${WORKDIR}"

LICENSE="MIT"
SLOT="0"
KEYWORDS="amd64 arm64"

# Redundancy for getting a fresh node onto the network (owner 2026-12-18, after a user's two-NIC install came up on a self-assigned
# address). Every boot the guard verifies that the management address sits on the management NIC / bond / VLAN of
# /etc/horcrux/management-network.json (not a 169.254 address, not missing), that a default route and a name server work and that the web UI
# answers on that address. It repairs once (drops the self-assigned address, renames NICs back by their pinned MAC address, re-applies the record,
# restarts horcrux-api, last resort: the last known good configuration) and otherwise writes a plain notice to the console, /etc/issue.d and the
# system log with the exact fix. Works the same on OpenRC and systemd; reaches installed hosts through a normal emerge (horcrux-core depends on it).
RDEPEND="
	dev-lang/python
	sys-apps/iproute2
	sys-apps/util-linux
	|| ( sys-apps/openrc sys-apps/systemd )
"

src_install() {
	dosbin "${FILESDIR}"/horcrux-netguard
	newinitd "${FILESDIR}"/horcrux-netguard.initd horcrux-netguard
	systemd_dounit "${FILESDIR}"/horcrux-netguard.service
	# -r3: the enable link is part of the package (/usr/lib/systemd/system/multi-user.target.wants/). systemd_enable_service only works in
	# src_install (it is dosym into ${ED}); in pkg_postinst, where -1 to -1-r2 called it, it linked nothing, so no systemd host ever had the guard
	# enabled unless the installer's service list named it (mgmt-redundancy: unit file present, no link, "not active after 180s").
	# The link is in the package, so an `emerge` of -r3 over an installed host enables it too.
	systemd_enable_service multi-user.target horcrux-netguard.service
	keepdir /var/lib/horcrux/netguard
}

pkg_postinst() {
	# once for fresh and existing OpenRC hosts; later runlevel edits are kept (same pattern as horcrux-watchdog)
	local rl=${EROOT%/}/etc/runlevels/default
	if [[ -d ${rl} && ! -e ${EROOT%/}/var/lib/horcrux/netguard/openrc-enabled ]]; then
		if [[ -L ${rl}/horcrux-netguard ]] || ln -s /etc/init.d/horcrux-netguard "${rl}/horcrux-netguard"; then
			mkdir -p "${EROOT%/}/var/lib/horcrux/netguard" && touch "${EROOT%/}/var/lib/horcrux/netguard/openrc-enabled"
		fi
	fi
	elog "horcrux-netguard checks the management network at every boot. Check it now: horcrux doctor    Repair: horcrux doctor --repair"
	elog "Support bundle for the maintainers: horcrux doctor --bundle"
	# remember the working configuration of a host that is healthy right now (nothing runs during an image build)
	if [[ -z ${ROOT} ]] && grep -qv 'rd.live.image' /proc/cmdline 2>/dev/null; then
		"${EROOT%/}"/usr/sbin/horcrux-netguard boot --once >/dev/null 2>&1 || true
	fi
}
