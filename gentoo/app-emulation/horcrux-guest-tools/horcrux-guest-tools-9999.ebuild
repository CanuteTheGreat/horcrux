# Copyright 2026 Horcrux Contributors
# Distributed under the terms of the GNU General Public License v3

EAPI=8

inherit cargo desktop git-r3 linux-info systemd xdg

DESCRIPTION="Horcrux guest tools: in-guest capture/encode, input, clipboard and layout for Horcrux Console"
HOMEPAGE="https://github.com/CanuteTheGreat/horcrux"
EGIT_REPO_URI="https://github.com/CanuteTheGreat/horcrux.git"

LICENSE="GPL-3"
SLOT="0"
KEYWORDS=""
IUSE="cups vaapi X wayland"

# FFmpeg does the capture (kmsgrab/x11grab) and the encode (libx264,
# VA-API, NVENC); clipboard and layout use the session's own tools.
# On a Horcrux host the same agent serves the signed-in user's own desktop
# (Horcrux Console "this computer's desktop"): Wayland through the
# xdg-desktop-portal ScreenCast/RemoteDesktop portals and a PipeWire
# stream (USE=wayland links libpipewire), X11 through x11grab + XTEST with
# a consent dialog (zenity, kdialog or xmessage).
DEPEND="wayland? ( media-video/pipewire )"
RDEPEND="
	${DEPEND}
	media-video/ffmpeg[X?,drm,x264,opus,pulseaudio,vaapi?]
	X? (
		x11-misc/xclip x11-apps/xrandr
		|| ( gnome-extra/zenity kde-apps/kdialog x11-apps/xmessage )
	)
	wayland? ( gui-apps/wl-clipboard sys-apps/xdg-desktop-portal )
	cups? ( net-print/cups net-print/cups-filters )
"
# pipewire-sys generates its bindings with bindgen (libclang)
BDEPEND="
	virtual/rust
	wayland? ( llvm-core/clang virtual/pkgconfig )
"

CONFIG_CHECK="~INPUT_UINPUT ~VIRTIO_CONSOLE"

src_unpack() {
	git-r3_src_unpack
	cargo_live_src_unpack
}

src_compile() {
	local myfeatures=()
	use wayland && myfeatures+=( --features pipewire )
	cargo_src_compile -p horcrux-guest-tools "${myfeatures[@]}"
}

src_install() {
	dobin "$(cargo_target_dir)"/horcrux-guest-agent
	newinitd packaging/linux/horcrux-guest-agent.initd horcrux-guest-agent
	systemd_dounit packaging/linux/horcrux-guest-agent.service
	insinto /etc/horcrux
	newins packaging/linux/guest-tools.conf guest-tools.conf
	# a Horcrux host's own desktop: the agent of each graphical session
	# (systemd user unit, on for every user; XDG autostart for OpenRC /
	# elogind sessions; both exit at once without horcrux-api)
	systemd_douserunit packaging/linux/horcrux-console-agent.service
	dosym ../horcrux-console-agent.service \
		"$(systemd_get_userunitdir)"/graphical-session.target.wants/horcrux-console-agent.service
	insinto /etc/xdg/autostart
	doins packaging/linux/horcrux-console-agent.desktop
	domenu packaging/linux/org.horcrux.ConsoleAgent.desktop
	if use cups; then
		# the Horcrux Console printer: backend run as root, PDF PPD
		exeinto /usr/libexec/cups/backend
		exeopts -m0700
		doexe packaging/linux/print/horcrux
		insinto /usr/share/horcrux-guest-tools
		doins packaging/linux/print/horcrux-printer.ppd
	fi
}

pkg_postinst() {
	xdg_pkg_postinst
	elog "On a Horcrux host, each desktop session runs the Horcrux Console desktop"
	elog "agent (it asks before anyone views the desktop); in a VM it does nothing."
	elog "Enable the agent so Horcrux Console can use it:"
	elog "  OpenRC:  rc-update add horcrux-guest-agent default && rc-service horcrux-guest-agent start"
	elog "  systemd: systemctl enable --now horcrux-guest-agent"
	if use cups; then
		elog "With CUPS running, the agent adds the 'Horcrux' printer: jobs printed"
		elog "to it open in the Horcrux Console viewer as PDF."
	fi
}

pkg_postrm() {
	xdg_pkg_postrm
}

pkg_prerm() {
	if [[ -z ${REPLACED_BY_VERSION} ]] && use cups && command -v lpadmin >/dev/null; then
		lpstat -v Horcrux >/dev/null 2>&1 && lpadmin -x Horcrux
	fi
}
