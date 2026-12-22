# Copyright 2026 Errant Solutions
# Distributed under the terms of the GNU General Public License v2

EAPI=8

DESCRIPTION="Horcrux KDE Plasma desktop edition (on top of sys-apps/horcrux-core): Plasma 6 (Wayland, X11 fallback) + SDDM, NetworkManager, PipeWire, Firefox, login wallet"
HOMEPAGE="https://horcrux.errant.solutions/"
S="${WORKDIR}"

LICENSE="GPL-2"
SLOT="0"
KEYWORDS="amd64"
IUSE="systemd"

# The whole KDE edition as dependencies of ONE package (the GNOME edition is gnome-extra/horcrux-gnome-defaults, the XFCE one app-misc/horcrux-xfce-defaults), so
# `emerge -uDN @world` keeps it current. Everything every Horcrux install needs (chrony + clock rules, first boot, backup, overlay sync, ZFS) is in
# sys-apps/horcrux-core, never here. Generic desktop only: no touch/pen/rotation (hardware layers), no personal apps (project/public-forbidden.txt).
# plasma-meta carries the session; its USE (sddm kwallet networkmanager bluetooth xwayland, elogind or systemd) is set by the image's package.use and by the
# profile default/linux/amd64/23.0/desktop/plasma[/systemd]. kwin-x11 is the X11 session (Plasma 6.7+ splits it from kwin).
RDEPEND="
	sys-apps/horcrux-core
	sys-apps/horcrux-video-accel
	kde-plasma/plasma-meta
	kde-plasma/kwin-x11
	kde-plasma/plasma-nm
	kde-plasma/plasma-pa
	kde-plasma/powerdevil
	kde-plasma/kscreen
	kde-plasma/kde-gtk-config
	kde-plasma/xdg-desktop-portal-kde
	kde-plasma/kwallet-pam
	kde-plasma/sddm-kcm
	kde-plasma/spectacle
	gui-apps/sddm
	gui-apps/sddm-gentoo-config[kwin]
	kde-apps/konsole
	kde-apps/dolphin
	kde-apps/kate
	kde-apps/ark
	kde-apps/gwenview
	kde-apps/okular
	kde-apps/kcalc
	net-misc/networkmanager
	net-misc/horcrux-nm-wifi
	media-video/pipewire
	media-video/wireplumber
	media-fonts/noto
	media-fonts/noto-cjk
	x11-themes/gentoo-xcursors
	app-misc/horcrux-tmux-config
	app-editors/vim
	app-portage/portage-utils
	sys-power/upower
	!systemd? ( sys-auth/elogind )
	!systemd? ( gui-libs/display-manager-init )
	www-client/firefox-bin
	sys-firmware/intel-microcode
	sys-firmware/sof-firmware
	sys-kernel/linux-firmware
	sys-process/cronie
"

src_install() {
	cp -a "${FILESDIR}/root/." "${ED}/" || die
	local f
	for f in "${ED}"/usr/bin/* "${ED}"/usr/libexec/*; do fperms 0755 "${f#"${ED}"}"; done
}

pkg_postinst() {
	# gui-apps/sddm ships the pam_kwallet5.so lines (optional); this makes sure they are there on every machine, OpenRC and systemd, and that the session line
	# comes after logind. Idempotent; applied for the image build, the installer's target world and every installed machine through @world.
	"${EROOT}"/usr/libexec/horcrux-kwallet-pam fix "${ROOT%/}" || ewarn "horcrux-kwallet-pam: the wallet PAM stack is still not right, run: horcrux-kwallet-status"
}
