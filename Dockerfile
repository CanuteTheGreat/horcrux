# Horcrux — Gentoo-native container build
#
# This builds Horcrux the same way it's meant to be installed: through
# Portage, against the project's own ebuild and overlay in gentoo/, with
# real USE flags — not a bare `cargo build`. That's the whole point of
# Gentoo: users choose which features actually get compiled in.
#
# Override USE flags at build time, e.g.:
#   docker build --build-arg HORCRUX_USE="qemu cli webui -docker -podman" .

# TARGETARCH is populated automatically by BuildKit (docker build with
# BuildKit enabled, the default since Docker 20.10+) to match whichever
# host architecture is actually doing the build -- no --platform flag or
# explicit cross-build-arg needed. This matters because CI capacity for
# this repo comes from a mix of real x86_64 and arm64 runners (see
# .forgejo/workflows/ci.yml): a stage3 image hardcoded to amd64-systemd
# forces qemu-user cross-arch emulation on any arm64 runner that picks up
# the job, and Gentoo's sandbox tool's personality()-based CS-bit probe
# reliably SIGABRTs under that emulation (confirmed via CI run 2381/job
# 11305: "unknown x86_64 (CS) personality", aborting dev-lang/go's
# make.bash mid-bootstrap). Building natively for the runner's own arch
# avoids the emulation path entirely. gentoo/stage3 publishes both
# amd64-systemd and arm64-systemd on Docker Hub, so this is a drop-in
# swap -- default to amd64 for any builder invoking plain `docker build`
# without BuildKit's arch auto-detection.
ARG TARGETARCH=amd64

FROM gentoo/stage3:${TARGETARCH}-systemd AS builder

ARG HORCRUX_USE="qemu cli cluster monitoring systemd webui"

# Portage's stage3 default FEATURES enable ipc-sandbox/network-sandbox/
# pid-sandbox, which require unprivileged user-namespace unshare() calls
# (CAP_SYS_ADMIN-equivalent). CI runners (Forgejo/GitHub Actions Docker-in-
# Docker) generally don't grant this, so emerge fails with
# "Unable to unshare: EPERM" on every build step. Keep file-level
# sandbox/usersandbox (no namespaces needed) but drop the namespace-based
# ones, matching how most Gentoo Docker CI setups build in containers.
RUN echo 'FEATURES="${FEATURES} -ipc-sandbox -network-sandbox -pid-sandbox"' \
    >> /etc/portage/make.conf

# Sync the Gentoo package tree (uses the webrsync snapshot method, no full
# rsync mirror needed inside a container build)
RUN emerge-webrsync

# Build with every core. Portage's default MAKEOPTS also caps make at a load
# average of nproc, and CI runners are shared: whenever another job kept the
# host busy the dependency build below ran almost serially (protobuf alone
# 30 min, the whole Gentoo Docker Build past its 100 min limit: ci.yml runs
# 18116 and 17775).
RUN printf 'MAKEOPTS="-j%s"\nEMERGE_DEFAULT_OPTS="--jobs=2"\n' "$(nproc)" >> /etc/portage/make.conf
# Binary packages first. A cold build (new runner, evicted BuildKit cache, new
# snapshot) compiled all ~79 dependencies from source: 5400 s and still on
# package 77/79 when the 100 min job limit hit (ci.yml run 3420, job 108375).
# Use the official Gentoo binhost for this arch plus the CTG binhost (signed,
# systemd lane; our USE flags), and let Portage fall back to source per package
# when no binpkg matches the USE flags. Both are optional: if a binhost is
# unreachable the build degrades to the old from-source path, not to a failure.
ARG TARGETARCH
RUN getuto >/dev/null 2>&1 || true; \
    case "${TARGETARCH}" in \
      arm64) gentoo_bh=arm64/binpackages/23.0/arm64; ctg_arch=arm64 ;; \
      *)     gentoo_bh=amd64/binpackages/23.0/x86-64; ctg_arch=amd64 ;; \
    esac; \
    mkdir -p /etc/portage/binrepos.conf; \
    printf '[gentoo]\npriority = 1\nsync-uri = https://distfiles.gentoo.org/releases/%s\nlocation = /var/cache/binhost/gentoo\nverify-signature = true\n' \
      "$gentoo_bh" > /etc/portage/binrepos.conf/gentoobinhost.conf; \
    (curl -fsSL --retry 3 https://binhost.errant.solutions/ctg-binhost-setup.sh \
      | sh -s -- --arch "$ctg_arch" --init systemd) \
      || echo "ctg binhost not configured (official binhost only)"; \
    ls /etc/portage/binrepos.conf/
