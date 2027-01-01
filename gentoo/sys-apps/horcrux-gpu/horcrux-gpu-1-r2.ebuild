# Copyright 2026 Errant Solutions
# Distributed under the terms of the GNU General Public License v2

EAPI=8

DESCRIPTION="Horcrux graphics settings from the GPUs the machine really has (VIDEO_CARDS, binary-package-safe pins, VA-API generation); every install, headless included"
HOMEPAGE="https://github.com/CanuteTheGreat/horcrux"
S="${WORKDIR}"

# -r2 (2026-12-31, quiet post-sync hooks): effective_video_cards() asks portageq in a shell's environment; inside Portage's post-sync hook the environment holds the
#   VIDEO_CARDS Portage computed before this hook rewrote the settings, and an environment value wins over the files.
LICENSE="MIT"
SLOT="0"
KEYWORDS="amd64 arm64"

# Why: Portage's VIDEO_CARDS came from the profile ("amdgpu fbdev intel nouveau radeon radeonsi vesa dummy"), whatever the machine has. A laptop with an NVIDIA GPU
# therefore built hashcat, steam-launcher, gdm, mutter and davinci-resolve without NVIDIA support, and every machine-specific
# `VIDEO_CARDS:` line sat in a hand-written package.use file.
#   /usr/sbin/horcrux-gpu                              detect (PCI ids + bound driver: Intel, AMD, NVIDIA proprietary or nouveau, hybrids, virtual GPUs,
#                                                      none, vfio-pci passthrough) and apply; `check` is part of `horcrux doctor`
#   /etc/portage/package.use/00-horcrux-video-cards    exceptions with their reasons (hwloc, mutter)
#   /etc/portage/postsync.d/65-horcrux-gpu             re-evaluates after every tree sync, so a hardware change reaches the next update
# The written settings are generated, not package files: /etc/portage/profile/make.defaults (VIDEO_CARDS, a profile layer, so the administrator's
# make.conf and environment still win), package.use/00-horcrux-video-cards-detected, /var/lib/horcrux/gpu/state.json. The installer and first boot
# run it on the real machine; an image build (no booted init) writes nothing. Mode `off`: /etc/horcrux/gpu.conf.
RDEPEND="
	dev-lang/python
	sys-apps/portage
"

src_install() {
	dosbin "${FILESDIR}"/horcrux-gpu
	insinto /etc/portage/package.use
	newins "${FILESDIR}"/package.use 00-horcrux-video-cards
	exeinto /etc/portage/postsync.d
	newexe "${FILESDIR}"/postsync-gpu 65-horcrux-gpu
	keepdir /var/lib/horcrux/gpu
}

pkg_postinst() {
	# a booted installed system (the same test horcrux-core uses): the installer, first boot and the sync hook cover everything else
	if [[ -z ${ROOT} ]]; then
		local pid1; pid1=$(readlink /proc/1/exe 2>/dev/null)
		case ${pid1##*/} in
			init|openrc-init|systemd)
				local line
				while IFS= read -r line; do elog "${line}"; done < <("${EROOT%/}"/usr/sbin/horcrux-gpu apply 2>&1)
				;;
		esac
	fi
}
