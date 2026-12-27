# Copyright 2026 Errant Solutions
# Distributed under the terms of the GNU General Public License v2

EAPI=8

inherit systemd

DESCRIPTION="TEST machine profile: disk encryption OFF (unattended boot) and power saving OFF (no lid/idle sleep, no Wi-Fi power save)"
HOMEPAGE="https://github.com/CanuteTheGreat/horcrux"
S="${WORKDIR}"

LICENSE="MIT"
SLOT="0"
KEYWORDS="~amd64"
# One package for the owner's test laptops (the lab test laptops): installed ONLY there, never in a public image.
# `emerge -C` it to get normal power saving back (and see the README for the encryption side).
# +plain: this machine boots WITHOUT disk encryption (ZFS root or XFS/LVM): unlock module off, resume + zfs/lvm conf only. Enable it ONLY after the disks are really unencrypted (-plain while a LUKS root still exists, or the machine cannot boot).
# +gnome / xfce (per-login xfconf power settings: the XFCE defaults file is owned by horcrux-surface-desktop).
IUSE="+gnome +plain smallram xfce"

# -r24: pkg_postinst removes the frozen ClamAV signature database once the blocker has unmerged the scanner (Rustinion read the stale database and
#   raised av_signatures_outdated for a scanner that no longer exists; with no scanner installed the agent reports "not installed", which never alerts).
# -r23: netwatch no longer mistakes a resume from suspend for a boot with no network (links are down for seconds after every wake; it restarted
#   NetworkManager each time): the no-link state must last NOLINK_DEBOUNCE s of consecutive polls, a polling gap resets it, `unknown` operstate with carrier + a
#   global address counts as up. Its NetworkManager restart adopts a daemon OpenRC lost track of across a package upgrade (zap + stop + start) instead of
#   leaving the service `failed`. pkg_postinst restarts a RUNNING netwatch so the new script runs.
# -r21: world.allowlist also accepts gnome-session, gnome-session-openrc, gnome-shell and mutter (selected explicitly on GNOME-edition machines).
# -r20: pkg_postinst restarts a RUNNING horcrux-test-klog (OpenRC or systemd) so an upgrade takes effect: a logger started by an older revision kept
#   running its old iso-stamped, block-buffered dmesg for days and the persistent-log check failed although the package was current.
# -r19: the kernel-install hook moved to sys-apps/horcrux-core-1-r7 (/etc/kernel/postinst.d/91-horcrux-boot-entry: every non-boot-environment Horcrux
#   install needs it, not only test machines); netwatch also coldplugs + restarts NetworkManager when no link is up after boot and writes a boot-health
#   report (/run/horcrux-test-boot-health, settings /etc/conf.d/horcrux-test-netwatch).
RDEPEND="
	>=sys-apps/horcrux-core-1-r7
	plain? ( sys-kernel/horcrux-unlock[-encrypted] )
	net-wireless/iw
	sys-apps/ethtool
	net-misc/networkmanager
	gnome? ( gnome-base/dconf )
	xfce? ( xfce-base/xfconf )
	dev-lang/python
	!net-misc/nextcloud-client
	!net-im/discord
	!net-im/signal-desktop
	!net-im/signal-desktop-bin
	!media-sound/spotify
	!app-admin/keepassxc
	!app-admin/proton-pass-bin
	!net-vpn/proton-vpn-gtk-app
	!app-antivirus/clamav
"
# The blockers above are the Portage-level half of the guard: a test machine can't even be updated into carrying the owner's
# personal apps (weak blockers unmerge them). The full list is files/personal-apps.denylist; horcrux-test-machine-check (lab hx-invariants) enforces it.

pkg_preinst() {
	# the installer writes the same package.use file for a fresh test-machine install; replace it instead of leaving a ._cfg file
	rm -f "${EROOT}"/etc/portage/package.use/horcrux-test-machine
}