# The official binhost lags the tree: its binaries were built against the
# previous perl (5.42, the tree and stage3 have 5.44) and openssl 3, so mixing
# them with source-built perl modules / openssl 4 ends in an unsolvable slot
# conflict (verified with emerge -pv on the snapshot of 2026-11-17). So perl and
# its modules always build from source, openssl stays on the 3.x the stage3 and
# the binaries use, and every binary must match the USE flags. containerd wants
# runc[apparmor,seccomp] but the official runc binary has both off; with
# --binpkg-respect-use portage can no longer autounmask that, so set it here
# (runc then compiles, a couple of minutes).
RUN mkdir -p /etc/portage/package.mask && \
    echo '>=dev-libs/openssl-4' > /etc/portage/package.mask/horcrux-docker-openssl3 && \
    mkdir -p /etc/portage/package.use && \
    echo 'app-containers/runc apparmor seccomp' > /etc/portage/package.use/horcrux-docker-runc && \
    printf 'EMERGE_DEFAULT_OPTS="${EMERGE_DEFAULT_OPTS} --getbinpkg --usepkg --binpkg-respect-use=y --backtrack=100 --usepkg-exclude '"'"'dev-lang/perl virtual/perl-* dev-perl/* perl-core/*'"'"'"\n' >> /etc/portage/make.conf

# Register this project's own overlay as a local Portage repo
RUN mkdir -p /var/db/repos/horcrux-overlay/{app-emulation,metadata,profiles} && \
    echo 'masters = gentoo' > /var/db/repos/horcrux-overlay/metadata/layout.conf && \
    echo 'thin-manifests = true' >> /var/db/repos/horcrux-overlay/metadata/layout.conf && \
    echo 'horcrux-overlay' > /var/db/repos/horcrux-overlay/profiles/repo_name && \
    mkdir -p /etc/portage/repos.conf
# Only the horcrux ebuild directory here (not all of gentoo/app-emulation):
# horcrux-bin is bumped several times a day and would otherwise invalidate the
# dependency layer below on every build.
COPY gentoo/app-emulation/horcrux /var/db/repos/horcrux-overlay/app-emulation/horcrux
# horcrux-9999's RDEPEND names app-emulation/horcrux-guest-tools-iso (80b26745): it must resolve for the --onlydeps step below (landing run 13197: "no ebuilds to satisfy")
COPY gentoo/app-emulation/horcrux-guest-tools-iso /var/db/repos/horcrux-overlay/app-emulation/horcrux-guest-tools-iso
# S3 gateway server + client (USE=s3-gateway)
COPY gentoo/app-misc /var/db/repos/horcrux-overlay/app-misc
# acct-group/horcrux-admin (horcrux's PAM login group, 25a90eb8): the ebuild's RDEPEND must resolve in this image build
COPY gentoo/acct-group /var/db/repos/horcrux-overlay/acct-group
# acct-user/horcrux-relay: the unprivileged account of the console relay (crates/horcrux-relay), also an RDEPEND of the ebuild
COPY gentoo/acct-user /var/db/repos/horcrux-overlay/acct-user
RUN printf '[horcrux-overlay]\nlocation = /var/db/repos/horcrux-overlay\npriority = 50\n' \
    > /etc/portage/repos.conf/horcrux-overlay.conf

# Bring in the project's real Portage config: USE flags, keywords, package set
COPY gentoo/package.use/horcrux /etc/portage/package.use/horcrux
COPY gentoo/package.accept_keywords/horcrux /etc/portage/package.accept_keywords/horcrux
RUN echo "app-emulation/horcrux ${HORCRUX_USE}" > /etc/portage/package.use/horcrux-docker-build
# horcrux[qemu] depends on media-video/ffmpeg[vpx,x264] (the Horcrux Console encoder). The
# --autounmask-write emerge below cannot write those USE changes under --binpkg-respect-use
# ("no ebuilds built with USE flags to satisfy media-video/ffmpeg[vpx,x264]"), and its failure is
# swallowed by the `;`, so state them here like gentoo/app-emulation/horcrux-bin/files/package.use.
RUN echo "media-video/ffmpeg vpx x264" >> /etc/portage/package.use/horcrux-docker-build

