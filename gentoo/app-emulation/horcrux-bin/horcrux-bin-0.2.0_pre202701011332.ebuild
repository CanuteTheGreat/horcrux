# Copyright 2026 Errant Solutions
# Distributed under the terms of the GNU General Public License v2

EAPI=8

inherit pam systemd

DESCRIPTION="Horcrux manager (API server, web UI, CLI), prebuilt: the package every Horcrux edition installs so the node can join a cluster"
HOMEPAGE="https://github.com/CanuteTheGreat/horcrux"

# WHY A -bin PACKAGE (lab finding 2026-11-05, "app-emulation/horcrux is masked ~amd64 and installed in no laptop edition"):
#  - app-emulation/horcrux-9999 / -0.1.0 build the whole workspace (cargo + wasm UI, ~1 h and several GB of RAM) with the network at build time:
#    not something a 4-8 GB laptop, a CI image layer or `emerge -uDN @world` can do, and it was never keyworded for a stable arch.
#  - The image build already cross-builds the manager on Debian bookworm with a portable CPU baseline (build/live-iso/project/Dockerfile.app, checked by
#    check-cpu-baseline.py) and leaves it as one tarball: /usr/share/horcrux/prebuilt/horcrux-manager-<arch>.tar.zst. THIS package installs that
#    tarball, so the manager is a real, owned, upgradable, removable Portage package (qlist -I app-emulation/horcrux-bin) in the server AND the desktop
#    editions (sys-apps/horcrux-core's image layer emerges it), with the runtime dependencies (qemu with SPICE, libvirt, bridge, dnsmasq, nfs-utils for shared storage) declared.
#  - A source build stays available: app-emulation/horcrux (blocked by this package, both install /usr/bin/horcrux-api).
# Upgrade on an installed machine: put a newer tarball in /usr/share/horcrux/prebuilt/ (or HORCRUX_MANAGER_TARBALL=/path) and `emerge -1 horcrux-bin`;
# without one the daily-image asset is fetched (HORCRUX_MANAGER_URL, default below).
#
# STALE BINPKGS (lab 2026-11-10): this ebuild used to be ONE version (0.1.0) for every tarball. On a host with FEATURES=buildpkg and
# --usepkg/--getbinpkg (the lab laptops, any binhost user) the first install left a binary package 0.1.0 behind and every later
# `emerge -1 horcrux-bin` silently reinstalled THAT package, never reading the new tarball (the rolling upgrade 'installed' the old sha).
# Portage matches binary packages by CPV, so the version must change with the tarball. THIS FILE IS THE TEMPLATE (and the lowest-version
# fallback for a tree without a cut ebuild: image builds from a local tarball). bump-horcrux-bin.sh (this directory) cuts the real ones:
#   daily    horcrux-bin-<X.Y.Z>_pre<YYYYMMDDHHMM>   whenever the published daily manager tarball changes (bump-horcrux-bin workflow);
#            X.Y.Z = the Cargo version without -dev, i.e. the release the dailies lead up to: above the last release, below that release
#   release  horcrux-bin-<X.Y.Z>                      cut by the weekly release job from the tarball published with the vX.Y.Z release
# Which of them a machine installs is the update policy (horcrux-update-policy-20261223), not this ebuild.
# Order table and proof: docs/VERSIONING.md, ci/relkit.py check-order.
# The two HORCRUX_MANAGER_SHA256_* values are filled in by the bump script (empty here): a tarball FETCHED by URL must match the build
# this version was cut for (a replaced daily asset fails loudly instead of installing under the wrong version).
HORCRUX_MANAGER_SHA256_x86_64="3098ef2161ced9e37bcee5af7804438b3f2e120bec4a64fe3c390ce66a6057d4"
HORCRUX_MANAGER_SHA256_aarch64="1e3f385b6c93749d7d3293cfde48a22018f03d52d53eab20bdd207a570638a50"
# "1" in a version cut for a payload (ci/payload-publish.sh): its tarball is the immutable asset horcrux-manager-${PV}-<arch>.tar.zst of the release `daily`,
# signed and pinned by the two checksums above, so a mismatch is an error exactly like a release asset. Empty: the rolling daily asset (older cuts, 0.1.0).
HORCRUX_MANAGER_IMMUTABLE="1"
RESTRICT="network-sandbox mirror strip"    # tarball fetch at src_unpack; the binaries are already stripped/cross built
LICENSE="GPL-2"
SLOT="0"
KEYWORDS="amd64 arm64 riscv"
# The prebuilt manager always has the SAN API (/api/san/*, a default feature); USE=san only pulls the host tools it drives
# (iSCSI initiator, dm-multipath, lvmlockd + sanlock for shared VGs, blkdiscard). Without them the API answers 424.

