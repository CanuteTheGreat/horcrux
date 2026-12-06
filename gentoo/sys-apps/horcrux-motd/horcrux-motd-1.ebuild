# Copyright 2026 Errant Solutions
# Distributed under the terms of the GNU General Public License v2

EAPI=8

DESCRIPTION="Horcrux installed-host login text: dynamic motd from real facts, pre-login authorized-use banner (sshd Banner drop-in + console issue.d)"
HOMEPAGE="https://github.com/CanuteTheGreat/horcrux"
S="${WORKDIR}"

LICENSE="MIT"
SLOT="0"
KEYWORDS="amd64 arm64"

# Why: installed hosts showed the LIVE medium's /etc/motd ("root is passwordless here, sshd is OFF, Install to disk: live-installer") because the
# installer unpacks the live image. The live session now puts its own motd/issue in RAM at boot (live-installer init script); the image and every
# installed host carry only this package's text.
#   /usr/libexec/horcrux-motd              generator: hostname, version, role, web UI URL, help pointer (read from the running system at each login)
#   /etc/profile.d/horcrux-motd.sh         prints it once per interactive login shell (console + ssh); init-neutral, no service
#   /etc/issue.net + sshd_config.d drop-in pre-login ssh Banner (sshd: first value wins, nothing else sets Banner)
#   /etc/issue.d/50-horcrux-authorized.issue  the same notice on the console login (agetty reads issue.d; baselayout's /etc/issue stays untouched)
# pkg_postinst removes a stale /etc/motd that is the live-medium text or the old static installer text (never a motd the administrator wrote).
RDEPEND="
	>=net-misc/openssh-10.0
	sys-apps/iproute2
	sys-apps/util-linux
"

src_install() {
	exeinto /usr/libexec
	doexe "${FILESDIR}"/horcrux-motd
	insinto /etc/profile.d
	doins "${FILESDIR}"/horcrux-motd.sh
	insinto /etc
	doins "${FILESDIR}"/issue.net
	insinto /etc/ssh/sshd_config.d
	newins "${FILESDIR}"/20-horcrux-banner.conf 20-horcrux-banner.conf
	insinto /etc/issue.d
	newins "${FILESDIR}"/issue.net 50-horcrux-authorized.issue
}

pkg_postinst() {
	local m=${EROOT}/etc/motd
	if [[ -f ${m} ]] && grep -qE 'Install to disk *: *live-installer|root is passwordless here|^ +Web UI : .*<this-ip>' "${m}"; then
		einfo "removing the stale ${m} (live-medium / static installer text); the login message is now /usr/libexec/horcrux-motd"
		rm -f "${m}"
	fi
	elog "sshd reads the Banner drop-in on reload: rc-service sshd reload (OpenRC) / systemctl reload sshd (systemd); sessions already open are unaffected."
}
