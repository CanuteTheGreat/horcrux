# Copyright 2026 Errant Solutions
# Distributed under the terms of the GNU General Public License v2

EAPI=8

inherit systemd

DESCRIPTION="Horcrux Occlumency: the net service VM supervisor (units, docs). Installing it changes nothing until horcrux netvm setup is run"
HOMEPAGE="https://github.com/CanuteTheGreat/horcrux"
S="${WORKDIR}"

# OPT-IN (docs/NETVM.md). The supervisor is `horcrux netvm run` (in the horcrux CLI); this package only carries its init scripts. Both units do nothing on a
# host with no /etc/horcrux/occlumency/netvm.toml, and neither is enabled by the package. The net VM image (kernel + initramfs) is a separate package
# built by the image CI; qemu with vhost-vsock, iproute2 (ip, bridge), nftables and util-linux/acl (the unprivileged launcher) are what it needs on the host.
LICENSE="MIT"
SLOT="0"
KEYWORDS="amd64"

RDEPEND="
	|| ( app-emulation/horcrux-bin app-emulation/horcrux )
	sys-apps/horcrux-occlumency
	app-emulation/qemu
	sys-apps/iproute2
	net-firewall/nftables
	sys-apps/util-linux[caps]
	sys-apps/acl
"

src_install() {
	newinitd "${FILESDIR}"/horcrux-netvm.initd horcrux-netvm
	systemd_dounit "${FILESDIR}"/horcrux-netvm.service
}

pkg_postinst() {
	elog "Net VM supervisor installed; nothing is enabled. See docs/NETVM.md. On an Occlumency host whose NIC the role has claimed:"
	elog "  horcrux netvm setup --nic <claimed pci address> [--update-proxy]"
	elog "  OpenRC: rc-update add horcrux-netvm default    systemd: systemctl enable --now horcrux-netvm"
}
