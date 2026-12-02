# Copyright 2026 Errant Solutions
# Distributed under the terms of the GNU General Public License v2

EAPI=8

DESCRIPTION="Horcrux desktop: NetworkManager uses the wpa_supplicant Wi-Fi backend (not iwd), Wi-Fi power save off"
HOMEPAGE="https://horcrux.errant.solutions/"
S="${WORKDIR}"

LICENSE="MIT"
SLOT="0"
KEYWORDS="amd64 arm64"

# Pulled by every DESKTOP edition meta (horcrux-gnome-defaults, horcrux-xfce-defaults), never by the server core (the server image has no NetworkManager).
# wpa_supplicant needs no service: NetworkManager starts it through D-Bus activation (fi.w1.wpa_supplicant1, shipped by wpa_supplicant[dbus]).
# The USE flags below are shipped as package.use (a USE dependency would stop `emerge -u` on a host that lacks them); iwd stays installed as an opt-in.
RDEPEND="
	net-misc/networkmanager
	net-wireless/wpa_supplicant
"

src_install() {
	insinto /etc/NetworkManager/conf.d
	doins "${FILESDIR}"/20-horcrux-wifi.conf

	insinto /etc/portage/package.use
	newins - horcrux-nm-wifi <<-EOF2
		# owned by net-misc/horcrux-nm-wifi: NetworkManager's Wi-Fi backend is wpa_supplicant (reached over D-Bus, activated on demand)
		net-misc/networkmanager wifi wpa_supplicant
		net-wireless/wpa_supplicant dbus
	EOF2
}
