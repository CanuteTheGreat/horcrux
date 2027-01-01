# Copyright 2026 Errant Solutions
# Distributed under the terms of the GNU General Public License v2

EAPI=8

inherit systemd udev

DESCRIPTION="Horcrux core: the headless hypervisor/server base every Horcrux install is made of (clock, first boot, backup, overlay sync, ZFS rules); desktops depend on it"
HOMEPAGE="https://github.com/CanuteTheGreat/horcrux"
S="${WORKDIR}"

LICENSE="MIT"
SLOT="0"
KEYWORDS="amd64 arm64"

# LAYERING (owner 2026-11-03: "It should work on a headless server too. It shouldn't be a desktop-only OS."):
#   core            this package: server + hypervisor, NO display stack, NO desktop, NO machine-specific app (steam, rustinion, ... live in a machine layer)
#   desktop edition gnome-extra/horcrux-gnome-defaults (GNOME) depends on THIS package; the XFCE edition for small devices does the same
#   machine layers  the owner's own machines (gringotts, hogshead, surface, owner-ws) add their apps on top of an edition
# Every fix that applies to every Horcrux install belongs here (or in a package listed here), never in an edition: the 2026-11-03 gringotts fixes (clock
# hook, first-boot network wait, kept dev files, zfs dist-kernel USE) had been attached to the GNOME package and a server install would have missed them.
# sys-apps/horcrux-release: the package-owned /usr/lib/os-release (name, version, build id, variant); every Horcrux install has it.
# dev-util/pahole:
#   an installed system must be able to build an out-of-tree kernel module (zfs-kmod after every dist-kernel update, DKMS-style drivers) against its running kernel:
#   gentoo-kernel-bin modules carry BTF, which `make modules` finishes with pahole. It used to be on an image only when the zfs-kmod binary package of the day happened
#   to be built from source (QEMU gate kernel-module-builds-against-running-kernel failed on a server rebuilt from the package cache, 2026-11-04).
# /etc/docker/daemon.json ("ip-forward-no-drop"):
#   Docker >= 28 sets the iptables FORWARD policy to DROP when it enables IP forwarding. nftables evaluates EVERY base chain a packet hits, so that DROP
#   also kills traffic libvirt/Horcrux already accepted in its own table: every NAT-network VM (virbr0, vmbr*) lost the internet whenever dockerd ran
#   (owner-ws 2026-11-12: example-vm could not reach ProtonVPN). With this option Docker leaves the policy alone; it still isolates its own
#   bridges (DOCKER-FORWARD / DOCKER-ISOLATION / per-network DROP of unpublished ports). The file is harmless where Docker is not installed
#   (QEMU gate docker-does-not-break-vm-nat-forwarding checks it everywhere and does the netns forwarding test where Docker exists).
# /etc/rc.conf.d/horcrux-containerd.conf (-r4): containerd_socket_delay=120. OpenRC's containerd script gives the daemon 5 s to create its socket, else the service
#   is marked failed with the daemon still running, and dockerd never starts ("containerd is already running ... cannot start docker as containerd would not
#   start"). Reproduced on the aarch64 TCG zfs-mirror install (live-iso runs 2877/3005: docker-does-not-break-vm-nat-forwarding DOCKER-DOWN). rc.conf.d/*.conf is
#   sourced by every OpenRC service script, so the app-containers/containerd-owned /etc/conf.d/containerd stays untouched. Harmless on systemd.
# sys-apps/horcrux-autoupdate (-r5): daily `emaint sync` + `emerge -uDN @world` (binhost first), snapshot before, never reboots. Nothing ran `emerge @world` on an
#   installed machine, so every package (browser, password manager, microcode, grub, xz) stayed at its install-day version until someone updated by hand.
# sys-auth/horcrux-ssh-pam (-r2): ssh logins do not start or hold the user's OpenRC user services (pam_openrc stops them only with the user's LAST
#   login, so an ssh session kept a logged-out GNOME session's gnome-shell alive; also keeps servers' ssh logins from spawning user services).
# /usr/lib/udev/rules.d/80-horcrux-udisks-hide.rules: UDISKS_IGNORE for ZFS pool members/zvols, the installer's mirror ESP/boot copies and the swap, so
#   GNOME Files / Thunar (udisks2+gvfs) never list rpool, boot2, ESP2 ... as removable drives (observed on a desktop install). Init-neutral: plain udev rules.
# /usr/sbin/horcrux-admin-groups (-r6): every administrator account (wheel / horcrux-admin / patronus-admin member, UID >= 1000) is in the portage group, so
#   equery and eix work without sudo. The installers create the first administrator that way; pkg_postinst fixes existing installs on their next update, and
#   /etc/portage/postsync.d/60-horcrux-admin-groups re-checks after every tree sync (daily via horcrux-autoupdate), so an admin added later by hand is
#   covered too. gentoolkit (equery) and eix are part of core for the same reason; pkg_postinst builds the eix cache when it is missing.
# /etc/rc.conf.d/horcrux-host.conf (-r7): rc_sys="" so OpenRC never decides a Horcrux host is a container. An empty /.dockerenv from the image build
#   made OpenRC report "docker" and skip devfs, udev, udev-trigger, root (rw remount), localmount, fsck, hostname, modules: read-only root, no NIC driver,
#   only `lo`. The images wrote rc_sys="" into /etc/rc.conf, which sys-apps/openrc owns; accepting the ._cfg0000_rc.conf of an OpenRC update dropped it
#   (the diff `rc_sys=""` -> `#rc_sys=""` reads like a comment change). pkg_postinst also deletes a leftover container marker on a booted host.
# sys-apps/horcrux-be (-r8): the boot-environment tool is its own updatable package: every boot environment keeps its previous kernel in the menu, new kernels boot once as a trial.
# /etc/kernel/postinst.d + postrm.d/91-horcrux-boot-entry (-r7): installs without boot environments (XFS/ext4/LVM) had no hook that refreshes grub.cfg
#   (installkernel is built -grub because of the BE installs), so a kernel update was installed and never booted. BE installs keep 90-horcrux-be.
# /usr/sbin/horcrux-vm-host (-r19): `horcrux-vm-host on|off|status` is the "Run virtual machines on this computer" switch of the desktop installer, usable any time
#   afterwards: on = enable + start libvirtd, horcrux-api, horcrux-guests, horcrux-ha-fence (what a server install enables) and put the sudo user in horcrux-admin;
#   off = disable at boot, and with guests running it asks before stopping anything (never stops or deletes a guest unasked). OpenRC and systemd.
# /usr/sbin/horcrux-doctor + /etc/portage/postsync.d/60-horcrux-doctor (-r8): `horcrux-doctor portage-config` warns when a file or directory under
#   /etc/portage cannot be read by members of the portage group (a hand-placed package.use written under umask 077 made `emerge -p` fail for an
#   administrator with "Permission denied"). It judges access the way the kernel does (every directory searchable, the file's own group class decides,
#   symlinks followed), skips secrets (gnupg, auth.conf, key/token-like names), and `--fix` only adds read/search bits to root-owned entries inside
#   /etc/portage. The sync hook records the result in /var/lib/horcrux/doctor/portage-config.json. Init-neutral (plain script, no service).
# horcrux-doctor x11-scale (-r10): `horcrux-doctor x11-scale [--user U]` runs gnome-session-openrc-helper x11-scale-status as each logged-in GNOME user
#   (read-only; prints the helper's OK/FAIL lines, exit 1 on FAIL; skips cleanly on systemd, without the helper or without a GNOME session).
# /etc/grub.d/11_horcrux_unattended (-r9): installs without boot environments boot unattended when a kernel fails to load. GRUB turns its countdown
#   off for good once an automatic boot attempt comes back to the menu, and stock grub-mkconfig output has no `fallback`: one unloadable default
#   kernel left the machine at a menu with no timer until someone pressed a key. The script adds `fallback` (entry NUMBERS of the other kernels,
#   newest first, recovery entries skipped, the default left out at boot time so GRUB_DEFAULT=saved and next_entry keep working) and a retry entry
#   that reloads the menu and restarts the machine after RETRY_ROUNDS rounds. Older kernels are top-level entries only with GRUB_DISABLE_SUBMENU=y:
#   the installer writes it, and pkg_postinst adds it to /etc/default/grub when that file does not set it either way (an explicit choice is kept),
#   then refreshes /boot/grub/grub.cfg through 91-horcrux-boot-entry (never a reboot). Settings: /etc/conf.d/horcrux-boot-entry. QEMU gate:
#   build/live-iso/common/grub-autoboot-test.py --mode mkconfig (the image's own grub-mkconfig + scripts, booted with no key pressed).
# OpenZFS 2.4 (-r10): ::gentoo merged the kernel module into sys-fs/zfs (USE=modules; sys-fs/zfs-2.4 blocks the retired sys-fs/zfs-kmod). package.use
#   now sets `sys-fs/zfs rootfs dist-kernel modules`. /etc/portage/package.env/horcrux-core builds sys-fs/zfs outside the ccache wrapper (the module
#   build fails in it, as zfs-kmod's did: the images had `sys-fs/zfs-kmod noccache.conf`). Installs made with 2.3 also carry the image's
#   /etc/portage/package.mask/zfs (the 2.3 pair mask) and sys-fs/zfs-kmod in the world file: horcrux-autoupdate (-r6) undoes both once before its
#   update; pkg_postinst tells an administrator who updates by hand. No pool is ever upgraded (a 2.4 install imports 2.3 and 2.4 pools as they are).
# sys-apps/horcrux-netguard (-r15): the management network checks itself at every boot (address on the management NIC / bond / VLAN, not 169.254, default route, DNS,
#   web UI answers on that address), repairs once, falls back to the last known good configuration and puts a plain notice with the exact fix on the console;
#   `horcrux doctor [--repair] [--bundle]` and a rollback timer for network changes. A fresh image and a plain `emerge -uDN @world` both bring it in.
# sys-apps/horcrux-gpu (-r18): VIDEO_CARDS from the GPUs the machine really has (PCI ids + bound driver; Intel, AMD, NVIDIA proprietary/nouveau, hybrids,
#   virtual GPUs, none, vfio-pci passthrough), written as a Portage profile layer so the administrator's make.conf still wins, with the exceptions
#   (hwloc, mutter) and the pins that keep libdrm/libclc on the flag set the binary host builds. Every install, headless included: a headless GPU node
#   needs `hashcat`/CUDA tools built the right way too. `horcrux doctor` shows the result.
# horcrux-restore-dev + postsync-restore-dev (-r26, an owner desktop, 2026-12-31: "eix-sync has warnings"): the post-sync hook is right and quiet. (1) missing_libs no longer calls a
#   vendor tree (/opt), another ABI (android-studio's phone tools), a QA_PREBUILT file, an Android SONAME (libandroid.so, liblog.so) or a file with its own
#   RPATH/RUNPATH a broken package, and a NEEDED entry with a path (neovim: /usr/lib64/lua/5.1/lpeg.so) is looked up as that path: the false "installed packages
#   already miss a shared library, repairing" and the reinstall of android-studio at every sync are gone; real damage is still found and repaired. (2) Every emerge
#   of the tool runs in a clean environment (Portage hands its hooks PORTAGE_DEBUG=0, which turned /usr/bin/getuto's shell trace on: 700 lines) and its output goes
#   to /var/log/horcrux-restore-dev.log; the terminal gets nothing on a normal sync, one line when something was put back, one sentence when the owner has to act.
#   (3) a plan that fails logs its first useful line, not the last three. (4) a sync that changed nothing (repositories, world, installed packages, binhost index)
#   is skipped at once; a repair that failed is not tried again at every sync.
# horcrux-restore-dev (-r19): a library that goes missing during the restore (libnghttp3.so.9: git-remote-https and so every `emaint sync` broke after an
#   interrupted run, nightly 15251) is repaired from the binhost WITH its dependencies, also at the start of the next run, not only the consumer alone.
# horcrux-restore-dev (-r20, upgrade-path nightly 60222): a source build the tool itself has to make (no binary anywhere) runs with its dependencies and build
#   dependencies, never --nodeps (evolution-data-server had no cmake, mutter no graphene: the gnome-shell build after them lacked clutter/clutter.h); the consumer
#   reinstall of the repair step uses binaries only (vte, gnome-console, thermald were compiled without dependencies); and the headers needed by packages our binhost
#   publishes are restored too, because Portage compiles them when that host's index cannot be read (HTTP 530 for minutes: cowsql died on raft.h).
# horcrux-restore-dev (-r21, update test of 2026-12-27): it merged binhost binaries with `--nodeps`, so a binary built with more dependencies than the
#   installed system (net-misc/curl with nghttp2/nghttp3/ngtcp2) was merged without them and qemu-img, qemu-system, libvirtd and horcrux-api could not
#   load libnghttp3.so.9 for minutes (the repair step failed on a masked consumer). Now: dependencies come with the binary (library before its users),
#   the plan is checked against the binaries' REQUIRES before anything is merged (a binary that would break a program stays out), the consumer repair is
#   per package, /run/horcrux-package-update tells horcrux-api a package update is running, `horcrux-restore-dev --repair`. New: horcrux-libcheck
#   (does every program a node needs load its libraries; used by horcrux-autoupdate and the update tests).
# horcrux-restore-dev (-r22): the sync hook restores the development files for EVERY package the plan takes as a binary too, not only for the planned compiles
#   and the ones our own binhost publishes: a binary the binhost cannot deliver at run time (it lags the tree, its index changed, a 5xx) is compiled, and on the
#   slimmed gnome-light/XFCE images that died in configure: sys-auth/polkit-128-r1 "Can't find expat.h" (2026-12-18 baseline image). `--build CAT/PF` restores what
#   one package needs. (A hook right before the build cannot do it: an emerge inside a running emerge never finishes.)
# horcrux-restore-dev (-r27): the ~450 binary merges run with --jobs=N --load-average=N+2 and FEATURES parallel-fetch parallel-install (N = min(4, CPUs), HORCRUX_RESTORE_JOBS=1
#   turns it off): the step took 33 to 42 min one package after the other (migrate-old-installs run 72583). Ordering by dependencies and the library check before the merge are unchanged.
# /usr/sbin/horcrux-fix-modes (-r24): the image build copied a git checkout's directory modes (umask 002) onto /etc, /usr, /usr/bin, /usr/lib ... (Docker
#   `COPY dir/ /`), so installed systems had them 0775 (sshd refuses certificate logins with a group-writable /etc; found on an installed owner machine 2026-12-30). The image
#   build is fixed (common/normalize-fs-perms.sh); pkg_postinst repairs the installed systems, so a normal package update does it: the modes of /, /etc,
#   /etc/ssh, /usr (group/other write off, nothing else), /root only when writable, and the packaged root:root regular files and directories under /etc and /usr
#   that are group-writable (group write off). Unpackaged paths are never touched; /etc/horcrux/modes-keep lists packaged paths to leave alone.
# /etc/libvirt/lxc and /etc/libvirt/storage (-r25, 2026-12-31): the fresh-install gate (qemu-test.py health, run 71668) found both 0775 on a new install. Not the
#   image (the published 2026-12-26 image has no such directory; /etc and /usr there are 0755) and not our code: libvirtd makes them itself the first time it
#   starts (lxc and storage drivers), and makes them group-writable. The package now owns them (root:root 0755, with the autostart directories below them) so
#   they exist with the right mode before libvirtd ever runs, and an installed system that already has them 0775 gets them repaired by horcrux-fix-modes
#   in pkg_postinst (they are packaged paths now), i.e. by the normal package update.
# sys-apps/horcrux-motd (-r12): installed hosts get a dynamic login message and a pre-login authorized-use banner instead of the live medium's motd.
RDEPEND="
	acct-group/portage
	app-portage/eix
	app-portage/gentoolkit
	dev-lang/python
	sys-apps/kmod
	sys-process/procps
	sys-apps/shadow
	sys-auth/horcrux-ssh-pam
	net-misc/chrony
	net-misc/horcrux-time
	net-misc/horcrux-chrony-nm
	sys-apps/horcrux-firstboot
	sys-apps/horcrux-netguard
	sys-apps/horcrux-repo-config
	sys-apps/horcrux-gpu
	sys-apps/horcrux-backup
	sys-fs/zfs
	sys-kernel/dracut
	sys-kernel/installkernel
	dev-util/pahole
	sys-apps/horcrux-release
	sys-apps/horcrux-motd
	sys-apps/horcrux-autoupdate
	sys-apps/horcrux-be
