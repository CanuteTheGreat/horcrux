# horcrux-alias: the identity of a build that was installed and then pruned from the overlay (ci/overlay-aliases.py, never deleted).
# A machine that carries this version must keep a visible ebuild of it: without one, `emerge -uUND @world` takes the plain release template
# (0.1.0, which sorts below every daily) and plans a DOWNGRADE, or reports the world entry as "masked or don't exist". This file has the
# IUSE and dependencies of the build and nothing else: no source, no phases. horcrux-update-policy masks it unless it is installed.

EAPI=8

inherit pam systemd

DESCRIPTION="Horcrux manager (API server, web UI, CLI), prebuilt: the package every Horcrux edition installs so the node can join a cluster"
HOMEPAGE="https://github.com/CanuteTheGreat/horcrux"
LICENSE="GPL-2"
SLOT="0"
KEYWORDS="amd64 arm64 riscv"
IUSE="+lxc san +security"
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

S="${WORKDIR}"

pkg_pretend() {
	die "${CATEGORY}/${PN}-${PV} is a build that was published once and pruned from the overlay; it cannot be installed again. Your update tool is older than this package list: first run 'emerge --oneshot --update sys-apps/horcrux-repo-config sys-apps/horcrux-autoupdate sys-apps/horcrux-core', then 'emerge -uUND @world' again."
}

src_unpack() { :; }