# security: the vulnerability scanner (Grype) behind Security > Vulnerabilities, on by default so every edition can scan images, containers and VMs.
# The scanning code is always in the manager; without the scanner the page says so. Offline databases: docs/SECURITY-SUITE.md.
IUSE="+lxc san +security"

# ffmpeg[vpx,x264]: the Horcrux Console encodes guest screens with an ffmpeg child process (H.264, VP8 fallback);
# QEMU's D-Bus display (gio + gdbus-codegen, always on in the Gentoo ebuild) is its frame source.
# qemu[zstd]: qcow2 images with zstd compression (libvirt / virt-manager default on some distros) are imported with qemu-img; without
# USE=zstd qemu-img answers "unknown compression type: 1" and the VM importer cannot read the disk (owner-ws 2026-11-12).
# lxc: the manager's LXC backend (system containers, Proxmox `pct` parity, docs/LXC.md) and the Proxmox importer's CT path drive
# lxc-create/-start/-attach/-info/-checkpoint; without the tools GET /api/lxc/host answers available=false and every imported CT is refused.
# On by default in every edition (small: lxc + libcap/libseccomp); Incus/Podman/Buildah stay in sys-apps/horcrux-role-containers.
RDEPEND="
	app-emulation/horcrux-guest-tools-iso
	acct-group/horcrux-admin
	acct-user/horcrux-relay
	acct-user/horcrux
	acct-group/kvm
	app-arch/zstd
	app-emulation/libvirt[qemu]
	app-emulation/qemu[spice,usbredir,virtfs,vnc,zstd]
	sys-apps/acl
	sys-apps/util-linux
	media-video/ffmpeg[vpx,x264]
	net-dns/dnsmasq
	net-fs/nfs-utils
	net-misc/bridge-utils
	sys-apps/iproute2
	sys-auth/pambase
	sys-libs/pam
	sys-process/criu
	virtual/libudev
	security? ( app-containers/grype-bin )
	lxc? ( app-containers/lxc[caps,tools] )
!app-emulation/horcrux
	san? (
		sys-apps/nvme-cli
		sys-apps/util-linux
		sys-block/open-iscsi
		sys-cluster/sanlock
		sys-fs/lvm2[lvm,sanlock]
		sys-fs/multipath-tools
	)
"
BDEPEND="app-arch/zstd net-misc/curl"

S="${WORKDIR}/root"

_tarball_name() { echo "horcrux-manager-$(uname -m).tar.zst"; }

# daily builds (and the 0.1.0 template) fetch the rolling daily asset; a release fetches the asset of ITS tag, which never changes
_is_release() { [[ ${PV} != 0.1.0 && ${PV} != *_pre* && ${PV} != *_p[0-9]* ]]; }
_default_url() {
	if [[ -n ${HORCRUX_MANAGER_IMMUTABLE:-} ]]; then
		echo "https://github.com/CanuteTheGreat/horcrux/releases/download/daily/horcrux-manager-${PV}-$(uname -m).tar.zst"
	elif _is_release; then
		echo "https://github.com/CanuteTheGreat/horcrux/releases/download/v${PV}/horcrux-manager-v${PV}-$(uname -m).tar.zst"
	else
		echo "https://github.com/CanuteTheGreat/horcrux/releases/download/daily/horcrux-manager-daily-$(uname -m).tar.zst"
	fi
}

