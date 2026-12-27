# Copyright 2026 Errant Solutions
# Distributed under the terms of the GNU General Public License v2

EAPI=8

inherit systemd

DESCRIPTION="Horcrux role: Occlumency policy between domains (boot service that puts the default-deny policy on the domain bridges)"
HOMEPAGE="https://github.com/CanuteTheGreat/horcrux"
S="${WORKDIR}"

# docs/OCCLUMENCY-POLICY.md. Installing it changes nothing by itself: the service runs `horcrux policy reapply`, which does nothing
# unless /etc/horcrux/role.toml says role = "occlumency". Enable it with the role: OpenRC `rc-update add horcrux-occlumency-policy default`,
# systemd `systemctl enable horcrux-occlumency-policy`.
LICENSE="MIT"
SLOT="0"
KEYWORDS="amd64"

RDEPEND="
	|| ( app-emulation/horcrux-bin app-emulation/horcrux )
	net-firewall/nftables
	sys-apps/horcrux-occlumency
"

src_install() {
	newinitd "${FILESDIR}"/horcrux-occlumency-policy.initd horcrux-occlumency-policy
	systemd_dounit "${FILESDIR}"/horcrux-occlumency-policy.service
	keepdir /etc/horcrux/occlumency
}
