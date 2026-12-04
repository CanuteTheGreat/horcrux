# Copyright 2026 Errant Solutions
# Distributed under the terms of the GNU General Public License v2

EAPI=8

PYTHON_COMPAT=( python3_{11..15} )
inherit python-single-r1

DESCRIPTION="Run games at the right size on a scaled GNOME desktop (nested gamescope wrapper + Steam launch options)"
HOMEPAGE="https://horcrux.errant.solutions/"
S="${WORKDIR}"

LICENSE="MIT"
SLOT="0"
KEYWORDS="amd64"
REQUIRED_USE="${PYTHON_REQUIRED_USE}"

# mutter >= 50 always scales Xwayland natively, so X11 games draw at 1/ceil(scale) of the desktop's size: the wrapper runs them in
# a nested gamescope (a Wayland client that mutter sizes to the monitor). gamescope is ~amd64 on ::gentoo: its keyword is owned by
# sys-apps/horcrux-repo-config (package.accept_keywords/horcrux-roles), so it resolves before this package is installed.
# Opt-in: nothing in the desktop editions pulls this package; a machine that has Steam installs it (machine profile / layer), and
# the package that installs Steam there must RDEPEND on it: the launch options it writes outlive the package, so a depclean that
# finds it unanchored would break every game. pkg_prerm restores the launch options on removal.
RDEPEND="
	${PYTHON_DEPS}
	$(python_gen_cond_dep 'dev-python/pygobject:3[${PYTHON_USEDEP}]')
	gui-wm/gamescope
"

src_install() {
	python_newscript "${FILESDIR}/horcrux-game-scale" horcrux-game-scale
	python_newscript "${FILESDIR}/horcrux-steam-launch-options" horcrux-steam-launch-options
	insinto /etc/horcrux
	newins "${FILESDIR}/game-scale.toml" game-scale.toml
	# init-neutral: a session autostart entry (GNOME starts it on OpenRC and on systemd alike); it only edits Steam's
	# localconfig.vdf while Steam is not running
	insinto /etc/xdg/autostart
	doins "${FILESDIR}/horcrux-steam-launch-options.desktop"
}

pkg_prerm() {
	# Removal only (an upgrade or reinstall keeps the wrapper): put back every Steam launch option horcrux-steam-launch-options
	# changed, so no game is left starting a wrapper that no longer exists (every Steam game would fail to launch).
	[[ -n ${REPLACED_BY_VERSION} ]] && return 0
	if [[ -n ${ROOT#/} ]]; then
		ewarn "Installed under ROOT=${ROOT}: Steam launch options were not restored. In that system run as root:"
		ewarn "  horcrux-steam-launch-options remove-all-users   (before removing this package)"
		return 0
	fi
	local rc=0
	"${EPREFIX}"/usr/bin/horcrux-steam-launch-options remove-all-users || rc=$?
	if [[ ${rc} -eq 75 ]]; then
		ewarn "Steam is running for at least one user, so its games still carry \"horcrux-game-scale %command%\" and will not start."
		ewarn "Close Steam, then in each game's Properties remove \"horcrux-game-scale\" from the launch options"
		ewarn "(or reinstall games-util/horcrux-game-scale and run: horcrux-steam-launch-options remove)."
	elif [[ ${rc} -ne 0 ]]; then
		ewarn "Restoring Steam launch options failed (${rc}); check each game's launch options for \"horcrux-game-scale\"."
	fi
	return 0
}

pkg_postinst() {
	elog "Every Steam game gets the launch option 'horcrux-game-scale %command%' the next time Steam is closed while you are"
	elog "logged in (or run: horcrux-steam-launch-options apply). Undo: horcrux-steam-launch-options remove."
	elog "Settings: /etc/horcrux/game-scale.toml (per user: ~/.config/horcrux/game-scale.toml). One game unwrapped: launch option"
	elog "  HORCRUX_GAME_SCALE=0 %command%"
}
