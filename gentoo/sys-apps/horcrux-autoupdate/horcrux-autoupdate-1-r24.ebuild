# Copyright 2026 Errant Solutions
# Distributed under the terms of the GNU General Public License v2

EAPI=8

inherit systemd

DESCRIPTION="Automatic Portage updates for every Horcrux install: daily sync + @world from the binhost, boot-environment snapshot first, status file, never reboots"
HOMEPAGE="https://github.com/CanuteTheGreat/horcrux"
S="${WORKDIR}"

# -r22 (2026-12-31, updates that stayed back): horcrux-update-policy counts a plain X.Y.Z ebuild as a Stable/Testing build only when it carries
#   `# horcrux-release-date:` (bump-horcrux-bin.sh --release writes it); the 0.1.0 TEMPLATE is no release, so "Stable has no release yet: Daily keeps going" works again.
#   While that fallback is active In-series does not stop a new series (0.1 -> 0.2 must come); a chosen track that has builds keeps the series rule, None stays None.
#   `horcrux updates` and the web page name a newer build that is not installed and why (status.json "pending"). pkg_postinst applies the policy at once and, when it
#   now lets a newer manager through, says "run the update once more" and makes the next hourly run due (run-again).
# -r24 (upgrade-path-nightly 77171): the sync hook also drops the stale --usepkg-exclude=x11-wm/mutter of an old image's make.conf (horcrux-wait-binary drop_stale_excludes), so the first plain update plans mutter as a binary.
# -r21 (an owner desktop, 2026-12-31, quiet post-sync hooks): 65-horcrux-wait-binary runs `horcrux-wait-binary apply --quiet` (one line with name, reason and date only when something is
#   held that was not held before; only what really COMPILES here is held: never a -bin, QA_PREBUILT, a file-only package or anything of our overlay; pkg_postinst releases an old hold; horcrux-autoupdate repairs the GNOME keyring PAM stack after etc-update), the plan runs in a clean environment (Portage's hook environment made it fail where a shell's did not) and a plan that does not resolve names its
#   first useful line. 50-horcrux-md5-cache marks a repository with a generated md5-cache `volatile = true` (/etc/portage/repos.conf/zz-horcrux-volatile.conf):
#   Portage's git sync ran `git clean -x` on every non-volatile repository and deleted the cache at each sync ("Removing metadata/md5-cache/" x4).
LICENSE="MIT"
SLOT="0"
KEYWORDS="amd64 arm64"
IUSE="systemd"

