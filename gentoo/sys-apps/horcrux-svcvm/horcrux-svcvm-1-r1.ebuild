# Copyright 2026 Errant Solutions
# Distributed under the terms of the GNU General Public License v2

EAPI=8

inherit systemd

DESCRIPTION="Horcrux Occlumency: the USB VM and audio VM supervisor (units, docs). Installing it changes nothing until horcrux svcvm setup is run"
HOMEPAGE="https://github.com/CanuteTheGreat/horcrux"
S="${WORKDIR}"

# OPT-IN (docs/OCCLUMENCY-USB-AUDIO.md). The supervisor is `horcrux svcvm run` (in the horcrux CLI); this package only carries its init scripts. Both units do nothing on a
# host with no /etc/horcrux/occlumency/svcvm.toml, and neither is enabled by the package: a host that updates to it keeps its own USB and sound exactly as before.
# The VM images (guest kernel + initramfs) are a separate package built by the image CI; qemu with vhost-vsock and util-linux/acl (the unprivileged launcher) are what it needs.
LICENSE="MIT"
SLOT="0"
KEYWORDS="amd64"

RDEPEND="
	|| ( app-emulation/horcrux-bin app-emulation/horcrux )
	sys-apps/horcrux-occlumency
	sys-apps/horcrux-usbvm-image
	sys-apps/horcrux-audiovm-image
	sec-keys/openpgp-keys-errantsolutions
	app-emulation/qemu
	sys-apps/util-linux
	sys-apps/acl
"

src_install() {
	newinitd "${FILESDIR}"/horcrux-svcvm.initd horcrux-svcvm
	systemd_dounit "${FILESDIR}"/horcrux-svcvm.service
}

pkg_postinst() {
	elog "USB VM and audio VM supervisor installed; nothing is enabled and this host's USB and sound are untouched. See docs/OCCLUMENCY-USB-AUDIO.md."
	elog "On an Occlumency host whose USB controller / sound card the role has claimed:"
	elog "  horcrux svcvm setup --usb <claimed pci address> --audio <claimed pci address>"
	elog "  OpenRC: rc-update add horcrux-svcvm default    systemd: systemctl enable --now horcrux-svcvm"
}
