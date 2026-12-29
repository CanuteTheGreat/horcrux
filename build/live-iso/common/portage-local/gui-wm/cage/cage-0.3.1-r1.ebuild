# Copyright 2026 Errant Solutions
# Local ebuild: Cage (Wayland kiosk compositor) is not in the Gentoo tree.
EAPI=8
inherit meson

DESCRIPTION="Wayland kiosk: runs a single application fullscreen (live installer GUI)"
HOMEPAGE="https://github.com/cage-kiosk/cage"
SRC_URI="https://github.com/cage-kiosk/cage/archive/refs/tags/v${PV}.tar.gz -> ${P}.tar.gz"

LICENSE="MIT"
SLOT="0"
KEYWORDS="amd64 arm64 ~riscv"

RDEPEND="
	dev-libs/wayland
	gui-libs/wlroots:0.20[session]
	x11-libs/libxkbcommon
"
DEPEND="${RDEPEND}
	dev-libs/wayland-protocols
"
BDEPEND="
	dev-util/wayland-scanner
	virtual/pkgconfig
"

src_prepare() {
	default
	# No XWayland in the kiosk. meson.build takes have_xwayland from wlroots' pkg-config file, so a cage built against a wlroots WITH
	# xwayland (the amd64 desktop lanes: USE X) calls wlr_xwayland_* and then fails to start on the image's wlroots (USE -X):
	#   cage: symbol lookup error: cage: undefined symbol: wlr_xwayland_surface_override_redirect_wants_focus
	# (Horcrux nightly 67544: the graphical installer never showed its first page). A binary package of cage carries no record of that
	# wlroots flag, so portage reuses it. Built without xwayland it runs on a wlroots with or without it.
	grep -q '^have_xwayland = ' meson.build || die "cage meson.build changed: have_xwayland line not found"
	sed -i 's/^have_xwayland = .*/have_xwayland = false/' meson.build || die
}
