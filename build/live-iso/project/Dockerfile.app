# syntax=docker/dockerfile:1.4
# Builds the Horcrux binaries + web UI on Debian bookworm (glibc 2.36 is
# older than Gentoo's, so the binaries run on the Gentoo live system) and
# stages them under /out. Portable CPU baseline (x86-64-v2 / generic arm64 / rv64gc), never target-cpu=native:
# a native build on the CI host crashed with SIGILL on other CPUs; check-cpu-baseline.py fails the build if it regresses. Context = repository root.
FROM rust:1-bookworm AS app
RUN apt-get update && apt-get install -y --no-install-recommends clang libvirt-dev libpam0g-dev pkg-config curl ca-certificates && rm -rf /var/lib/apt/lists/*
RUN rustup target add wasm32-unknown-unknown
# static (musl) build: the glibc one needs a newer libc than bookworm
# GitHub release downloads drop now and then (aarch64 daily run 1576: curl got a non-tarball, tar exit 2): download to a file with
# retries first, then unpack, so one dropped fetch does not fail a 1 h+ build
RUN set -e; curl -fsSL --retry 6 --retry-all-errors --retry-delay 10 -o /tmp/trunk.tgz https://github.com/trunk-rs/trunk/releases/latest/download/trunk-$(uname -m)-unknown-linux-musl.tar.gz && tar xzf /tmp/trunk.tgz -C /usr/local/bin trunk && rm -f /tmp/trunk.tgz && trunk --version
# Apple T2 Mac userland (Touch Bar daemon, fan daemon), pinned, portable CPU baseline. Own layer BEFORE `COPY . .`:
# it does not depend on the repository content. Only the binaries + their data/udev rules go into the image;
# the installer enables the services on a T2 Mac only (liveinst/t2.py).
RUN apt-get update && apt-get install -y --no-install-recommends libcairo2-dev libpango1.0-dev libgdk-pixbuf-2.0-dev libinput-dev libudev-dev \
        libgbm-dev libdrm-dev librsvg2-dev libglib2.0-dev git && rm -rf /var/lib/apt/lists/*
ARG TINY_DFR_REF=a79f2f43e6c6a9b855968e54eb243c20642ebc89
ARG T2FANRD_REF=48baf962697ec3d4d969c74cf601ee8e15b7aeaa
RUN --mount=type=cache,target=/cache/t2target,sharing=locked --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked --mount=type=cache,target=/usr/local/cargo/git,sharing=locked \
    set -e; mkdir -p /out/usr/bin /out/usr/share/tiny-dfr /out/usr/lib/udev/rules.d /w; \
    case "$(uname -m)" in x86_64) export RUSTFLAGS="-C target-cpu=x86-64-v2";; aarch64) export RUSTFLAGS="-C target-cpu=generic";; *) echo "no T2 userland on this arch"; exit 0;; esac; \
    export CARGO_TARGET_DIR=/cache/t2target; \
    git clone -q https://github.com/AsahiLinux/tiny-dfr /w/tiny-dfr && git -C /w/tiny-dfr checkout -q $TINY_DFR_REF; \
    git clone -q https://github.com/GnomedDev/T2FanRD /w/t2fanrd && git -C /w/t2fanrd checkout -q $T2FANRD_REF; \
    (cd /w/tiny-dfr && cargo build --release && cp /cache/t2target/release/tiny-dfr /out/usr/bin/ && cp share/tiny-dfr/* /out/usr/share/tiny-dfr/ && cp etc/udev/rules.d/*.rules /out/usr/lib/udev/rules.d/ && cp LICENSE* /out/usr/share/tiny-dfr/ 2>/dev/null || true); \
    (cd /w/t2fanrd && cargo build --release && cp /cache/t2target/release/t2fanrd /out/usr/bin/); \
    ls -l /out/usr/bin/tiny-dfr /out/usr/bin/t2fanrd
WORKDIR /src
COPY . .
ENV CARGO_TARGET_DIR=/cache/target CARGO_PROFILE_RELEASE_DEBUG=0
ARG JOBS=4
# Build identity (horcrux-common/build.rs reads these, nothing else: it never runs git or reads the clock). build.sh fills them from the commit
# being built (commit time, not the build time); a build without them says "unknown". After COPY so a new commit changes only this layer on.
ARG HORCRUX_BUILD_COMMIT=unknown
ARG HORCRUX_BUILD_EPOCH=unknown
ARG HORCRUX_BUILD_CHANNEL=unknown
ENV HORCRUX_BUILD_COMMIT=${HORCRUX_BUILD_COMMIT} HORCRUX_BUILD_EPOCH=${HORCRUX_BUILD_EPOCH} HORCRUX_BUILD_CHANNEL=${HORCRUX_BUILD_CHANNEL}
RUN --mount=type=cache,target=/cache/target,sharing=locked --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked --mount=type=cache,target=/usr/local/cargo/git,sharing=locked \
    set -e; export CARGO_BUILD_JOBS=${JOBS}; \
    for i in 1 2 3; do cargo fetch --locked && break || { echo "cargo fetch failed (try $i), clearing unpacked registry sources (stale half-unpacked crate from an interrupted build)"; rm -rf /usr/local/cargo/registry/src; [ $i = 3 ] && exit 1; }; done; \
    case "$(uname -m)" in x86_64) cpu=x86-64-v2; trip=X86_64_UNKNOWN_LINUX_GNU;; aarch64) cpu=generic; trip=AARCH64_UNKNOWN_LINUX_GNU;; riscv64) cpu=generic-rv64; trip=RISCV64GC_UNKNOWN_LINUX_GNU;; *) echo "unsupported arch"; exit 1;; esac; \
    export CARGO_TARGET_${trip}_RUSTFLAGS="-C target-cpu=$cpu"; \
    cargo build --release -p horcrux-api -p horcrux-cli -p horcrux-relay -p horcrux-helper; \
    (cd horcrux-api/horcrux-ui && CARGO_TARGET_DIR=/cache/target-wasm trunk build --release); \
    mkdir -p /out/usr/bin /out/usr/share/horcrux/ui; \
    cp /cache/target/release/horcrux /cache/target/release/horcrux-api /cache/target/release/horcrux-relay /cache/target/release/horcrux-helperd /out/usr/bin/; \
    /out/usr/bin/horcrux-api incus list >/dev/null; \
    python3 build/live-iso/common/check-cpu-baseline.py /out/usr/bin/horcrux /out/usr/bin/horcrux-api /out/usr/bin/horcrux-relay /out/usr/bin/horcrux-helperd; \
    cp -r horcrux-api/horcrux-ui/dist/. /out/usr/share/horcrux/ui/; \
    mkdir -p /out/etc/init.d /out/etc/conf.d; \
    printf 'COMMIT=%s\nBUILD_EPOCH=%s\nCHANNEL=%s\nVERSION=%s\n' "$HORCRUX_BUILD_COMMIT" "$HORCRUX_BUILD_EPOCH" "$HORCRUX_BUILD_CHANNEL" \
        "$(sed -n '/^\[workspace.package\]/,/^\[/{s/^version *= *"\(.*\)"/\1/p}' Cargo.toml)" > /out/usr/share/horcrux/build-info
COPY gentoo/app-emulation/horcrux/files/horcrux-guests.initd /out/etc/init.d/horcrux-guests
# the HA fence agent is its own boot service (answers the leader's GET /attest without the manager); same script the package installs (deploy/openrc)
COPY deploy/openrc/horcrux-ha-fence /out/etc/init.d/horcrux-ha-fence
# the unprivileged console relay (VNC/serial); runs as acct-user/horcrux-relay
COPY deploy/openrc/horcrux-relay /out/etc/init.d/horcrux-relay
COPY build/live-iso/project/overlay/etc/init.d/horcrux-api /out/etc/init.d/horcrux-api
COPY build/live-iso/project/overlay/etc/conf.d/horcrux-api /out/etc/conf.d/horcrux-api
# known GPU passthrough issues read by the Gaming VM check (passthrough.quirks_files)
COPY crates/horcrux-vm/data/gpu-quirks.toml /out/usr/share/horcrux/gpu-quirks.toml
# per-game anti-cheat table of the Gaming VM wizard (passthrough.gaming_compat_files)
COPY crates/horcrux-vm/data/gaming-compat.toml /out/usr/share/horcrux/gaming-compat.toml
# The manager as ONE tarball: app-emulation/horcrux-bin (gentoo/app-emulation/horcrux-bin) installs it, so the manager is an owned, upgradable Portage package in every
# edition (the core layer emerges it and then drops this tarball again, the image only needs the package-owned files). Also published as a release asset
# (horcrux-manager-daily-<arch>.tar.zst) so an installed machine can upgrade the manager without compiling anything.
RUN set -e; apt-get update && apt-get install -y --no-install-recommends zstd && rm -rf /var/lib/apt/lists/*; \
    mkdir -p /out/usr/share/horcrux/prebuilt; cd /out; chmod 0755 etc/init.d/horcrux-api etc/init.d/horcrux-guests etc/init.d/horcrux-ha-fence etc/init.d/horcrux-relay; \
    tar --zstd -cf /out/usr/share/horcrux/prebuilt/horcrux-manager-$(uname -m).tar.zst --owner=0 --group=0 \
        usr/bin/horcrux usr/bin/horcrux-api usr/bin/horcrux-relay usr/bin/horcrux-helperd usr/share/horcrux/ui usr/share/horcrux/build-info usr/share/horcrux/gpu-quirks.toml usr/share/horcrux/gaming-compat.toml etc/init.d/horcrux-api etc/init.d/horcrux-guests etc/init.d/horcrux-ha-fence etc/init.d/horcrux-relay etc/conf.d/horcrux-api; \
    tar --zstd -tf /out/usr/share/horcrux/prebuilt/horcrux-manager-$(uname -m).tar.zst | grep -c . ; ls -l /out/usr/share/horcrux/prebuilt/
FROM scratch
COPY --from=app /out/ /out/