src_unpack() {
	local t="${HORCRUX_MANAGER_TARBALL:-${EPREFIX}/usr/share/horcrux/prebuilt/$(_tarball_name)}"
	mkdir -p "${S}" || die
	if [[ ! -s ${t} ]]; then
		local url="${HORCRUX_MANAGER_URL:-$(_default_url)}"
		einfo "no local manager tarball (${t}): fetching ${url}"
		t="${T}/$(_tarball_name)"
		curl -fsSL --retry 3 -o "${t}" "${url}" || die "no manager tarball: put $(_tarball_name) in ${EPREFIX}/usr/share/horcrux/prebuilt/ or set HORCRUX_MANAGER_TARBALL"
		local want_var="HORCRUX_MANAGER_SHA256_$(uname -m)" want got
		want=${!want_var}
		if [[ -n ${want} && -z ${HORCRUX_MANAGER_URL} ]]; then
			got=$(sha256sum "${t}" | cut -d' ' -f1)
			if [[ ${got} != "${want}" ]] && { _is_release || [[ -n ${HORCRUX_MANAGER_IMMUTABLE:-} ]]; }; then
				die "the release tarball ${url} does not match the checksum this ebuild was cut for (expected ${want}, got ${got}): a release asset must never change"
			elif [[ ${got} != "${want}" ]]; then
				# The daily asset is republished on every main build, several times a day, and the overlay only learns of it at the next
				# bump + sync (up to ~2 h): a dying unpack made every `emerge -u @world` in that window fail (lab madammalkins j02219/j02103).
				# The republished tarball is always the newer build, so install it and say so; the real sha goes into the release marker,
				# and the next stamped version (cut for this sha) is still an upgrade for Portage.
				ewarn "the daily manager tarball was republished after ${PVR} was cut (sha256 ${got}, expected ${want}): installing the newer build; \`emaint sync -r horcrux\` brings the ebuild cut for it"
			fi
			HORCRUX_FETCHED_SHA256=${got}
		fi
	fi
	tar --zstd -xf "${t}" -C "${S}" --no-same-owner || die "unpacking ${t} failed"
	# sanity: a tarball of another layout must fail here, not leave a half manager
	[[ -x ${S}/usr/bin/horcrux-api && -x ${S}/usr/bin/horcrux && -d ${S}/usr/share/horcrux/ui ]] || die "${t} lacks usr/bin/horcrux-api, usr/bin/horcrux or usr/share/horcrux/ui"
}

