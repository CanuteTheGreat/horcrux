# Copyright 2026 Errant Solutions
# Distributed under the terms of the GNU General Public License v2

EAPI=8

DESCRIPTION="Horcrux Occlumency role: hardened host kernel config fragment for sys-kernel/gentoo-kernel (dist-kernel)"
HOMEPAGE="https://github.com/CanuteTheGreat/horcrux"
S="${WORKDIR}"

# The fragment (files/occlumency.config) is the single source: `horcrux role preflight` compares the running kernel against the same
# text (crates/horcrux-convert embeds it), and a test fails when the two differ. dist-kernel merges /etc/kernel/config.d/*.config on the
# next `emerge -1 sys-kernel/gentoo-kernel`, in the NEW boot environment (horcrux-be), never into the running one.
# No dependency on the kernel on purpose (the surface-config rule: a config update must not force a source build).
LICENSE="MIT"
SLOT="0"
KEYWORDS="amd64"

RDEPEND="sys-kernel/dracut"

src_install() {
	insinto /etc/kernel/config.d
	newins "${FILESDIR}"/occlumency.config 90-horcrux-occlumency.config
	insinto /usr/share/horcrux/occlumency
	newins "${FILESDIR}"/occlumency.config kconfig.fragment
}