# gentoo/package.use/horcrux (copied above) is the project's real
# recommended bare-metal package.use — it turns on policykit, virtualbox,
# wireshark-plugins, and nfs on app-emulation/libvirt for a full desktop/
# management-capable install. In this minimal CI container that drags in
# an entire GTK/wireshark/virtualbox/policykit dependency chain that this
# Gentoo snapshot can't actually satisfy (masked app-text/xmlto-0.0.28-r11,
# net-libs/gnutls needing a newer version than is unmasked for
# [pkcs11,tools]) — so --autounmask-write correctly detects the conflict
# and bails instead of silently guessing. The CI build only needs libvirt's
# C library/headers for the `virt` crate to link against, not any of the
# GUI/management extras those flags pull in. Disable them here, in the
# CI-only override file (loaded after package.use/horcrux alphabetically,
# so it wins) rather than editing the real recommended config bare-metal
# operators are meant to copy verbatim.
#
# Also disable `zfs`: libvirt's USE=zfs pulls in sys-fs/zfs, an out-of-tree
# kernel module package whose pkg_setup phase unconditionally requires a
# real *configured* kernel source tree at /usr/src/linux (a genuine
# .config, not just headers) to determine which kernel module ABI to
# build against - something no container build has or can reasonably
# fake. Confirmed via the actual CI failure: build got to 142/188
# packages (well past the earlier autounmask/USE-flag failures) before
# dying here with "Kernel not configured; no .config found in
# /usr/src/linux" from linux-info.eclass's require_configured_kernel.
# ZFS storage-pool support isn't part of this CI-only libvirt link-check
# build; bare-metal Gentoo installs following gentoo/package.use/horcrux
# directly are unaffected and still get zfs if the operator's kernel is
# actually configured for it.
RUN echo "app-emulation/libvirt -policykit -virtualbox -wireshark-plugins -nfs -zfs" \
    >> /etc/portage/package.use/horcrux-docker-build

# dev-python/libvirt-python's ebuild in this Gentoo snapshot is rigidly
# version-pinned to app-emulation/libvirt:0/${PV} (exactly 12.6.0 - see
# upstream's own comment: "these packages get releases together, bump
# together"), but package.accept_keywords/horcrux accepts ~amd64 for
# app-emulation/libvirt, so portage's solver prefers the newer unstable
# libvirt-12.7.0 for horcrux's own direct RDEPEND while libvirt-python
# simultaneously forces the older libvirt-12.6.0 - an unsatisfiable slot
# conflict (two package instances in slot 0 pulled into the same graph).
# This is a genuine tree-lag bug (libvirt-python hasn't been bumped to
# match libvirt yet in this snapshot), not something an emerge flag can
# route around. Mask the newer, not-yet-matched libvirt ebuild for this
# CI build only so portage settles on the one version both horcrux and
# libvirt-python actually agree on.
RUN mkdir -p /etc/portage/package.mask && \
    echo "=app-emulation/libvirt-12.7.0" > /etc/portage/package.mask/horcrux-docker-build-libvirt

# The container-build path only needs a *working* Rust toolchain, not a
# from-source one — dev-lang/rust (source) plus rust-src/doc/rust-analyzer
# USE flags compiles ~77 packages including LLVM/rustc itself, which alone
# blows well past any CI job's wall-clock budget (observed: still on package
# 62/77, dev-lang/rust itself, after 30 minutes — CI killed the container,
# not a real build failure). dev-lang/rust-bin installs the same upstream
# rustc/cargo as prebuilt binaries and satisfies the same virtual/rust and
# app-emulation/horcrux dependency atoms, so it's a correct substitution for
# this containerized build specifically. Bare-metal Gentoo installs following
# gentoo/sets/horcrux directly are unaffected and still build Rust from
# source if that's what the operator's package.use says.
RUN mkdir -p /etc/portage/package.mask /etc/portage/package.accept_keywords /etc/portage/package.use && \
    echo 'dev-lang/rust' > /etc/portage/package.mask/horcrux-docker-build && \
    echo 'dev-lang/rust-bin ~amd64 ~arm64' >> /etc/portage/package.accept_keywords/horcrux && \
    echo 'dev-lang/rust-bin clippy rust-src rustfmt wasm' >> /etc/portage/package.use/horcrux

