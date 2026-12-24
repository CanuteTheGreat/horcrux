# Copyright 2026 Errant Solutions
# Distributed under the terms of the GNU General Public License v2

EAPI=8

inherit systemd

DESCRIPTION="Idle gate for machines lent to automation: at home + on AC + nobody using it; guard freezes admitted work within seconds, agent account helper"
HOMEPAGE="https://github.com/CanuteTheGreat/horcrux"
S="${WORKDIR}"

LICENSE="MIT"
SLOT="0"
KEYWORDS="amd64 arm64"

# Opt-in: nothing pulls this in. Install it on a lent-out personal machine (laptop used by a person that also lends its idle hardware to a lab),
# set HOME_GW_IP/HOME_GW_MAC/HOME_NET_PREFIX in /etc/conf.d/horcrux-idle-guard, create the agent account with horcrux-idle-account, enable the guard.
# Work is admitted only through `sudo -n horcrux-idle-run --gate -- CMD` and lives in one cgroup (v2 freezer; SIGSTOP fallback), frozen by the guard when
# a user touches the machine, AC is unplugged or the machine leaves the home network; cancelled after FREEZE_MAX_S or a clock jump.
RDEPEND="
	app-admin/sudo
	dev-libs/glib
	sys-apps/gawk
	sys-apps/iproute2
	sys-apps/util-linux
	sys-process/procps
	net-misc/iputils
	x11-misc/xprintidle
	|| ( sys-auth/elogind sys-apps/systemd )
"

src_install() {
	exeinto /usr/libexec
	doexe "${FILESDIR}"/horcrux-idle-gate "${FILESDIR}"/horcrux-idle-guard
	dosbin "${FILESDIR}"/horcrux-idle-run "${FILESDIR}"/horcrux-idle-account
	keepdir /var/lib/horcrux-idle
	newinitd "${FILESDIR}"/horcrux-idle-guard.initd horcrux-idle-guard
	newconfd "${FILESDIR}"/horcrux-idle-guard.confd horcrux-idle-guard
	systemd_dounit "${FILESDIR}"/horcrux-idle-guard.service
	insinto /etc/sudoers.d
	newins "${FILESDIR}"/horcrux-idle-gate.sudoers horcrux-idle-gate
	fperms 0440 /etc/sudoers.d/horcrux-idle-gate
}

pkg_postinst() {
	# Setup steps: first install only (an update keeps the configuration and never enables or starts the guard).
	[[ -n ${REPLACING_VERSIONS} ]] && return 0
	local enable
	if [[ -d ${EROOT}/run/systemd/system ]] || ! [[ -x ${EROOT}/sbin/openrc ]]; then
		enable="systemctl enable --now horcrux-idle-guard"
	else
		enable="rc-update add horcrux-idle-guard default && rc-service horcrux-idle-guard start"
	fi
	elog "1. Set HOME_GW_IP, HOME_GW_MAC and HOME_NET_PREFIX in /etc/conf.d/horcrux-idle-guard (an unconfigured gate is never 'home')."
	elog "2. horcrux-idle-account NAME - < agent-public-key   (key-only ssh account, sudo -n only for horcrux-idle-run / horcrux-idle-gate)"
	elog "3. ${enable}"
	elog "Back-off by hand: sudo -n horcrux-idle-gate pause [HOURS] / resume. Check: sudo -n horcrux-idle-gate status"
}