# Pulled in by sys-apps/horcrux-core, so it is on every desktop and server install, and ON by default (ENABLED=no in /etc/horcrux/autoupdate.conf turns it off).
# Scheduling, one per init (OWNER RULE: OpenRC and systemd equally): OpenRC = /etc/cron.d (cronie, already required by horcrux-backup), systemd = a timer
# enabled at install. Both only trigger hourly: the program decides when an update is due, so a laptop that was off at night catches up.
# Never reboots: a kernel/microcode update is recorded in /var/lib/horcrux-autoupdate/reboot-required and /run/reboot-required.
# -r2: a repository whose sync fails (an rsync mirror caught mid-update fails Manifest verification) is synced again on its own before the
# run counts as failed, the error names the repository and the reason, a post-sync hook failure with a fresh tree is a warning, protected
# packages (old kernels) no longer block the whole depclean, and the repo.postsync.d md5-cache hook.
# -r5: after an update (and hourly in between), a Horcrux service whose program was replaced (horcrux-api) is restarted so the installed
# code runs; guests keep running, the restart waits while a web UI/API/console client is connected (`restart-services`, RESTART_* keys).
# -r6: OpenZFS 2.3 -> 2.4 (the kernel module moved into sys-fs/zfs, USE=modules): before the update the 2.3 images' pair mask
#   (/etc/portage/package.mask/zfs, unowned, only the two >=2.4 lines) is moved to /var/lib/horcrux-autoupdate/migrated/ and the retired
#   sys-fs/zfs-kmod is deselected once the tree offers sys-fs/zfs >= 2.4; never a pool upgrade. With a source-built kernel installed
#   (gentoo-kernel, vanilla-kernel) the kernel-module packages (KMOD_PACKAGES) are never taken from a binhost (built against another kernel build).
# -r6: maintenance hold (/run/horcrux-autoupdate.hold, /etc/horcrux/autoupdate.hold): the scheduled run waits while it exists, so test labs can keep
# an update from starting under a running test.
# -r7: a git repository that exists only as a plain directory (an installer copied the overlay without .git) is adopted in place (git init, fetch,
#   checkout of the remote's default branch) before the sync; Portage could not clone into it and the sync failed on every run.
#   SYNC_FALLBACK_AGE_HOURS / SYNC_FALLBACK_URI: when the gentoo tree is still older than that after the sync and its sync-uri is a LAN mirror, it is synced once
#   from upstream (a stalled mirror used to leave every guest on an old tree).
#   RUN_HOURS (start only in those local hours: a pair of hosts at different hours), PRE_UPDATE_CMD (a scheduled run waits until it succeeds: the peer answers),
#   POST_UPDATE_CMD (must succeed after the update and restarts, else the run fails at step verify), /etc/horcrux/autoupdate.conf.d/*.conf drop-ins.
# -r9: NO fixed wall-clock cap on the update: MAX_RUNTIME_HOURS (12 h, applied as the emerge timeout, killed big source builds mid-way) is gone. A stall
#   detector replaces it (STALL_MINUTES, default 180): the emerge is killed only after that long WITHOUT PROGRESS (no output, no emerge.log entry, no package
#   build.log write, no growing distfile download). `check` reports "interrupted" only when no process holds the run lock, not after N hours. A stale
#   MAX_RUNTIME_HOURS line in /etc/horcrux/autoupdate.conf is ignored. The AC-power (SKIP_ON_BATTERY) and other-emerge guards are unchanged.
# -r8: a gentoo sync that FAILS (a LAN mirror older than the local tree: "SERVER OUT OF DATE", or unreachable) also falls back to SYNC_FALLBACK_URI; depclean
#   output "No packages selected for removal" is not a failure, and virtual/dist-kernel joins DEPCLEAN_KEEP (it failed every run on a guest with a dist-kernel).
# -r11: after the world update `horcrux-api config-merge` merges the shipped default of /etc/horcrux/config.toml into the live file (three-way: the admin's
#   values stay, backup first, an invalid result changes nothing) BEFORE etc-update runs; ETC_UPDATE=all is documented as replacing edited files.
# -r12: update TRACKS and POLICY (docs/UPDATE-POLICY.md): /usr/sbin/horcrux-update-policy reads the owner's setting (Track: Stable / Testing / Daily; Updates:
#   None / In-series / All; kept in the Horcrux database, `horcrux updates`) and writes /etc/portage/package.mask/horcrux-update-policy from it, so a hand-run
#   world update respects it too. None: the scheduled run installs nothing and contacts nothing (a hand-started update still works); In-series: no new
#   series; one node at a time in a cluster and a new series only when the mixed state is declared supported. The old ENABLED=no key is migrated into the
#   setting (and a hand edit of ENABLED / UPDATES / TRACK is imported once), nothing is lost. repo.postsync.d/60-horcrux-update-policy refreshes the mask
#   after every Horcrux overlay sync. It replaces horcrux-channel.
# -r13: the run keeps /run/horcrux-package-update while it works (horcrux-api waits and retries a job that meets a library gap, with a plain message) and
#   checks with horcrux-libcheck (horcrux-core -r21) after the configuration step and after the world update; a gap is repaired at once and shown in the status step `libcheck`.
# -r15 (2026-12-27): ONE writer of the Portage trees at a time. A scheduled run takes /run/lock/horcrux-tree-sync.lock for its whole run (the first-boot tree sync of
#   horcrux-firstboot-1-r11 holds it while it syncs) and also waits for an `emaint sync` / `emerge-webrsync` of somebody else, not only for an `emerge`: two syncs of one
#   tree left it without its profiles (migrate-old-installs run 64276). It says "the Portage trees are being synced ...; trying again later" and the interval is not reset.
# -r14: the policy knows the ALIAS ebuilds of the overlay (ci/overlay-aliases.py: a pruned build is kept as a stub, so an installed build never loses its
#   ebuild and a plain `emerge -uUND @world` does not plan a downgrade or stop with "masked or don't exist"): an alias is never a track's target and is
#   masked unless it is the installed build.
# -r14: an update that would be COMPILED only because its binary for this machine's USE is not published yet waits (/usr/sbin/horcrux-wait-binary, run after each
#   sync by repo.postsync.d/65-horcrux-wait-binary, hourly and before each scheduled update): the exact new version goes into
#   /etc/portage/package.mask/horcrux-wait-binary, the installed version stays, at most WAIT_BINARY_DAYS (default 3, 0 = never); a security fix (GLSA) is never held;
#   the update page and `horcrux-autoupdate status` say "1 update waits for its ready-made package". A hand-started update ignores the hold. Cause: media-video/ffmpeg-8.1.4
#   existed only for the server USE for hours and every desktop planned a compile (upgrade-path nightly 64108).
RDEPEND="
	dev-lang/python
	sys-apps/portage
	sys-apps/util-linux
	!systemd? ( sys-process/cronie )
