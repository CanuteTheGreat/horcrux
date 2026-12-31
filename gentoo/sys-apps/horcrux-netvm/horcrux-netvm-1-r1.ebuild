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
	sec-keys/openpgp-keys-errantsolutions
"

# The host pins the release key at /usr/share/horcrux/keys/release-signing.asc (crates/horcrux-netvm config default `update_proxy.trust_key`) and refuses to adopt
# an image without it (whole-path lab 2026-12-31: `horcrux netvm image adopt` -> "trust key ...: No such file or directory"). No package shipped that path.
src_install() {
	dodir /usr/share/horcrux/keys
	dosym ../../openpgp-keys/errantsolutions.asc /usr/share/horcrux/keys/release-signing.asc
	newinitd "${FILESDIR}"/horcrux-netvm.initd horcrux-netvm
	systemd_dounit "${FILESDIR}"/horcrux-netvm.service
}

pkg_postinst() {
	elog "Net VM supervisor installed; nothing is enabled. See docs/NETVM.md. On an Occlumency host whose NIC the role has claimed:"
	elog "  horcrux netvm setup --nic <claimed pci address> [--update-proxy]"
	elog "  OpenRC: rc-update add horcrux-netvm default    systemd: systemctl enable --now horcrux-netvm"
}