# `cargo vendor` needs a working cargo/rustc *before* we can use it — but
# the only rust toolchain this build gets is whatever `emerge
# app-emulation/horcrux` pulls in as a dependency, later in this file. Any
# `cargo vendor` invocation placed before that point silently fails with
# "cargo: command not found" (masked by the `tail -5 | true` below, which
# only ever reflects tail's own exit code, not cargo's), leaving
# /var/cache/distfiles/horcrux-vendor never created — which is exactly what
# made the ebuild's own vendor-copy step in src_unpack() correctly detect
# "nothing there" and skip, so cargo build then failed downstream with
# "failed to read root of directory source: .../cargo_home/gentoo: No such
# file or directory". Install dev-lang/rust-bin explicitly first so cargo
# actually exists when we call it.
RUN emerge --verbose --quiet-build=y dev-lang/rust-bin

# All of horcrux's dependencies in their own layer, before the source tree is
# copied in: a code change no longer re-emerges them (the layer stays cached
# until the ebuild, the Portage config or the snapshot layer changes).
RUN emerge --verbose --quiet-build=y --onlydeps --autounmask-write =app-emulation/horcrux-9999; \
    etc-update --automode -5 || true
RUN emerge --verbose --quiet-build=y --onlydeps =app-emulation/horcrux-9999

# The rest of the overlay (other ebuilds are not dependencies of horcrux).
COPY gentoo/app-emulation /var/db/repos/horcrux-overlay/app-emulation

# The ebuild pulls source via the project's release tarball/vendored crates;
# for a from-source container build we vendor the working tree directly
# instead of fetching a tagged release.
WORKDIR /var/db/repos/horcrux-overlay/app-emulation/horcrux
COPY . /usr/src/horcrux
RUN cd /usr/src/horcrux && cargo vendor /var/cache/distfiles/horcrux-vendor 2>&1 | tail -20
RUN test -d /var/cache/distfiles/horcrux-vendor && \
    test -n "$(ls -A /var/cache/distfiles/horcrux-vendor 2>/dev/null)" || \
    (echo 'ERROR: cargo vendor produced no output — vendored crate registry is empty' >&2 && exit 1)

# `cargo vendor` above runs as root (this build stage hasn't dropped
# privileges yet), so every file it writes ends up root-owned with whatever
# restrictive mode cargo used. Portage's FEATURES=userpriv/usersandbox (on
# by default) runs the ebuild's src_unpack — including the vendor-copy step
# in this ebuild — as the unprivileged `portage` user, which then fails with
# "Permission denied" trying to read root-only vendored crate files. Make
# the vendored tree world-readable so the emerge step below can actually
# copy it.
RUN chmod -R a+rX /var/cache/distfiles/horcrux-vendor

# git-r3 would otherwise re-clone from the remote (EGIT_REPO_URI) even though
# we just vendored the local checkout above, silently ignoring uncommitted
# local changes. git-r3's override variable is named after the REPOSITORY
# ID it prints ("Repository id: CanuteTheGreat_horcrux.git" ->
# EGIT_OVERRIDE_REPO_CANUTETHEGREAT_HORCRUX), not after ${PN}: the earlier
# EGIT_OVERRIDE_REPO_HORCRUX was silently ignored and every ebuild job built
# GitHub main instead of the commit under test. git-r3 fetches as the
# portage user, so the root-owned checkout must be a safe.directory.
ENV EGIT_OVERRIDE_REPO_CANUTETHEGREAT_HORCRUX=/usr/src/horcrux
# CI checks out with depth 1, and git refuses to fetch from a shallow
# repository ("shallow roots are not allowed to be updated", git-r3 then dies
# with "Referencing HEAD failed"). Re-point HEAD at a parentless commit with
# exactly the checked-out tree and drop the shallow boundary, so git-r3 builds
# the commit under test.
RUN set -e; cd /usr/src/horcrux; \
    git config --system --add safe.directory /usr/src/horcrux; \
    git config --system --add safe.directory /usr/src/horcrux/.git; \
    head=$(git rev-parse HEAD); echo "building $head"; \
    if [ "$(git rev-parse --is-shallow-repository)" = true ]; then \
      snap=$(git -c user.name=ci -c user.email=ci@localhost commit-tree "$head^{tree}" -m "snapshot of $head"); \
      git for-each-ref --format='%(refname)' | xargs -r -n1 git update-ref -d; \
      git update-ref refs/heads/ci-snapshot "$snap"; \
      git symbolic-ref HEAD refs/heads/ci-snapshot; \
      rm -f .git/shallow; \
      git reflog expire --expire=now --all; \
      test "$(git rev-parse HEAD^{tree})" = "$(git rev-parse "$head^{tree}" 2>/dev/null || git cat-file -p "$snap" | sed -n 's/^tree //p')"; \
    fi; \
    git fsck --connectivity-only --no-dangling HEAD

