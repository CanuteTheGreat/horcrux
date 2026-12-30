# Copyright 2026 Errant Solutions
# Distributed under the terms of the GNU General Public License v2

EAPI=8

DESCRIPTION="Portage repos.conf entry that syncs the Horcrux overlay from its public GitHub mirror"
HOMEPAGE="https://horcrux.errant.solutions/"
S="${WORKDIR}"

LICENSE="MIT"
SLOT="0"
KEYWORDS="amd64 arm64"

RDEPEND="dev-vcs/git"

# -r20: sys-fs/zfs (userland + module, one package since OpenZFS 2.4) comes from the lane's binary on a machine with the binary kernel (horcrux-kernel-binpkg-policy, run from pkg_postinst).
# -r18: GitHub fallback for every binhost repo on the main address (ctg-binhost-fallback, run from pkg_postinst; the setup script and horcrux-profile write it for new machines).
# -r17: media-libs/nvidia-vaapi-driver ~amd64 (horcrux-roles keywords), for sys-apps/horcrux-video-accel on machines with the proprietary NVIDIA driver.
src_install() {
	# Keep the remote kernel-module policy out of the administrator's make.conf.
	insinto /etc/portage/binrepos.conf
	doins "${FILESDIR}/00-horcrux-kernel.conf"
	exeinto /usr/libexec/horcrux
	doexe "${FILESDIR}/ctg-binhost-fallback" "${FILESDIR}/horcrux-kernel-binpkg-policy"
	insinto /etc/portage/repos.conf
	doins "${FILESDIR}/horcrux.conf"
	# keywords the Horcrux role packages need (testing on ::gentoo). They live HERE, not in the role package: Portage reads package.accept_keywords while it
	# resolves the role package's own dependencies, so a file the role package would install is too late for the first install.
	insinto /etc/portage/package.accept_keywords
	newins "${FILESDIR}/horcrux-roles.keywords" horcrux-roles
	insinto /etc/portage/package.use
	newins "${FILESDIR}/horcrux-roles.use" horcrux-roles
	insinto /etc/portage/package.mask
	newins "${FILESDIR}/horcrux-roles.mask" horcrux-roles
	# Mutter's ScreenCast frame limiter capped every monitor stream at 30-40 fps on a 60 Hz display (remote desktop, screen
	# sharing): backport of the upstream fix (mutter >= 51.2). Portage applies it to every source build of x11-wm/mutter;
	# binary packages ignore it, so the binhost builds mutter with this directory too (gentoo-binhost scripts/repo-config-patches.py).
	insinto /etc/portage/patches/x11-wm/mutter
	newins "${FILESDIR}/mutter-screencast-nearest-interval.patch" 0001-screencast-round-to-nearest-interval.patch
}

pkg_postinst() {
	# Backblaze B2 (where the ctg binhost lived) was suspended for good on 2026-12-16; the binhost is now https://binhost.errant.solutions
	# (the first replacement name, binhost.canutethegreat.com, redirects there). Machines installed earlier carry an old URL in
	# /etc/portage/binrepos.conf/*.conf (ctg-binhost.conf, horcrux-profile.conf): re-point them here so a normal `emerge` update repairs
	# every machine. Idempotent.
	local f old n=0 new='https://binhost.errant.solutions'
	for f in "${EROOT}"/etc/portage/binrepos.conf/*.conf; do
		[[ -f ${f} ]] || continue
		for old in 'https://f002.backblazeb2.com/file/ctg-binhost' 'https://binhost.canutethegreat.com'; do
			grep -q "${old}" "${f}" || continue
			sed -i "s#${old}#${new}#g" "${f}" && (( n++ ))
		done
	done
	(( n )) && elog "binhost: ${n} binrepos.conf update(s): they now point at ${new}"
	# second home: a GitHub release-file copy of every lane, used by Portage only when the main address cannot deliver (no hand edit needed)
	"${EROOT}"/usr/libexec/horcrux/ctg-binhost-fallback "${EROOT}"/etc/portage/binrepos.conf || true
	# The live ISO's dracut config (dmsquash-live, hostonly=no) must not stay on an installed system (older installers copied it): the initramfs of
	# every kernel update would be a live-ISO one. Keep the zfs module it added, in its own file. Never touch a running live system.
	local dc=${EROOT}/etc/dracut.conf.d
	if [[ -f ${dc}/live.conf ]] && grep -q dmsquash-live "${dc}/live.conf" && ! grep -qsE 'rd\.live\.image|root=live:' /proc/cmdline; then
		if grep -q 'zfs' "${dc}/live.conf" && [[ ! -f ${dc}/06-zfs.conf ]]; then
			echo 'add_dracutmodules+=" zfs "' > "${dc}/06-zfs.conf"
		fi
		rm -f "${dc}/live.conf" && elog "removed the live-ISO dracut config ${dc}/live.conf (dmsquash-live); the next kernel update builds a normal initramfs"
	fi
	# x11-wm/mutter was excluded from binary packages so that the ScreenCast patch above applied. The desktop images strip /usr/include, so every rebuild of mutter
	# that a library subslot bump forces (libinput, harfbuzz ...) failed there, half way through the update (run 67582). The binhost's mutter carries the same patch:
	# the exclude goes (takes effect from the next emerge; the one that installs this package still reads the old make.conf).
	local mc=${EROOT}/etc/portage/make.conf
	if [[ -f ${mc} ]] && grep -q -- '--usepkg-exclude=x11-wm/mutter' "${mc}"; then
		sed -i -E 's# ?--usepkg-exclude=x11-wm/mutter( |")#\1#g' "${mc}" && elog "make.conf: x11-wm/mutter is no longer built from source; the binhost's build has the ScreenCast patch"
	fi
	# sys-fs/zfs on a machine with the binary kernel: the lane's package (built against that very kernel) instead of a compile after every kernel update.
	# Nothing changes when a kernel built from source is installed (horcrux-autoupdate excludes the module packages itself then).
	"${EROOT}"/usr/libexec/horcrux/horcrux-kernel-binpkg-policy "${EROOT}"/etc "${EROOT}"/var/db/pkg || true
	if [[ -d ${EROOT}/var/db/repos/horcrux && ! -d ${EROOT}/var/db/repos/horcrux/.git ]]; then
		ewarn "${EROOT}/var/db/repos/horcrux is a frozen copy from the installer, not a git checkout. Portage refuses to clone into it:"
		ewarn "  mv /var/db/repos/horcrux /var/db/repos/horcrux.frozen && emaint sync -r horcrux && rm -rf /var/db/repos/horcrux.frozen"
	fi
}