"

src_install() {
	dosbin "${FILESDIR}"/horcrux-watchdog
	newinitd "${FILESDIR}"/horcrux-watchdog.initd horcrux-watchdog
	newconfd "${FILESDIR}"/horcrux-watchdog.confd horcrux-watchdog
	systemd_dounit "${FILESDIR}"/horcrux-watchdog.service
	# Apply this file with sysctl -e when the feeder starts. procps --system
	# can return failure for missing kernel features despite the '-' prefix.
	insinto /usr/share/horcrux
	doins "${FILESDIR}"/70-horcrux-watchdog.conf

	insinto /etc/portage/package.use
	newins "${FILESDIR}"/package.use horcrux-core
	insinto /etc/portage/env
	newins - horcrux-noccache.conf <<-EOF
		# owned by sys-apps/horcrux-core: kernel-module builds (sys-fs/zfs USE=modules) fail inside the ccache wrapper toolchain
		FEATURES="-ccache"
	EOF
	insinto /etc/portage/package.env
	newins - horcrux-core <<-EOF
		# owned by sys-apps/horcrux-core
		sys-fs/zfs horcrux-noccache.conf
	EOF
	insinto /etc/docker
	newins "${FILESDIR}"/docker-daemon.json daemon.json
	insinto /etc/rc.conf.d
	newins "${FILESDIR}"/containerd-rc.conf horcrux-containerd.conf
	newins "${FILESDIR}"/host-rc.conf horcrux-host.conf
	exeinto /etc/kernel/postinst.d
	newexe "${FILESDIR}"/horcrux-boot-entry 91-horcrux-boot-entry
	exeinto /etc/kernel/postrm.d
	newexe "${FILESDIR}"/horcrux-boot-entry 91-horcrux-boot-entry
	insinto /etc/conf.d
	newins "${FILESDIR}"/horcrux-boot-entry.confd horcrux-boot-entry
	exeinto /etc/grub.d
	newexe "${FILESDIR}"/grub-unattended 11_horcrux_unattended
	insinto /usr/lib/udev/rules.d
	doins "${FILESDIR}"/80-horcrux-udisks-hide.rules
	dosbin "${FILESDIR}"/horcrux-admin-groups "${FILESDIR}"/horcrux-vm-host
	dosbin "${FILESDIR}"/horcrux-doctor "${FILESDIR}"/horcrux-restore-dev "${FILESDIR}"/horcrux-libcheck "${FILESDIR}"/horcrux-fix-modes
	exeinto /etc/portage/postsync.d
	newexe "${FILESDIR}"/postsync-admin-groups 60-horcrux-admin-groups
	newexe "${FILESDIR}"/postsync-doctor 60-horcrux-doctor
	# -r13: the slimmed image lacks /usr/include (vdb-prune.py): give back the headers the coming update's source builds need, after every sync
	newexe "${FILESDIR}"/postsync-restore-dev 70-horcrux-restore-dev
	# marker: this is a Horcrux install (the installer, the QEMU gates and `horcrux-time-config` read it)
	insinto /usr/share/horcrux
	newins - core-release <<-EOF
		horcrux-core ${PVR}
	EOF
	# libvirtd would create these 0775 on its first start (see -r25 above)
	diropts -m0755 -o root -g root
	keepdir /etc/libvirt/lxc /etc/libvirt/lxc/autostart /etc/libvirt/storage /etc/libvirt/storage/autostart
}

