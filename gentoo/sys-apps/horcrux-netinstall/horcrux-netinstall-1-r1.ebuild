# Copyright 2026 Errant Solutions
# Distributed under the terms of the GNU General Public License v2

EAPI=8

inherit systemd

DESCRIPTION="Network install server for Horcrux machines: proxyDHCP + TFTP + HTTP(S), local boot unless a machine is armed"
HOMEPAGE="https://github.com/CanuteTheGreat/horcrux"
S="${WORKDIR}"

LICENSE="MIT"
SLOT="0"
KEYWORDS="amd64"

# Opt-in: install it on the small machine that serves network installs (docs/NETINSTALL.md). The router's DHCP is never touched:
# dnsmasq runs in proxyDHCP mode only. Every network boot gets "boot the local disk" unless an agent armed that machine
# (`horcrux-netinstall arm HOST < answer.tar`, one-shot, expires).
RDEPEND="
	>=dev-lang/python-3.11
	app-crypt/gnupg
	dev-libs/libisoburn
	dev-libs/openssl
	net-dns/dnsmasq[tftp]
	net-misc/curl
	sys-fs/squashfs-tools
"

src_install() {
	insinto /usr/lib/horcrux-netinstall
	doins "${FILESDIR}"/horcrux_netinstall.py
	dobin "${FILESDIR}"/horcrux-netinstall
	insinto /usr/share/horcrux-netinstall
	doins "${FILESDIR}"/netinstall-hook.sh "${FILESDIR}"/netinstall.toml.example "${FILESDIR}"/machine.toml.example
	insinto /usr/share/horcrux-netinstall/keys
	doins "${FILESDIR}"/keys/release-signing.asc
	exeinto /usr/libexec/horcrux-netinstall
	doexe "${FILESDIR}"/write-stub.sh
	newinitd "${FILESDIR}"/horcrux-netinstall.initd horcrux-netinstall
	newinitd "${FILESDIR}"/horcrux-netinstall-proxydhcp.initd horcrux-netinstall-proxydhcp
	systemd_dounit "${FILESDIR}"/horcrux-netinstall.service "${FILESDIR}"/horcrux-netinstall-proxydhcp.service
	keepdir /etc/horcrux-netinstall/machines /var/lib/horcrux-netinstall /var/log/horcrux-netinstall
	# 0711: the unprivileged dnsmasq must traverse it to tftp/; state/ and secrets/ are 0700 themselves
	fperms 0711 /var/lib/horcrux-netinstall
	fperms 0750 /var/log/horcrux-netinstall
}

pkg_postinst() {
	elog "1. /etc/horcrux-netinstall/netinstall.toml (see /usr/share/horcrux-netinstall/netinstall.toml.example), then: horcrux-netinstall init"
	elog "2. horcrux-netinstall import <edition>   (verifies the published ISO: sha256 + release-key signature)"
	elog "   horcrux-netinstall payload horcrux-netinstall-boot-x86_64.tar --sig SHA256SUMS.asc   (signed shim/iPXE/stub)"
	elog "3. machines/<host>.toml, horcrux-netinstall check, then enable horcrux-netinstall + horcrux-netinstall-proxydhcp"
	elog "4. arm: horcrux-netinstall arm HOST < tar(answer.toml [+ bundle.tar]); status / disarm / audit"
}
