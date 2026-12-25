# Copyright 2026 Errant Solutions
# Distributed under the terms of the GNU General Public License v2

EAPI=8

PYTHON_COMPAT=( python3_{12..14} )

inherit python-single-r1 udev systemd

DESCRIPTION="Linux replacement for Alienware Command Center: thermal profiles, fans, AlienFX lighting daemon + GNOME extension"
HOMEPAGE="https://github.com/CanuteTheGreat/horcrux"
S="${WORKDIR}"

LICENSE="MIT"
SLOT="0"
KEYWORDS="~amd64"
IUSE="gnome"
REQUIRED_USE="${PYTHON_REQUIRED_USE}"

RDEPEND="
	${PYTHON_DEPS}
	$(python_gen_cond_dep 'dev-python/pygobject:3[${PYTHON_USEDEP}]')
	sys-apps/dbus
	gnome? ( gnome-base/gnome-shell )
"

# Bytecode that no installed package owns (2026-12-25, upgrade-path nightly 60222): the ISO build deletes every *.pyc and drops them from Portage's records
# (build/live-iso/common/vdb-prune.py), then the first run of this program as root writes them back, owned by nobody; the merge of the next revision
# over them printed "Detected file collision(s) ... merged despite file collisions" and, with FEATURES=collision-protect, refuses the whole merge.
# Called from pkg_setup, before the merge, with the directories this package ships Python into outside site-packages. A copy some installed package
# owns is left to Portage; this package's own byte-compiled copy replaces the removed one and is owned from then on. (Lint: gentoo/ci/check-python-pycache.py)
horcrux_drop_unowned_pyc() {
	[[ -z ${ROOT} || ${ROOT} == / ]] || return 0    # the live system only; an image build into ROOT=... has no stray
	local d f n=0
	for d; do
		d=${EPREFIX}${d}
		[[ -d ${d} ]] || continue
		while IFS= read -r -d '' f; do
			grep -rqF --include=CONTENTS -- "obj ${f#"${EPREFIX}"} " "${EPREFIX}"/var/db/pkg && continue
			rm -f -- "${f}" && (( n++ ))
		done < <(find "${d}" -type f -path '*/__pycache__/*' -name '*.py[co]' -print0)
	done
	(( n )) && elog "removed ${n} compiled Python file(s) that no package owned; the package installs and owns its own"
	return 0
}

pkg_setup() {
	python-single-r1_pkg_setup
	horcrux_drop_unowned_pyc /usr/lib/awccd
}

src_test() {
	cp -r "${FILESDIR}"/awcc "${FILESDIR}"/tests "${T}/" || die
	cd "${T}" && ${EPYTHON} -m unittest discover -s tests || die
}

src_install() {
	python_moduleinto /usr/lib/awccd
	python_domodule "${FILESDIR}/awcc"
	newsbin "${FILESDIR}/awccd-wrapper.py" awccd
	newbin "${FILESDIR}/awccctl-wrapper.py" awccctl
	python_fix_shebang "${ED}/usr/sbin/awccd" "${ED}/usr/bin/awccctl"
	newinitd "${FILESDIR}/awccd.initd" awccd
	newconfd "${FILESDIR}/awccd.confd" awccd
	systemd_dounit "${FILESDIR}/awccd.service"
	insinto /etc
	newins "${FILESDIR}/awccd.toml" awccd.toml
	insinto /usr/share/dbus-1/system.d
	doins "${FILESDIR}/org.horcrux.Awcc1.conf"
	udev_dorules "${FILESDIR}/70-alienware-lighting.rules"
	if use gnome; then
		insinto /usr/share/gnome-shell/extensions/awcc@horcrux.errant.solutions
		doins "${FILESDIR}"/extension/{metadata.json,extension.js}
		insinto /usr/share/glib-2.0/schemas
		newins - 50-awcc-horcrux.gschema.override <<-'EOF'
			[org.gnome.shell]
			enabled-extensions=['awcc@horcrux.errant.solutions']
		EOF
	fi
}

pkg_postinst() {
	udev_reload
	elog "rc-update add awccd default && rc-service awccd start   (the Horcrux owner-ws profile does this)"
	elog "awccctl status | awccctl profile quiet | awccctl light 0000FF shelf alienhead | awccctl light restore"
}