pkg_postinst() {
	systemd_enable_service multi-user.target horcrux-watchdog.service
	# Install once for fresh and existing OpenRC hosts. Keep later runlevel edits.
	local rl=${EROOT%/}/etc/runlevels/default
	if [[ -d ${rl} && ! -e ${EROOT%/}/var/lib/horcrux/watchdog-openrc-enabled ]]; then
		if [[ -L ${rl}/horcrux-watchdog ]] || ln -s /etc/init.d/horcrux-watchdog "${rl}/horcrux-watchdog"; then
			mkdir -p "${EROOT%/}/var/lib/horcrux" &&
				touch "${EROOT%/}/var/lib/horcrux/watchdog-openrc-enabled"
		fi
	fi

	# directory and packaged-path modes the older image builds left group-writable (never on an image build: ROOT is set there and the build normalises itself)
	if [[ -z ${ROOT} ]]; then
		local fm
		while IFS= read -r fm; do
			[[ -n ${fm} ]] && elog "${fm}"
		done < <("${EROOT%/}"/usr/sbin/horcrux-fix-modes 2>&1)
	fi

	elog "Horcrux core installed. Check the clock rules: horcrux-time-config check; enable at boot: rc-update add chronyd default; rc-update add horcrux-timesync default;"
	elog "rc-update add horcrux-firstboot default (the installer does all three)."
	udev_reload
	# a container marker on a BOOTED host is a leftover of the image build (`docker export` adds /.dockerenv); OpenRC and systemd both read it as "running in
	# a container". PID 1 being a real init tells a booted machine from the image-build container (whose PID 1 is a shell), where nothing is removed.
	if [[ -z ${ROOT} || ${ROOT} == / ]]; then
		local pid1 m
		pid1=$(readlink /proc/1/exe 2>/dev/null)
		case ${pid1##*/} in
			init|openrc-init|systemd)
				for m in /.dockerenv /run/.containerenv; do
					if [[ -f ${m} && ! -s ${m} ]]; then
						rm -f "${m}" && elog "removed the leftover container marker ${m} (OpenRC/systemd read it as 'running in a container')"
					fi
				done
				;;
		esac
	fi
	# re-evaluate the already-present disks now (no reboot, no session restart) so udisks drops the system storage at once
	if [[ -z ${ROOT} ]] && command -v udevadm >/dev/null 2>&1; then
		udevadm trigger --subsystem-match=block --action=change || true
	fi
	# administrators into the portage group (idempotent; also run after every tree sync)
	local line
	while IFS= read -r line; do
		[[ -n ${line} ]] && elog "horcrux-admin-groups: ${line}"
	done < <(ROOT="${EROOT}" "${EROOT%/}"/usr/sbin/horcrux-admin-groups 2>&1)
	# boot menu without boot environments (grub-mkconfig): every kernel a top-level entry so GRUB can fall back to the previous one, then a fresh
	# grub.cfg with the fallback chain. Boot-environment installs (horcrux-be owns a static menu) and image builds (ROOT set) are left alone.
	if [[ -z ${ROOT} && ! -e /etc/horcrux/be.conf && ! -e /etc/kernel/postinst.d/90-horcrux-be && -f /etc/default/grub ]]; then
		if ! grep -qE '^[[:space:]]*(export[[:space:]]+)?GRUB_DISABLE_SUBMENU=' /etc/default/grub; then
			printf '\n# sys-apps/horcrux-core: every kernel is a top-level boot menu entry, so GRUB falls back to the previous kernel on its own\nGRUB_DISABLE_SUBMENU=y\n' \
				>> /etc/default/grub && elog "/etc/default/grub: GRUB_DISABLE_SUBMENU=y (older kernels are automatic fallbacks)"
		fi
		"${EROOT%/}"/etc/kernel/postinst.d/91-horcrux-boot-entry refresh
	fi
	# OpenZFS 2.3 -> 2.4: a world entry of the retired sys-fs/zfs-kmod (or the 2.3 images' pair mask) keeps `emerge -uDN @world` from updating ZFS
	if [[ -z ${ROOT} ]] && grep -qx 'sys-fs/zfs-kmod' "${EROOT}"/var/lib/portage/world 2>/dev/null; then
		elog "OpenZFS 2.4 carries its kernel module in sys-fs/zfs: horcrux-autoupdate retires sys-fs/zfs-kmod on its next run. Updating by hand:"
		elog "  emerge --deselect sys-fs/zfs-kmod; rm /etc/portage/package.mask/zfs (if it only holds the >=sys-fs/zfs-2.4 pair mask); emerge -uDN @world"
		elog "Existing pools keep their features: do not upgrade a pool's features while an older OpenZFS (or GRUB) must still read it."
	fi
	# eix answers only from its cache: build it once so `eix` works right away (eix's own post-sync hook keeps it current). Only on a booted install
	# (firstboot done), never during an image build, whose tree is not shipped
	if [[ -z ${ROOT} ]] && [[ -e /var/lib/horcrux/firstboot-done ]] && [[ ! -s /var/cache/eix/portage.eix ]] && command -v eix-update >/dev/null 2>&1; then
		eix-update -q >/dev/null 2>&1 && elog "eix cache built (eix-update)" || ewarn "eix-update failed: run it once by hand"
	fi
}
