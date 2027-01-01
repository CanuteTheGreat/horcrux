# horcrux-alias: the identity of a build that was installed and then pruned from the overlay (ci/overlay-aliases.py, never deleted).
# A machine that carries this version must keep a visible ebuild of it: without one, `emerge -uUND @world` takes the plain release template
# (0.1.0, which sorts below every daily) and plans a DOWNGRADE, or reports the world entry as "masked or don't exist". This file has the
# IUSE and dependencies of the build and nothing else: no source, no phases. horcrux-update-policy masks it unless it is installed.

EAPI=8

inherit desktop

DESCRIPTION="Horcrux os-release: name, version, build id and variant of an installed Horcrux system (replaces baselayout's /usr/lib/os-release)"
HOMEPAGE="https://horcrux.errant.solutions"
LICENSE="MIT"
SLOT="0"
KEYWORDS="amd64 arm64"
IUSE="gnome-light kde xfce"
REQUIRED_USE="?? ( gnome-light kde xfce )"
RDEPEND="sys-apps/baselayout"

S="${WORKDIR}"

pkg_pretend() {
	die "${CATEGORY}/${PN}-${PV} is a build that was published once and pruned from the overlay; it cannot be installed again. Your update tool is older than this package list: first run 'emerge --oneshot --update sys-apps/horcrux-repo-config sys-apps/horcrux-autoupdate sys-apps/horcrux-core', then 'emerge -uUND @world' again."
}

src_unpack() { :; }
