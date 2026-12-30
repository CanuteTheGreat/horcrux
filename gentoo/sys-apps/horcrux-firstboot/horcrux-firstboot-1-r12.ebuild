# Copyright 2026 Errant Solutions
# Distributed under the terms of the GNU General Public License v2

EAPI=8

inherit systemd

DESCRIPTION="Horcrux first boot: waits for a network without a time limit (headless-safe, never blocks boot), machine hooks, Portage tree sync"
HOMEPAGE="https://github.com/CanuteTheGreat/horcrux"
S="${WORKDIR}"

# -r12 (2026-12-30): the wait for "an emerge / emaint of somebody else" counts only processes of THIS system (same mount namespace). pgrep also saw an emerge
#   inside a container of the owner (or of other jobs on a shared build host), and the first boot waited up to 30 min for a process that cannot touch its tree.
# -r11 (2026-12-27): ONE writer of the Portage trees at a time. The first-boot tree sync (emerge-webrsync rewrites the live tree) took no lock and did not look for an
#   owner's `emaint sync` / `emerge`: both together left the tree without its profiles ("/etc/portage/make.profile is not a symlink", sync "Manifest verification failed",
#   migrate-old-installs run 64276, 3 legs). It now holds /run/lock/horcrux-tree-sync.lock (horcrux-autoupdate-1-r15 holds it too), starts only when no emerge, emaint or
#   emerge-webrsync of somebody else runs, and says why it waits (at most 30 min, so a stuck process cannot hold the first boot).
# -r7: /etc/init.d/horcrux-podman-restart, a one-shot OpenRC script that starts the containers with a restart policy at boot. ::gentoo's podman-restart
#   registers `podman start` as a daemon that ends at once, so OpenRC listed it as crashed forever (live-iso health gate: `BAD crashed services: podman-restart`).
#   systemd keeps podman's own podman-restart.service (the profile service name horcrux-podman-restart maps to it).
# -r6: /usr/libexec/horcrux-incus-init, started in the background by horcrux-firstboot (both inits): Incus is the default container/VM runtime and is unusable until
#   `incus admin init --minimal` ran, so the first boot runs it (idempotent, no network needed; skipped when Incus is absent, already initialised or its service is
#   not enabled). Also runnable by hand.

LICENSE="MIT"
SLOT="0"
KEYWORDS="amd64 arm64"

# -r8 (setup redundancy, 2026-12-18): idempotent and resumable. Every step (machine hook, tree sync, eix cache) leaves an atomic stamp in
#   /var/lib/horcrux/firstboot-steps once it finished, the done marker is written whole and last, /var/lib/horcrux/firstboot-state says what was
#   running, so a power cut anywhere leaves nothing half-configured and the next boot completes it without repeating finished work. An Incus init that
#   was cut after the pool is completed (bridge + default profile devices). A first boot that still has no route after a while asks
#   horcrux-netguard doctor --repair once. Reaches installed hosts through a normal emerge; a host that finished its first boot is not touched.
RDEPEND="
	sys-apps/iproute2
	sys-apps/util-linux
	sys-process/procps
	|| ( sys-apps/openrc sys-apps/systemd )
	sys-apps/portage
"

src_install() {
	exeinto /usr/libexec
	doexe "${FILESDIR}"/horcrux-firstboot "${FILESDIR}"/horcrux-incus-init
	newinitd "${FILESDIR}"/horcrux-firstboot.initd horcrux-firstboot
	newinitd "${FILESDIR}"/horcrux-podman-restart.initd horcrux-podman-restart
	systemd_dounit "${FILESDIR}"/horcrux-firstboot.service
	keepdir /usr/libexec/horcrux-firstboot.d /var/lib/horcrux
}

pkg_postinst() {
	# Installed onto a host that is already set up (converted in place; the Horcrux database exists): there is no first boot to run.
	# Mark it done so neither the OpenRC script nor the systemd unit starts it and the "first boot finished" invariant holds.
	# Never during an image build (ROOT set): the image's own first boot must still run.
	[[ -n ${ROOT} && ${ROOT} != / ]] && return 0
	"${EROOT:-}"/usr/libexec/horcrux-firstboot --adopt
}