"

src_install() {
	dosbin "${FILESDIR}"/horcrux-autoupdate "${FILESDIR}"/horcrux-update-policy "${FILESDIR}"/horcrux-wait-binary
	insinto /etc/horcrux
	doins "${FILESDIR}"/autoupdate.conf
	keepdir /var/lib/horcrux-autoupdate /var/log/horcrux-autoupdate
	# md5-cache for git overlays that ship none (eix-update and Portage read it instead of sourcing every ebuild); updated with the
	# package, so it is not config-protected
	exeinto /etc/portage/repo.postsync.d
	doexe "${FILESDIR}"/50-horcrux-md5-cache "${FILESDIR}"/60-horcrux-update-policy "${FILESDIR}"/65-horcrux-wait-binary
	newenvd - 50horcrux-autoupdate <<-EOF
		CONFIG_PROTECT_MASK="/etc/portage/repo.postsync.d/50-horcrux-md5-cache /etc/portage/repo.postsync.d/60-horcrux-update-policy /etc/portage/repo.postsync.d/65-horcrux-wait-binary"
	EOF
	if use systemd; then
		systemd_dounit "${FILESDIR}"/horcrux-autoupdate.service "${FILESDIR}"/horcrux-autoupdate.timer
	else
		insinto /etc/cron.d
		newins "${FILESDIR}"/horcrux-autoupdate.cron horcrux-autoupdate
	fi
}

pkg_postinst() {
	if use systemd; then
		systemd_enable_service timers.target horcrux-autoupdate.timer
		elog "horcrux-autoupdate.timer is enabled (hourly trigger, the update runs once per INTERVAL_HOURS)."
	else
		elog "Scheduled through /etc/cron.d/horcrux-autoupdate: make sure cronie runs (rc-update add cronie default)."
	fi
	# a hold of the old rule (it held app-emulation/horcrux-bin, whose binary the binhost never carries) is released at once, without a plan
	"${EROOT}"/usr/sbin/horcrux-wait-binary prune || true
	# The update policy is applied NOW (the mask is rewritten from the new rules), not at the next sync: an install from before 2026-12-31 kept
	# a mask that held app-emulation/horcrux-bin back (the 0.1.0 template counted as a Stable release and In-series refused the step 0.1 -> 0.2).
	# This run could not take the manager that the mask hid when it planned; say so and ask for one more pass, which the scheduled run does within the hour.
	if [[ -z ${ROOT} && -x ${EROOT}/usr/sbin/horcrux-update-policy ]]; then
		"${EROOT}"/usr/sbin/horcrux-update-policy apply >/dev/null 2>&1 || true
		local pending
		pending=$("${EROOT}"/usr/sbin/horcrux-update-policy pending 2>/dev/null)
		if [[ -n ${pending} ]]; then
			ewarn "${pending} Run the update once more (horcrux update, or emerge -avuUND @world); the scheduled update does it within the hour."
			mkdir -p "${EROOT}"/var/lib/horcrux-autoupdate && : > "${EROOT}"/var/lib/horcrux-autoupdate/run-again
		fi
	fi
	elog "Status: horcrux-autoupdate status | check. Settings: /etc/horcrux/autoupdate.conf. It never reboots: see /var/lib/horcrux-autoupdate/reboot-required."
}
