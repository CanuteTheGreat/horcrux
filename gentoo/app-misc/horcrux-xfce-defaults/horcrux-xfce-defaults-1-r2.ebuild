# Copyright 2026 Errant Solutions
# Distributed under the terms of the GNU General Public License v2

EAPI=8

DESCRIPTION="Horcrux XFCE desktop edition (on top of sys-apps/horcrux-core): XFCE + LightDM, NetworkManager, PipeWire, Firefox, power policy, media keys"
HOMEPAGE="https://horcrux.errant.solutions/"
S="${WORKDIR}"

LICENSE="GPL-2"
SLOT="0"
KEYWORDS="amd64"

# The whole XFCE edition as dependencies of ONE package, so `emerge -uDN @world` keeps it current. Generic desktop only: no touch/pen/rotation
# (hardware layers), no personal apps (project/public-forbidden.txt).
RDEPEND="
	sys-apps/horcrux-core
	sys-apps/horcrux-video-accel
	xfce-base/xfce4-meta
	xfce-base/xfce4-power-manager
	xfce-extra/xfce4-screensaver
	xfce-extra/xfce4-pulseaudio-plugin
	xfce-extra/xfce4-notifyd
	xfce-extra/xfce4-taskmanager
	x11-terms/xfce4-terminal
	x11-misc/lightdm
	x11-misc/lightdm-gtk-greeter
	gnome-extra/nm-applet
	net-misc/networkmanager
	net-misc/horcrux-nm-wifi
	media-video/pipewire
	media-video/wireplumber
	media-sound/pavucontrol
	x11-drivers/xf86-input-libinput
	x11-apps/xinput
	x11-apps/xprop
	x11-apps/xrandr
	x11-themes/gentoo-xcursors
	app-misc/horcrux-tmux-config
	app-editors/vim
	app-portage/portage-utils
	sys-power/upower
	sys-auth/elogind
	sys-apps/xdg-desktop-portal-gtk
	www-client/firefox-bin
	media-fonts/noto
	sys-firmware/intel-microcode
	sys-firmware/sof-firmware
	sys-kernel/linux-firmware
	sys-process/cronie
"

src_install() {
	cp -a "${FILESDIR}/root/." "${ED}/" || die
	local f
	for f in "${ED}"/usr/bin/*; do fperms 0755 "${f#"${ED}"}"; done
}
