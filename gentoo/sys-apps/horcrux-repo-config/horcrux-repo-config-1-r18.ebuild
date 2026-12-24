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

# -r18: release channel (docs/VERSIONING.md). /usr/sbin/horcrux-channel + the repo.postsync.d hook mask the daily builds (X.Y.Z_pre<stamp> of horcrux-bin and
# horcrux-release) unless /etc/horcrux/channel says daily. A machine that already runs an old-scheme build (<0.1.1, i.e. 0.1.0_p<stamp>: every machine
# installed before the channel existed followed the dailies) is kept on daily by pkg_postinst, so installing this changes nothing for it.
# -r17: media-libs/nvidia-vaapi-driver ~amd64 (horcrux-roles keywords), for sys-apps/horcrux-video-accel on machines with the proprietary NVIDIA driver.
src_install() {
	# Keep the remote kernel-module policy out of the administrator's make.conf.
	insinto /etc/portage/binrepos.conf
	doins "${FILESDIR}/00-horcrux-kernel.conf"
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
	# binary packages ignore it, so images and `make.conf` carry --usepkg-exclude=x11-wm/mutter. Drop it once mutter >= 51.2 is stable.
	dosbin "${FILESDIR}/horcrux-channel"
	exeinto /etc/portage/repo.postsync.d
	doexe "${FILESDIR}/60-horcrux-channel"
	insinto /etc/portage/patches/x11-wm/mutter
	newins "${FILESDIR}/mutter-screencast-nearest-interval.patch" 0001-screencast-round-to-nearest-interval.patch
}

pkg_postinst() {
	# release channel: keep what an existing machine has been following (all of them: the old scheme only had dailies); a new machine has no
	# horcrux-bin older than 0.1.1 and gets the default, release. The mask is written now (not only at the next sync) so the choice takes effect at once.
	if [[ -z ${ROOT} && ! -e ${EROOT}/etc/horcrux/channel ]] && has_version "<app-emulation/horcrux-bin-0.1.1"; then
		mkdir -p "${EROOT}/etc/horcrux" && printf '# Which Horcrux builds this machine follows: release (default) or daily. Change it with: horcrux-channel release|daily\ndaily\n' > "${EROOT}/etc/horcrux/channel" &&
			elog "channel: this machine already runs a daily build, so it stays on the daily channel (horcrux-channel release to follow releases only)"
	fi
	[[ -z ${ROOT} ]] && "${EROOT}"/usr/sbin/horcrux-channel apply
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
	# The live ISO's dracut config (dmsquash-live, hostonly=no) must not stay on an installed system (older installers copied it): the initramfs of
	# every kernel update would be a live-ISO one. Keep the zfs module it added, in its own file. Never touch a running live system.
	local dc=${EROOT}/etc/dracut.conf.d
	if [[ -f ${dc}/live.conf ]] && grep -q dmsquash-live "${dc}/live.conf" && ! grep -qsE 'rd\.live\.image|root=live:' /proc/cmdline; then
		if grep -q 'zfs' "${dc}/live.conf" && [[ ! -f ${dc}/06-zfs.conf ]]; then
			echo 'add_dracutmodules+=" zfs "' > "${dc}/06-zfs.conf"
		fi
		rm -f "${dc}/live.conf" && elog "removed the live-ISO dracut config ${dc}/live.conf (dmsquash-live); the next kernel update builds a normal initramfs"
	fi
	if has_version "<x11-wm/mutter-51.2"; then
		elog "The Mutter ScreenCast frame-limiter patch is installed. It takes effect when x11-wm/mutter is next built from source:"
		elog "  emerge -1 --usepkg-exclude=x11-wm/mutter x11-wm/mutter   (then log out and back in)"
	fi
	if [[ -d ${EROOT}/var/db/repos/horcrux && ! -d ${EROOT}/var/db/repos/horcrux/.git ]]; then
		ewarn "${EROOT}/var/db/repos/horcrux is a frozen copy from the installer, not a git checkout. Portage refuses to clone into it:"
		ewarn "  mv /var/db/repos/horcrux /var/db/repos/horcrux.frozen && emaint sync -r horcrux && rm -rf /var/db/repos/horcrux.frozen"
	fi
}
