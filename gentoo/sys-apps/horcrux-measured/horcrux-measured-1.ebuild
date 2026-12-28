# Copyright 2026 Errant Solutions
# Distributed under the terms of the GNU General Public License v2

EAPI=8

inherit systemd

DESCRIPTION="Horcrux Occlumency: TPM-sealed unlock of an encrypted vault dataset (boot service, update hook). Installing it changes nothing until horcrux measured seal enable is run"
HOMEPAGE="https://github.com/CanuteTheGreat/horcrux"
S="${WORKDIR}"

# OPT-IN (docs/OCCLUMENCY-MEASURED.md). The program is `horcrux measured` (in the horcrux CLI, delivered by the normal update of app-emulation/horcrux-bin); this
# package carries what has to be a package: the init scripts, the kernel-install hook and the tools the CLI shells out to (tpm2-tools, zfs).
# Nothing is enabled, sealed, created or claimed by installing it. The unit does nothing on a host whose state directory has no enabled seal.
LICENSE="MIT"
SLOT="0"
KEYWORDS="amd64"

RDEPEND="
	|| ( app-emulation/horcrux-bin app-emulation/horcrux )
	app-crypt/tpm2-tools
	sys-apps/util-linux
	sys-fs/zfs
"

src_install() {
	exeinto /usr/libexec/horcrux-measured
	newexe "${FILESDIR}"/unlock-wrapper run
	newinitd "${FILESDIR}"/horcrux-measured-unlock.initd horcrux-measured-unlock
	systemd_dounit "${FILESDIR}"/horcrux-measured-unlock.service
	# runs after every kernel installation (installkernel): the unlock does not depend on the kernel, the hook checks that and SAYS so when it will not work
	exeinto /etc/kernel/postinst.d
	newexe "${FILESDIR}"/90-horcrux-measured.postinst 90-horcrux-measured
}

pkg_postinst() {
	elog "Measured boot installed; nothing is enabled, sealed or created. See docs/OCCLUMENCY-MEASURED.md. On a machine with a TPM 2.0:"
	elog "  horcrux measured preflight                       # read-only"
	elog "  horcrux measured seal enable --dataset rpool/horcrux-vault   # creates the encrypted vault, seals its key, prints the recovery key ONCE"
	elog "  horcrux measured attest status                   # what the TPM says about this boot"
	# an update of THIS package is the moment to check an existing seal; never fails the merge
	if [[ -x ${EROOT}/usr/libexec/horcrux-measured/run && -z ${ROOT} ]]; then
		"${EROOT}"/usr/libexec/horcrux-measured/run hook post-update || true
	fi
}