src_install() {
	cp -a "${S}"/. "${ED}"/ || die
	# the prebuilt tree may carry the image's own init script; keep it executable
	[[ -e ${ED}/etc/init.d/horcrux-api ]] && fperms 0755 /etc/init.d/horcrux-api
	[[ -e ${ED}/etc/init.d/horcrux-guests ]] && fperms 0755 /etc/init.d/horcrux-guests
	# The HA fence agent (`horcrux-api ha-fence-agent`) is its own boot service: it answers the cluster leader's GET /attest (:8026) and kills the
	# HA guests of a node whose manager hung, WITHOUT the manager (j01743/j02106: a node rebooted with its manager down was held 322 s). The package
	# always installs it from files/ (a tarball built before it existed has no copy), and the unit/script are the ones the manager itself
	# rewrites at start (ha_fence_agent.rs ensure_service), so the two never disagree (test_ha_fence_packaging).
	# The console relay (VNC/serial WebSocket) runs as the unprivileged account acct-user/horcrux-relay; units and script come from files/.
	# A tarball built before the split has no relay binary: then no unit is installed (the API relays consoles itself, as root, as before).
	if [[ -x ${S}/usr/bin/horcrux-relay ]]; then
		rm -f "${ED}"/etc/init.d/horcrux-relay
		newinitd "${FILESDIR}"/horcrux-relay.initd horcrux-relay
		systemd_dounit "${FILESDIR}"/horcrux-relay.service
	else
		ewarn "this manager tarball has no horcrux-relay: consoles are relayed by horcrux-api itself (as root) until a newer tarball is installed"
	fi
	# The privileged helper for the unprivileged switch (docs/HORCRUX-PRIVILEGES.md): installed idle. The manager still runs as root until the
	# owner turns the switch on; a tarball built before the helper existed has no binary, then nothing is installed.
	if [[ -x ${S}/usr/bin/horcrux-helperd ]]; then
		rm -f "${ED}"/etc/init.d/horcrux-helper
		newinitd "${FILESDIR}"/horcrux-helper.initd horcrux-helper
		systemd_dounit "${FILESDIR}"/horcrux-helper.service
		insopts -m 0644
		insinto /usr/share/horcrux/unprivileged
		doins "${FILESDIR}"/horcrux-api-unprivileged.conf
		# the helper's policy: root's, closed to every other account (the daemon refuses to start otherwise)
		insinto /etc/horcrux/helper
		newins "${FILESDIR}"/horcrux-helper-policy.toml policy.toml
	fi
	rm -f "${ED}"/etc/init.d/horcrux-ha-fence
	newinitd "${FILESDIR}"/horcrux-ha-fence.initd horcrux-ha-fence
	systemd_dounit "${FILESDIR}"/horcrux-ha-fence.service
	# the manager and the guest save/resume service: the image tarball carries only the OpenRC scripts, so the units come from files/
	systemd_dounit "${FILESDIR}"/horcrux-api.service "${FILESDIR}"/horcrux-guests.service
	# udev must not rewrite the MAC of VM tap/macvtap devices (see the file)
	insinto /usr/lib/systemd/network
	doins "${FILESDIR}"/10-horcrux-tap.link
	keepdir /etc/horcrux/ssl /var/lib/horcrux /var/log/horcrux
	fperms 0700 /etc/horcrux/ssl
	# PAM realm (host accounts): the "horcrux" PAM service, same as the source ebuild
	pamd_mimic_system horcrux auth account
	insinto /etc/portage/package.use
	newins "${FILESDIR}"/package.use horcrux-manager
	# The shipped default of /etc/horcrux/config.toml. It is NOT installed into /etc (the daemon's built-in defaults apply when the file
	# is absent, and a protected-config copy there would only produce ._cfg files): `horcrux-api config-merge` (pkg_postinst, the web
	# update tasks, horcrux-autoupdate, `horcrux update`) merges it three-way into the admin's file and never replaces that file.
	# Kept equal to horcrux-api/config.example.toml (ci/config-merge-proof.sh checks it).
	insinto /usr/share/horcrux/defaults
	doins "${FILESDIR}"/config.toml
	# /etc/horcrux-release (symlink to /usr/lib/horcrux-release, so CONFIG_PROTECT never freezes it): the build record (docs/VERSIONING.md). Commit and commit time come from the build-info file the image build put into the
	# tarball (usr/share/horcrux/build-info, written from the commit that was built); the channel is the BINARY's truth (build-info; an image built between a release ebuild and the next daily cut holds a daily tarball under the release version), the package version (_pre/_p = daily) only when the tarball does not say. A tarball
	# without the file (built before it existed) records "unknown", never a guess.
	local k v b_commit=unknown b_epoch=unknown b_version=${PV%%_*} b_chan=unset
	if [[ -f ${S}/usr/share/horcrux/build-info ]]; then
		while IFS='=' read -r k v; do
			case ${k} in
				COMMIT) b_commit=${v} ;;
				BUILD_EPOCH) b_epoch=${v} ;;
				VERSION) b_version=${v} ;;
				CHANNEL) [[ ${v} == release || ${v} == daily ]] && b_chan=${v} ;;
			esac
		done < "${S}"/usr/share/horcrux/build-info
	fi
	[[ ${b_chan} == unset && ( ${PV} == *_pre* || ${PV} == *_p[0-9]* ) ]] && b_chan=daily
	[[ ${b_chan} == unset ]] && { [[ ${PV} == 0.1.0 ]] && b_chan=unknown || b_chan=release; }
	[[ ${b_commit} =~ ^[0-9a-f]{7,40}$ ]] || b_commit=unknown
	[[ ${b_epoch} =~ ^[0-9]{1,12}$ ]] || b_epoch=unknown
	insinto /usr/lib
	newins - horcrux-release <<-EOF
		# Horcrux build record (docs/VERSIONING.md), written by the package
		HORCRUX_VERSION=${b_version}
		HORCRUX_CHANNEL=${b_chan}
		HORCRUX_COMMIT=${b_commit}
		HORCRUX_BUILD_EPOCH=${b_epoch}
		HORCRUX_BUILD_TIME="$([[ ${b_epoch} == unknown ]] && echo unknown || TZ=America/Los_Angeles date -d "@${b_epoch}" '+%Y-%m-%d %H:%M %Z')"
		HORCRUX_PACKAGE=${PF}
	EOF
	dosym ../usr/lib/horcrux-release /etc/horcrux-release
	# marker read by the lab (cluster-prereq) and the QEMU gates
	insinto /usr/share/horcrux
	newins - manager-release <<-EOF
		horcrux-bin ${PVR}
		${HORCRUX_FETCHED_SHA256:+tarball-sha256 ${HORCRUX_FETCHED_SHA256}}
	EOF
}

