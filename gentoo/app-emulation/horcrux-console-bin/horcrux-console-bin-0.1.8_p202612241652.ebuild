# Copyright 2026 Errant Solutions
# Distributed under the terms of the GNU General Public License v2

EAPI=8

inherit xdg

# Cut by .forgejo/workflows/console-desktop-release.yml (bump-console-bin.sh) for every published desktop
# client build: PV = <workspace version>_p<UTC build stamp>, SRC_URI = that build's own, never replaced, signed
# tarball on the GitHub release (the rolling `console-daily` release keeps the newest stamped tarballs next to the
# replaced-in-place daily names). A new build = a new, higher version, so `emerge -u` always sees it.
MY_PV=${PV%%_p*}

DESCRIPTION="Horcrux Console desktop client (prebuilt): VM consoles in a native window"
HOMEPAGE="https://horcrux.errant.solutions/ https://github.com/CanuteTheGreat/horcrux"
SRC_URI="
	amd64? ( https://github.com/CanuteTheGreat/horcrux/releases/download/console-daily/horcrux-console-${PV}-linux-x86_64.tar.gz )
	arm64? ( https://github.com/CanuteTheGreat/horcrux/releases/download/console-daily/horcrux-console-${PV}-linux-aarch64.tar.gz )
"
LICENSE="GPL-3+"
SLOT="0"
KEYWORDS="amd64 arm64"
RESTRICT="mirror strip"
QA_PREBUILT="usr/bin/horcrux-console"

# The desktop client links ALSA and loads the video decoder and window libraries at run time.
RDEPEND="
	!app-emulation/horcrux-console
	media-video/ffmpeg
	media-libs/alsa-lib
	sys-apps/usbredir
	x11-libs/libxkbcommon
	|| (
		( x11-libs/libX11 x11-libs/libXcursor x11-libs/libXi x11-libs/libXrandr x11-libs/libxkbcommon[X] )
		dev-libs/wayland
	)
"

src_unpack() {
	default
	mv "${WORKDIR}"/horcrux-console-"${MY_PV}"-linux-* "${WORKDIR}/${P}" || die "unexpected tarball layout"
}

src_install() {
	dobin bin/horcrux-console
	insinto /usr/share/horcrux-console
	doins share/horcrux-console/console.toml.example
	insinto /usr/share/applications
	doins share/applications/horcrux-console.desktop
	insinto /usr/share/icons
	doins -r share/icons/hicolor
	dodoc README
}

pkg_postinst() {
	xdg_pkg_postinst
	elog "Start Horcrux Console from the menu, or use \"Open in the desktop app\" on a VM's console page."
	elog "Check the decoder with: horcrux-console --self-test"
	elog "Gamepads are read from /dev/input: add the user to the 'input' group."
}