# Generate a real Manifest for the ebuild (thin-manifests only needs
# Manifest.gz-style DIST entries when SRC_URI points at real distfiles;
# for this from-source dev build there's nothing to fetch, so an empty/
# generated Manifest satisfies Portage's manifest-verification check)
# Manifest the LIVE (9999) ebuild specifically, not the version-pinned
# 0.1.0 one -- see the emerge atom fix below for why this distinction is
# load-bearing, not cosmetic.
RUN ebuild /var/db/repos/horcrux-overlay/app-emulation/horcrux/horcrux-9999.ebuild manifest --force

# Build and install via emerge, exactly like a real Gentoo host would.
# --quiet-build=y suppresses Portage's per-package compiler noise (only
# showing merge progress + real errors) so the combined build log stays
# under CI's log-size cap across ~77 packages; failures still surface
# their full build log via FEATURES=buildlog + the emerge failure summary.
# NOTE: --autounmask-write always exits non-zero on *this* invocation --
# it only writes the proposed USE/keyword changes to
# /etc/portage/package.use/horcrux-docker-build.cfg0000_... under
# CONFIG_PROTECT and then still refuses to build with the *old* config,
# by design (it never self-applies). Using `&&` here meant etc-update
# never ran when that (expected, every time) non-zero exit happened, so
# the pending .cfg0000 file was never merged into the live package.use
# file, and the next `emerge` call below failed with the exact same
# "no ebuilds built with USE flags to satisfy ..." error, forever, since
# the config it needed to have already been applied by then never was.
# Use `;` so etc-update always runs regardless of this emerge call's
# (expected-nonzero) exit code, applying the autounmask'd config so the
# next emerge invocation actually builds.
RUN emerge --verbose --quiet-build=y --autounmask-write =app-emulation/horcrux-9999; \
    etc-update --automode -5 || true
RUN emerge --verbose --quiet-build=y =app-emulation/horcrux-9999

# USE=webui installs the UI bundle to /opt/horcrux/horcrux-ui (the first
# path horcrux-api/src/static_ui.rs probes). With -webui that directory is
# never created, and a COPY --from of a missing path fails the build, so
# make sure it exists (empty) either way.
RUN mkdir -p /opt/horcrux

# --- USE-flag matrix (CI only) --------------------------------------------
# Not part of the default build (BuildKit only builds stages the final
# target needs). CI's "Gentoo USE-flag matrix" job builds it with
# `--target use-matrix`: it re-runs the real ebuild phases for contrasting
# USE sets on top of the builder stage above (same Portage tree, same
# rust-bin, same overlay) and checks each flag's effect on the install.
FROM builder AS use-matrix
COPY gentoo/ci/use-matrix.sh /usr/local/bin/horcrux-use-matrix
RUN bash /usr/local/bin/horcrux-use-matrix

# --- Runtime stage --------------------------------------------------------
# Still Gentoo — a slim stage3 with only the installed package and its
# runtime deps carried over, so USE-flag-gated components remain accurate.
ARG TARGETARCH=amd64

FROM gentoo/stage3:${TARGETARCH}-systemd

COPY --from=builder /usr/bin/horcrux-api /usr/local/bin/horcrux-api
COPY --from=builder /etc/horcrux /etc/horcrux
COPY --from=builder /var/lib/horcrux /var/lib/horcrux
# Without this the image shipped no web UI at all: every UI request 404'd
# even when built with USE=webui. Empty dir on -webui builds.
COPY --from=builder /opt/horcrux /opt/horcrux

RUN useradd -m -u 1000 -s /bin/bash horcrux 2>/dev/null || \
    (groupadd horcrux && useradd -m -u 1000 -g horcrux -s /bin/bash horcrux) && \
    mkdir -p /var/log/horcrux && \
    chown -R horcrux:horcrux /var/lib/horcrux /etc/horcrux /var/log/horcrux

# the container's service user binds the standard ports (443 HTTPS, 80 HTTP redirect): file capability on the binary
RUN setcap cap_net_bind_service=+ep /usr/local/bin/horcrux-api

USER horcrux
EXPOSE 443 80
EXPOSE 5900-5999
VOLUME ["/var/lib/horcrux", "/var/log/horcrux"]

HEALTHCHECK --interval=30s --timeout=10s --start-period=40s --retries=3 \
    CMD curl -f http://localhost/api/health || exit 1

WORKDIR /var/lib/horcrux
ENTRYPOINT ["/usr/local/bin/horcrux-api"]
CMD []