pkg_preinst() {
	# merge base: the default of the version being replaced, unless a previous merge already recorded one (see horcrux-api config-merge)
	if [[ -z ${ROOT} && -f ${EROOT}/usr/share/horcrux/defaults/config.toml && ! -f ${EROOT}/var/lib/horcrux/config-base/config.toml ]]; then
		mkdir -p "${EROOT}"/var/lib/horcrux/config-base && cp -p "${EROOT}"/usr/share/horcrux/defaults/config.toml "${EROOT}"/var/lib/horcrux/config-base/config.toml
	fi
	# /etc/conf.d/horcrux-api is the HOST's file (admin groups, rate limits, lab ADMIN_PASSWORD): the tarball carries the image's stock copy, which
	# made every emerge leave a ._cfg0000_horcrux-api that, accepted, drops the host's active lines. Ship it only where none exists yet.
	# The previous version OWNS the file: when it is not in this version's image, Portage unmerges it (an unmodified file is removed, which
	# is how an update used to delete the host's config). Keep a copy and put it back in pkg_postinst, after the old version is gone.
	if [[ -e ${EROOT}/etc/conf.d/horcrux-api ]]; then
		rm -f "${ED}"/etc/conf.d/horcrux-api
		cp -p "${EROOT}"/etc/conf.d/horcrux-api "${T}"/horcrux-api.host || die
	fi
}

