# Copyright 2026 Errant Solutions
# Distributed under the terms of the GNU General Public License v2

EAPI=8

inherit systemd

DESCRIPTION="Horcrux role: Occlumency (secure host: devices claimed by vfio-pci at boot, hardened sysctl, boot-time claim check)"
HOMEPAGE="https://github.com/CanuteTheGreat/horcrux"
S="${WORKDIR}"

# ROLE PACKAGE (docs/OCCLUMENCY.md, docs/design/occlumency-and-patronus-vm.md section 2). Installing it changes nothing by itself: the
# role takes effect only when /etc/horcrux/role.toml says role = "occlumency" and `horcrux role apply` wrote the claim list. With the
# role off nothing here is loaded (the dracut module is not part of any initramfs, the service exits at once, the sysctl file is
# only read by a role-on boot because the boot service applies it).
# Files: files/vfio-claim (the claim; runs from the initramfs and the boot service), files/dracut/* (module 90horcrux-vfio),
# files/horcrux-occlumency-boot (+ OpenRC script and systemd unit: init parity), files/90-horcrux-occlumency.sysctl.
LICENSE="MIT"
SLOT="0"
KEYWORDS="amd64"

RDEPEND="
	|| ( app-emulation/horcrux-bin app-emulation/horcrux )
	sys-apps/horcrux-be
	sys-kernel/dracut
	sys-kernel/horcrux-occlumency-kconfig
	sys-apps/kmod
	sys-apps/coreutils
"

src_install() {
	exeinto /usr/libexec/horcrux-occlumency
	doexe "${FILESDIR}"/vfio-claim
	newexe "${FILESDIR}"/horcrux-occlumency-boot boot
	doexe "${FILESDIR}"/horcrux-handover "${FILESDIR}"/horcrux-handover-test
	dosym ../libexec/horcrux-occlumency/horcrux-handover /usr/sbin/horcrux-handover

	exeinto /usr/lib/dracut/modules.d/90horcrux-vfio
	doexe "${FILESDIR}"/dracut/module-setup.sh
	insinto /usr/lib/dracut/modules.d/90horcrux-vfio
	doins "${FILESDIR}"/dracut/vfio-hook.sh

	# read by the boot service only when the role is on (it applies them itself): not in /etc/sysctl.d, so a role-off host never sees them
	insinto /usr/share/horcrux/occlumency
	doins "${FILESDIR}"/90-horcrux-occlumency.sysctl

	newinitd "${FILESDIR}"/horcrux-occlumency.initd horcrux-occlumency
	newinitd "${FILESDIR}"/horcrux-handover.initd horcrux-handover
	systemd_dounit "${FILESDIR}"/horcrux-occlumency.service
	systemd_dounit "${FILESDIR}"/horcrux-handover.service "${FILESDIR}"/horcrux-handover-revert.service
}

pkg_postinst() {
	elog "Occlumency role files installed; nothing is changed yet. On a FRESH install:"
	elog "  horcrux role preflight        # read-only: IOMMU groups, TPM, ZFS BE, self-cut risk"
	elog "  horcrux role apply --fresh-install --accept-network-loss   # snapshot, write claim list, rebuild initramfs; reboot is yours"
	elog "A claimed NIC leaves the host itself with no network; the net service VM (horcrux netvm setup, docs/NETVM.md) gives the domains theirs."
	elog "Enable the boot check:  OpenRC: rc-update add horcrux-occlumency boot   systemd: systemctl enable horcrux-occlumency"
}
