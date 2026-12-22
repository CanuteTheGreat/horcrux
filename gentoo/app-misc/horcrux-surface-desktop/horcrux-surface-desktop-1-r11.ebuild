# Copyright 2026 Errant Solutions
# Distributed under the terms of the GNU General Public License v2

EAPI=8

inherit gnome2-utils

DESCRIPTION="Horcrux Surface tablet desktop: XFCE + LightDM, touch/pen, on-screen keyboard, power policy, media keys"
HOMEPAGE="https://horcrux.errant.solutions/"
S="${WORKDIR}"

LICENSE="GPL-2"
SLOT="0"
KEYWORDS="~amd64"

# Everything the Surface desktop needs, as dependencies of ONE package: `emerge -uDN @world` keeps all of it current.
# onboard + iio-sensor-proxy come from GURU (public), rustinion-agent from the Horcrux overlay. No personal apps (test-machine rule).
RDEPEND="
	sys-apps/horcrux-video-accel
	sys-kernel/horcrux-surface-config
	<sys-kernel/gentoo-kernel-6.19
	sys-kernel/horcrux-unlock
	sys-apps/horcrux-tools
	sys-apps/horcrux-live-data
	sys-apps/horcrux-release
	xfce-base/xfce4-meta
	x11-themes/gentoo-xcursors
	app-misc/horcrux-tmux-config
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
	media-video/pipewire
	media-video/wireplumber
	media-sound/pavucontrol
	app-accessibility/onboard
	gnome-extra/iio-sensor-proxy
	x11-drivers/xf86-input-libinput
	x11-drivers/xf86-input-wacom
	x11-apps/xinput
	x11-apps/xprop
	app-portage/portage-utils
	x11-apps/xrandr
	sys-power/upower
	sys-auth/elogind
	sys-apps/xdg-desktop-portal-gtk
	www-client/firefox-bin
	app-admin/rustinion-agent
	sys-firmware/intel-microcode
	sys-firmware/sof-firmware
	sys-kernel/linux-firmware
	sys-process/cronie
	net-misc/chrony
	net-misc/horcrux-chrony-nm
	sys-apps/horcrux-backup
"

src_install() {

	cp -a "${FILESDIR}/root/." "${ED}/" || die
	local f
	for f in "${ED}"/usr/bin/*; do fperms 0755 "${f#"${ED}"}"; done
}

pkg_postinst() {
	gnome2_schemas_update
}

pkg_postrm() {
	gnome2_schemas_update
}