pkg_postinst() {
	# Merge the new shipped default into the live /etc/horcrux/config.toml (three-way; the admin's values stay, backup first, an invalid
	# result changes nothing) and resolve any ._cfg file for it. Never fails the merge of the package: a tarball built before the
	# subcommand existed simply has nothing to run. Both inits: no service is touched.
	if [[ -z ${ROOT} ]] && "${EROOT}"/usr/bin/horcrux-api config-merge --help >/dev/null 2>&1; then
		PVR=${PVR} "${EROOT}"/usr/bin/horcrux-api config-merge || ewarn "configuration merge did not complete: horcrux config merge --status, then docs/UPDATING.md"
	fi
	if [[ -e ${T}/horcrux-api.host && ! -e ${EROOT}/etc/conf.d/horcrux-api ]]; then
		cp -p "${T}"/horcrux-api.host "${EROOT}"/etc/conf.d/horcrux-api && elog "kept this host's /etc/conf.d/horcrux-api"
	fi
	# Enable the fence agent where HA can be configured: a node whose manager starts at boot (server editions, every cluster member: the manager
	# is enabled on create/join) also gets its fence agent in the default runlevel. A desktop edition without the manager enabled stays as is.
	# (A symlink, not rc-update: this also works with ROOT != /; the manager's ensure_service does the same at runtime.)
	local rl=${EROOT}/etc/runlevels/default
	if [[ -L ${rl}/horcrux-api && ! -e ${rl}/horcrux-ha-fence ]]; then
		ln -s /etc/init.d/horcrux-ha-fence "${rl}/horcrux-ha-fence" && elog "horcrux-ha-fence enabled in the default runlevel (the manager is)"
	fi
	# The console relay goes with the manager.
	if [[ -L ${rl}/horcrux-api && ! -e ${rl}/horcrux-relay && -e ${EROOT}/etc/init.d/horcrux-relay ]]; then
		ln -s /etc/init.d/horcrux-relay "${rl}/horcrux-relay" && elog "horcrux-relay (unprivileged console relay) enabled in the default runlevel (the manager is)"
	fi
	# Guest power: running VMs/containers are saved or shut down cleanly when the host goes down only while horcrux-guests is
	# started (OpenRC stops only started services); without it QEMU is simply killed at power-off. Enabled wherever the manager is.
	if [[ -L ${rl}/horcrux-api && ! -e ${rl}/horcrux-guests && -e ${EROOT}/etc/init.d/horcrux-guests ]]; then
		ln -s /etc/init.d/horcrux-guests "${rl}/horcrux-guests" && elog "horcrux-guests enabled in the default runlevel (the manager is)"
	fi
	# Messages. An update never enables or disables the manager and says nothing about starting it. Whether the manager is enabled is read from
	# the init system's own state: OpenRC runlevel symlink, or the systemd multi-user.target.wants link.
	local enabled=no first=no v
	[[ -L ${rl}/horcrux-api || -L ${EROOT}/etc/systemd/system/multi-user.target.wants/horcrux-api.service ]] && enabled=yes
	[[ -z ${REPLACING_VERSIONS} ]] && first=yes
	# MIGRATION applies only to a host coming from a release that still had the Horcrux-only accounts (before PAM logins).
	local migrate=no
	for v in ${REPLACING_VERSIONS}; do
		ver_test ${v} -lt 0.1.0_p202611122159 && migrate=yes
	done
	if [[ ${first} == yes && ${enabled} == no ]]; then
		elog "The Horcrux manager is installed but turned off. A personal computer should not offer a web admin page to its network unless the owner wants that."
		if [[ -d ${EROOT}/run/systemd/system ]] || ! [[ -x ${EROOT}/sbin/openrc ]]; then
			elog "To turn it on: systemctl enable --now libvirtd horcrux-api    # then https://<host> (ports 443 and 80; Settings > Web listeners)"
		else
			elog "To turn it on: rc-update add libvirtd default; rc-update add horcrux-api default; rc-service horcrux-api start    # then https://<host> (ports 443 and 80; Settings > Web listeners)"
		fi
	fi
	if [[ ${first} == yes || ${migrate} == yes ]]; then
		elog "Web UI login: sign in with a SYSTEM user (PAM service /etc/pam.d/horcrux) who is in the horcrux-admin or wheel group; there is no 'admin' account."
		elog "  gpasswd -a <user> horcrux-admin     # on every node: each node authenticates against its own users (or a shared SSSD/LDAP directory)"
		elog "  root cannot log in to the web UI unless [auth] allow_root = true in /etc/horcrux/config.toml; see docs/WEB-LOGIN-PAM.md"
	fi
	if [[ ${migrate} == yes ]]; then
		elog "MIGRATION: old Horcrux-only accounts keep working for this release (read-only); the legacy 'admin' is disabled by the first PAM administrator login."
	fi
}