src_install() {
	# /etc/portage config is world-readable and its directories traversable whatever umask the build runs with (administrators run
	# emerge -p / equery as themselves): explicit modes, and gentoo/ci/check-portage-perms.py keeps later edits honest
	diropts -m0755
	insopts -m0644

	insinto /etc/portage/package.use
	newins - horcrux-test-machine <<-'EOF2'
		# owned by app-misc/horcrux-test-machine
		# no personal data on a test machine: no personal backup schedule (horcrux-backup installs no cron.d/timers), so no backup job exists to report
		sys-apps/horcrux-backup -personal-backup
	EOF2
	if use plain; then
		cat >> "${ED}"/etc/portage/package.use/horcrux-test-machine <<-'EOF2' || die
			# this machine boots WITHOUT disk encryption and WITHOUT a passphrase prompt
			sys-kernel/horcrux-unlock -encrypted
		EOF2
	fi

	insinto /etc/elogind/logind.conf.d
	newins "${FILESDIR}"/logind.conf 50-horcrux-test-machine.conf
	insinto /etc/NetworkManager/conf.d
	newins "${FILESDIR}"/nm.conf 50-horcrux-test-machine.conf
	insinto /etc/modprobe.d
	newins "${FILESDIR}"/modprobe.conf horcrux-test-machine.conf
	insinto /etc/udev/rules.d
	newins "${FILESDIR}"/udev.rules 50-horcrux-test-machine-pm.rules
	if use gnome; then
		insinto /etc/dconf/db/local.d
		newins "${FILESDIR}"/gnome.dconf 10-horcrux-test-machine
	fi
	if use xfce; then
		exeinto /usr/libexec
		newexe "${FILESDIR}"/xfce-power.sh horcrux-test-xfce-power
		insinto /etc/xdg/autostart
		newins "${FILESDIR}"/xfce-power.desktop horcrux-test-xfce-power.desktop
	fi
	insinto /etc/elogind/sleep.conf.d
	newins "${FILESDIR}"/sleep.conf 50-horcrux-test-machine.conf
	insinto /etc/sysctl.d
	newins "${FILESDIR}"/sysctl.conf 50-horcrux-test-machine.conf
	exeinto /usr/libexec
	newexe "${FILESDIR}"/horcrux-test-watchdog.sh horcrux-test-watchdog
	newexe "${FILESDIR}"/horcrux-test-klog.sh horcrux-test-klog
	insinto /etc/conf.d
	newins "${FILESDIR}"/horcrux-test-watchdog.conf horcrux-test-watchdog
	newins "${FILESDIR}"/horcrux-test-klog.conf horcrux-test-klog
	newins "${FILESDIR}"/horcrux-test-netwatch.conf horcrux-test-netwatch
	exeinto /usr/libexec
	newinitd "${FILESDIR}"/horcrux-test-watchdog.initd horcrux-test-watchdog
	newinitd "${FILESDIR}"/horcrux-test-power.initd horcrux-test-power
	newinitd "${FILESDIR}"/horcrux-test-klog.initd horcrux-test-klog
	newinitd "${FILESDIR}"/horcrux-test-netwatch.initd horcrux-test-netwatch
	newexe "${FILESDIR}"/horcrux-test-power horcrux-test-power
	systemd_dounit "${FILESDIR}"/horcrux-test-{watchdog,power,klog,netwatch}.service
	exeinto /usr/libexec
	newexe "${FILESDIR}"/horcrux-test-netwatch.sh horcrux-test-netwatch
	if use smallram; then
		insinto /etc/portage/env
		newins "${FILESDIR}"/smallram.env horcrux-smallram.conf
		insinto /etc/portage/package.env
		newins "${FILESDIR}"/smallram.package.env horcrux-test-machine
	fi
	# no-personal-apps guard (owner order 2026-11-05): policy data + the checker the lab's hx-invariants job runs
	insinto /usr/share/${PN}
	doins "${FILESDIR}"/personal-apps.denylist "${FILESDIR}"/personal-paths.denylist "${FILESDIR}"/world.allowlist
	dosbin "${FILESDIR}"/horcrux-test-machine-check
	insinto /etc/logrotate.d
	newins "${FILESDIR}"/logrotate.conf horcrux-test-machine

	insinto /usr/share/doc/${PF}
	newins - README <<-'EOF2'
		TEST MACHINE (owner decision 2026-11-04, only while the machine is used for testing)
		  1. DISK ENCRYPTION IS OFF: no passphrase prompt, unattended boot to the login screen (the login screen still asks for the
		     password: there is no autologin). Anyone with the machine can read the disk.
		  2. POWER SAVING IS OFF: the machine can NEVER be put to sleep (elogind sleep.conf AllowSuspend=no etc. refuses even a
		     desktop session's own idle timer), lid/suspend key/idle do nothing (elogind drop-in), Wi-Fi power save off (NetworkManager,
		     driver options, horcrux-test-power service), no runtime PM on network devices, GNOME/XFCE do not sleep on idle.
		     Critical-battery hibernate (UPower) is deliberately left alone.

		   A hung machine reboots itself: hardware watchdog (horcrux-test-watchdog, petted only while a root-fs write completes; timeouts in /etc/conf.d/horcrux-test-watchdog) +
		   kernel.panic=10 / softlockup+hardlockup panic (sysctl.d), so nobody has to power-cycle a test laptop.

		3. NO PERSONAL APPS, NO PERSONAL DATA (owner order 2026-11-05): only the public Horcrux editions + test tooling + the machine's
		   hardware enablement. `horcrux-test-machine-check` lists violations (denylist of personal apps/paths + an ALLOWLIST for the
		   world file: /usr/share/horcrux-test-machine/). To add a legitimate package, add it to world.allowlist in the same change.

		4. NO PERSONAL BACKUP: sys-apps/horcrux-backup is built with -personal-backup (package.use/horcrux-test-machine), so no restic cron/timer
		   exists on a test machine (it has no personal data; the lab's own copies are not personal backups).

		Back to a normal machine: emerge -C app-misc/horcrux-test-machine (power behaviour returns at once after `rc-service
		elogind reload`/next login). Encryption cannot be added in place (native ZFS encryption): take a fresh backup, then reinstall
		with the installer's encryption choice and restore from restic. Conversion notes: ctg-infrastructure hosts/<host>/CONVERSION.md.
	EOF2
}

pkg_postinst() {
	# Portage decides config protection BEFORE pkg_preinst runs, so the rm above does not stop it: on an update the new
	# package.use file lands as ._cfgNNNN_horcrux-test-machine and the real file stays deleted (the machine would then
	# pull the encrypted horcrux-unlock). The file is package-owned and meant to be replaced: move it into place.
	local c d="${EROOT}"/etc/portage/package.use
	for c in "${d}"/._cfg????_horcrux-test-machine; do
		[[ -f ${c} ]] && mv -f "${c}" "${d}"/horcrux-test-machine
	done
	# Lab laptops carry hand-made, EMPTY repo directories from early installs (ctg-private, local, horcrux-desktop): Portage warns
	# "Repository X is missing masters attribute in metadata/layout.conf" on every run. A repo that later syncs/gets populated brings its
	# own layout.conf (all three declare masters = gentoo at their source); only a directory that has none gets one here.
	local r
	for r in ctg-private local horcrux-desktop; do
		r=${EROOT}/var/db/repos/${r}
		if [[ -d ${r} && ! -e ${r}/metadata/layout.conf ]]; then
			install -d -m0755 "${r}/metadata" && printf 'masters = gentoo\nthin-manifests = true\n' > "${r}/metadata/layout.conf" && chmod 0644 "${r}/metadata/layout.conf"
		fi
	done
	# ClamAV is a blocked personal app here (see the blockers in RDEPEND). Portage leaves its signature database in /var/lib/clamav after the
	# blocker unmerges it; with no scanner left, Rustinion read that frozen database and raised `av_signatures_outdated` for a scanner that no
	# longer exists. With no clamav installed the database is dead weight: remove it, so the agent reports "not installed" (which never alerts).
	if [[ -z ${ROOT} || ${ROOT} == / ]] && ! has_version app-antivirus/clamav; then
		rm -f "${EROOT}"/var/lib/clamav/{main,daily,bytecode}.{cvd,cld,cud} "${EROOT}"/var/lib/clamav/*.cvd.sign "${EROOT}"/var/lib/clamav/freshclam.dat
	fi
	use gnome && has_version gnome-base/dconf && dconf update
	if [[ -z ${ROOT} || ${ROOT} == / ]]; then
		local s
		for s in horcrux-test-power horcrux-test-klog horcrux-test-netwatch horcrux-test-watchdog; do
			rc-update add ${s} default >/dev/null 2>&1
		done
		if [[ -d /run/systemd/system ]]; then
			systemctl is-active --quiet horcrux-test-klog && systemctl restart horcrux-test-klog
		elif rc-service horcrux-test-klog status >/dev/null 2>&1; then
			rc-service horcrux-test-klog restart >/dev/null 2>&1
		fi
		# netwatch is a long-running shell loop: an upgrade only takes effect once it is restarted
		if [[ -d /run/systemd/system ]]; then
			systemctl is-active --quiet horcrux-test-netwatch && systemctl restart horcrux-test-netwatch
		elif rc-service horcrux-test-netwatch status >/dev/null 2>&1; then
			rc-service horcrux-test-netwatch restart >/dev/null 2>&1
		fi
		elog "Enabled in the default runlevel: horcrux-test-power horcrux-test-klog horcrux-test-netwatch horcrux-test-watchdog (start them now with rc-service)"
	fi
	elog "Apply the logind drop-in without logging anyone out: rc-service elogind reload (or loginctl: kill -HUP the elogind daemon)."
}
