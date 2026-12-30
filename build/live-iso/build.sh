#!/bin/bash
# Gentoo live/installer ISO builder: x86_64 (UEFI + BIOS hybrid), aarch64 / riscv64 (UEFI only).
#   ARCH=x86_64|aarch64|riscv64 (default: the host's; per-arch facts in common/arch/<arch>.env)
#   build/live-iso/build.sh [-o OUTDIR] [-n ISO-NAME-SUFFIX]
# Needs docker (BuildKit) only. No privileged containers, no AWS.
# Layers: <project> app image -> gentoo rootfs image -> export -> assemble ISO.
# BuildKit cache mounts keep binpkgs / ccache / cargo target between runs.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
REPO=$(cd "$HERE/../.." && pwd)
OUT=$REPO/build/iso; SUFFIX=$(date +%Y.%m.%d)
JOBS=${JOBS:-4}
while getopts o:n: o; do case $o in o) OUT=$OPTARG;; n) SUFFIX=$OPTARG;; *) exit 2;; esac; done
. "$HERE/project/project.env"
case $(uname -m) in x86_64|amd64) HOST_ARCH=x86_64;; aarch64|arm64) HOST_ARCH=aarch64;; riscv64) HOST_ARCH=riscv64;; *) HOST_ARCH=$(uname -m);; esac
ARCH=${ARCH:-$HOST_ARCH}
[ -f "$HERE/common/arch/$ARCH.env" ] || { echo "unsupported ARCH=$ARCH (see common/arch/)"; exit 2; }
. "$HERE/common/arch/$ARCH.env"
# Native builds only (x86_64 on rw-man-01..03, aarch64 on rw-man-04/05). A foreign ARCH needs --platform + binfmt
# (qemu-user); the app stage then cannot use the host toolchain images, so it is refused unless forced.
if [ "$ARCH" != "$HOST_ARCH" ] && [ -z "${ALLOW_EMULATED:-}" ]; then echo "ARCH=$ARCH on a $HOST_ARCH host needs emulation: set ALLOW_EMULATED=1 (slow)"; exit 2; fi
PLAT=""; [ "$ARCH" != "$HOST_ARCH" ] && PLAT="--platform $DOCKER_PLATFORM"
# INIT=openrc (default) | systemd: the init system of the image (stage3 flavour, ctg binhost lane, services as OpenRC scripts or units).
# The installed system runs the ISO's init (docs/ISO-INSTALL.md "OpenRC or systemd"). arch/<arch>.env names the OpenRC stage3; the
# systemd one is the same tag with the init swapped (amd64-openrc -> amd64-systemd). Binary packages are cached per arch AND init.
INIT=${INIT:-openrc}
case "$INIT" in openrc|systemd) ;; *) echo "unknown INIT=$INIT (openrc|systemd)"; exit 2;; esac
STAGE3_TAG=${STAGE3_TAG%-openrc}-$INIT
BINPKG_ID=binpkgs-$ARCH; [ "$INIT" = openrc ] || BINPKG_ID=binpkgs-$ARCH-$INIT
ARCHARGS="--build-arg ARCH=$ARCH --build-arg STAGE3_TAG=$STAGE3_TAG --build-arg INIT=$INIT --build-arg BINPKG_ID=$BINPKG_ID --build-arg TREE_DATE=${TREE_DATE:-$(date -u +%Y%m%d)}"
export INIT
mkdir -p "$OUT"; OUT=$(cd "$OUT" && pwd)
export DOCKER_BUILDKIT=1
T0=$(date +%s); lap() { echo "== [$(( $(date +%s)-T0 ))s] $*"; }
# $$ alone is NOT unique: every CI job runs in its own container (own PID namespace) against the SAME host docker, so two concurrent builds both
# got horcrux-live-9668 and shared image/container names (run 45086: the pair server-{openrc,systemd}-aarch64 -> "docker rm -f $TAG-asm" killed the
# other build's assembly with rc 137 and its cleanup removed the other's -tools image: "pull access denied"). Add a random suffix.
TAG=${REUSE_ROOTFS:-${BUILD_TAG:-$PROJECT-live-$$-$(od -An -N4 -tx1 /dev/urandom | tr -d ' \n')}}   # BUILD_TAG + KEEP_IMAGES=1: dev loop, keep the images for REUSE_ROOTFS
cid=
# Always-run cleanup (success, failure, SIGTERM): this build's assembly container (+ its anonymous volumes), the export
# container, the per-build tools image and, unless kept for the dev loop, the app/rootfs images. Layers stay in the
# BuildKit cache, which is capped by the janitor, so a rebuild is still fast.
cleanup_build() {
  docker rm -fv "$TAG-asm" >/dev/null 2>&1 || true
  [ -z "$cid" ] || docker rm -fv "$cid" >/dev/null 2>&1 || true
  docker rmi "$TAG-tools" "$TAG-hw" "$TAG-priv" >/dev/null 2>&1 || true
  rm -rf "$HERE/.hw"
  [ -z "${VIMGS:-}" ] || [ -n "${KEEP_IMAGES:-}" ] || docker rmi $VIMGS >/dev/null 2>&1 || true
  [ -n "${REUSE_ROOTFS:-}" ] || [ -n "${KEEP_IMAGES:-}" ] || docker rmi "$TAG-app" "$TAG-rootfs" >/dev/null 2>&1 || true
}
trap cleanup_build EXIT
trap 'exit 143' TERM INT
cd "$HERE"; [ -x project/prepare.sh ] && (cd "$HERE" && sh project/prepare.sh) || true

if [ -z "${REUSE_ROOTFS:-}" ]; then
lap "stage 1: application (cargo/trunk)"
# Build identity of the manager (docs/VERSIONING.md): the commit being built and ITS commit time (never the clock, so a rebuild of the same
# commit is identical); channel release for a v* tag build, else daily. Callers (the release/daily jobs) may set HORCRUX_BUILD_* themselves.
_g() { git -c safe.directory='*' -C "$REPO" "$@" 2>/dev/null || true; }
HX_COMMIT=${HORCRUX_BUILD_COMMIT:-$(_g rev-parse HEAD)}
HX_EPOCH=${HORCRUX_BUILD_EPOCH:-$(_g log -1 --format=%ct HEAD)}
if [ -z "${HORCRUX_BUILD_CHANNEL:-}" ]; then
  if [ "${GITHUB_REF_TYPE:-}" = tag ] || [ -n "$(_g tag --points-at HEAD 'v*')" ]; then HORCRUX_BUILD_CHANNEL=release; else HORCRUX_BUILD_CHANNEL=daily; fi
fi
HXARGS="--build-arg HORCRUX_BUILD_COMMIT=${HX_COMMIT:-unknown} --build-arg HORCRUX_BUILD_EPOCH=${HX_EPOCH:-unknown} --build-arg HORCRUX_BUILD_CHANNEL=$HORCRUX_BUILD_CHANNEL"
docker build $PLAT -f project/Dockerfile.app --build-arg JOBS=$JOBS $HXARGS -t $TAG-app "$REPO" > "$OUT/app-build.log" 2>&1 \
    || { echo "application build failed (full log: $OUT/app-build.log)"; tail -40 "$OUT/app-build.log"; exit 1; }
# the manager tarball (what app-emulation/horcrux-bin installs) is kept next to the ISO so the daily release can publish it: horcrux-bin fetches
# .../releases/download/daily/horcrux-manager-daily-<arch>.tar.zst on an installed machine, and that asset never existed (404; the 3 test laptops could not
# install the manager until the lab copied the tarball out of the app image by hand)
# Only a release tag keeps it for publishing (the versioned horcrux-manager-vX.Y.Z-<arch> asset). A daily image does NOT publish a manager tarball any more:
# the package's updates come from the payload (ci/payload-publish.sh, workflow payload-daily), built from a main commit with green CI, and an image
# that finishes hours later from an older commit must not replace it with an older one (2026-12-30).
if [ "$PROJECT" = horcrux ] && [ "${GITHUB_REF_TYPE:-}" = tag ]; then
  mkdir -p "$OUT/mgr"; _mc=$(docker create $PLAT "$TAG-app" true 2>/dev/null) \
    && docker cp "$_mc:/out/usr/share/horcrux/prebuilt/." "$OUT/mgr/" >/dev/null 2>&1; [ -z "$_mc" ] || docker rm -f "$_mc" >/dev/null 2>&1 || true
fi
# Overlay packages named in project/packages.txt (app-containers/grype-bin: upstream release binary, ::gentoo's grype is too old and
# has no arm64) have no ebuild in the rootfs stage (the Horcrux overlay is only synced onto installed machines, and the CTG binhost
# lags a new package until its first CI build), so `emerge --noreplace $(live-pkglist ...)` died with "no ebuilds to satisfy".
# Stage them from the repo's own overlay (single source of truth: gentoo/) into a tiny local repo that project/portage/ ships to
# /etc/portage/hx-local-repo (Dockerfile.rootfs `COPY project/portage/ /etc/portage/`). Generated, git-ignored.
_hl="$HERE/project/portage/hx-local-repo"; rm -rf "$_hl" "$HERE/project/portage/repos.conf"
if [ -d "$REPO/gentoo/app-containers/grype-bin" ]; then
  mkdir -p "$_hl/app-containers" "$_hl/metadata" "$_hl/profiles" "$HERE/project/portage/repos.conf"
  cp -a "$REPO/gentoo/app-containers/grype-bin" "$_hl/app-containers/"
  echo hx-local > "$_hl/profiles/repo_name"; printf 'masters = gentoo\nthin-manifests = true\n' > "$_hl/metadata/layout.conf"
  printf '[hx-local]\nlocation = /etc/portage/hx-local-repo\nauto-sync = no\n' > "$HERE/project/portage/repos.conf/hx-local.conf"
fi
lap "stage 2: gentoo rootfs (stage3 + binhost + ccache)"
docker build $PLAT $ARCHARGS -f common/Dockerfile.rootfs --build-arg APP_IMAGE=$TAG-app --build-arg PROJECT=$PROJECT \
    --build-arg ISO_LABEL=$ISO_LABEL --build-arg PROJECT_TITLE="$PROJECT_TITLE" -t $TAG-rootfs . 2>&1 | tee "$OUT/rootfs-build.log" | tail -40
fi
# Optional image variants, applied in order on top of the finished rootfs: VARIANT=gnome-light | t2 | gnome-light,t2 (`desktop` = old alias of gnome-light)
# (project/variants/<name>/Dockerfile, ARG BASE = the previous image). The server image stays the default; a variant image
# is a separate ISO named <prefix>[-<hw profile>][-<hw variant>]-<DE|server>-<init>-<channel>-<arch>.iso (common/image-name.sh: horcrux-gnome-light-openrc-daily-x86_64.iso). `t2` needs the repo's gentoo/t2 (named build context).
. "$HERE/common/image-name.sh"      # canonical VARIANT (desktop -> gnome-light), IMG=<DE|server>-<init>, IMG_HW
# a hardware/private variant that sits on top of a desktop rootfs states its desktop environment in project/variants/<v>/de, so its ISO name says
# DE + init (horcrux-gringotts-gnome-light-openrc-<date>-x86_64.iso) although the variant list names no DE variant (REUSE_ROOTFS = the desktop rootfs)
for _v in $(echo "${VARIANT:-}" | tr ',' ' '); do
  [ -f "project/variants/$_v/de" ] && { IMG_DE=$(tr -d ' \n' < "project/variants/$_v/de"); IMG=$IMG_DE-$IMG_INIT; }
done
ROOTFS_IMG=$TAG-rootfs; VIMGS=""
# LAYERS: core (project/variants/core: the headless server base, sys-apps/horcrux-core) -> desktop edition (gnome-light, ...) -> machine layer.
# The core layer is applied to EVERY image of a product that ships one (the plain server image is "core" alone), before the variants; it is idempotent, so a
# REUSE_ROOTFS base that already has it passes through. NO_CORE=1 skips it (Patronus has no core layer; hardware-profile experiments).
CHAIN=$(echo "${VARIANT:-}" | tr ',' ' ' | sed 's/\bserver\b//g')
# (the Surface image is its own base with its own overlay checkout + chrony/backup in its meta package: it takes the core as a dependency of its meta package in a later
# revision, not as an image layer; the layer would clash with its `rm -rf /var/db/repos/horcrux`)
case " $CHAIN " in *" surface-kernel "*|*" surface "*) NO_CORE=${NO_CORE:-1};; esac
# a variant that extends another one lists it in project/variants/<v>/requires (gnome = the gnome-light layer + the full GNOME apps); the required
# layer goes first and is not repeated
_chain=""
for _v in $CHAIN; do
  for _r in $(cat "project/variants/$_v/requires" 2>/dev/null) $_v; do case " $_chain " in *" $_r "*) ;; *) _chain="$_chain $_r";; esac; done
done
CHAIN=$(echo $_chain)
[ -z "${NO_CORE:-}" ] && [ -f project/variants/core/Dockerfile ] && CHAIN="core $CHAIN"
if [ -n "$(echo $CHAIN)" ]; then
  for v in $CHAIN; do
    [ -f "project/variants/$v/Dockerfile" ] || { echo "unknown VARIANT=$v (no project/variants/$v/Dockerfile)"; exit 2; }
    lap "stage 2b: variant $v"
    VCTX="--build-context hxgentoo=$REPO/gentoo ${BUILD_CONTEXTS:-}"; [ -d "$REPO/gentoo/t2" ] && VCTX="$VCTX --build-context t2=$REPO/gentoo/t2"
    # named contexts for variants: `hxoverlay` = the Horcrux Portage overlay (repo's gentoo/), `priv` = PRIVATE inputs (PRIV_DIR, never in the
    # repo: authorized_keys for the gringotts image; empty = a public image without them)
    if [ -d "$REPO/gentoo" ]; then
      # hxoverlay = the overlay the long cached layers were built with (HXO_EARLY, default the whole repo gentoo/), hxfull = the whole overlay
      # (variants copy it after the long layers so overlay edits do not invalidate them)
      VCTX="$VCTX --build-context hxoverlay=${HXO_EARLY:-$REPO/gentoo} --build-context hxfull=$REPO/gentoo"
    fi
    PRIVCTX=${PRIV_DIR:-}; [ -n "$PRIVCTX" ] || { PRIVCTX=$(mktemp -d); trap 'rmdir "$PRIVCTX" 2>/dev/null; cleanup_build' EXIT; }
    VCTX="$VCTX --build-context priv=$PRIVCTX"
    docker image inspect "$TAG-app" >/dev/null 2>&1 && VCTX="$VCTX --build-context app=docker-image://$TAG-app"
    # `set -e` + pipefail killed the script SILENTLY here when the pipeline failed after the last BuildKit step printed DONE (nightly 13311 / 13-12:
    # "build.sh exited 1: " with no message): take the status explicitly, say what failed and the host's disk/memory state, and retry ONCE (BuildKit
    # layers are cached, so a retry costs about a minute; a second failure still fails the build with its real output)
    for _vtry in 1 2; do
      set +e
      docker build $PLAT $ARCHARGS $VCTX -f "project/variants/$v/Dockerfile" --build-arg BASE=$ROOTFS_IMG --build-arg VARIANT=$v --build-arg KEEP_DEV=${KEEP_DEV:-} \
          -t $TAG-rootfs-$v . 2>&1 | tee "$OUT/variant-$v-build.log" | tail -40
      _vrc=${PIPESTATUS[0]}
      set -e
      [ "$_vrc" = 0 ] && docker image inspect "$TAG-rootfs-$v" >/dev/null 2>&1 && break
      [ "$_vrc" != 0 ] || _vrc=125
      echo "variant $v build failed (rc=$_vrc, try $_vtry/2, log: $OUT/variant-$v-build.log)"; df -h / "$OUT" 2>&1 | tail -3; free -m 2>&1 | head -2; grep -E 'ERROR|failed|Failed' "$OUT/variant-$v-build.log" | tail -5 | cut -c1-300
      [ "$_vtry" = 2 ] && exit 1
      sleep 20
    done
    ROOTFS_IMG=$TAG-rootfs-$v; VIMGS="$VIMGS $TAG-rootfs-$v"
  done
fi
[ -z "${ISO_VNAME:-}" ] || VNAME=$ISO_VNAME
[ -z "${STOP_AFTER_VARIANTS:-}" ] || { lap "STOP_AFTER_VARIANTS: image $ROOTFS_IMG kept"; KEEP_IMAGES=1; exit 0; }
if [ -n "${HW_PROFILE:-}" ]; then
lap "stage 2b: hardware profile layer ($HW_PROFILE, gentoo/$HW_PROFILE)"
[ -d "$REPO/gentoo/$HW_PROFILE" ] || { echo "no such hardware profile: gentoo/$HW_PROFILE"; exit 2; }
rm -rf "$HERE/.hw"; cp -a "$REPO/gentoo/$HW_PROFILE" "$HERE/.hw"
docker build $PLAT $ARCHARGS -f common/Dockerfile.profile --build-arg BASE=$ROOTFS_IMG --build-arg HW_PROFILE=$HW_PROFILE -t $TAG-hw . 2>&1 | tee "$OUT/profile-build.log" | tail -30
rm -rf "$HERE/.hw"
docker image inspect $TAG-hw >/dev/null 2>&1 || { echo "profile layer failed (see $OUT/profile-build.log)"; exit 1; }
ROOTFS_IMG=$TAG-hw
fi
VNAME_PRIV=""
if [ -n "${PRIV_DIR:-}" ]; then
lap "stage 2c: PRIVATE layer ($PRIV_DIR)"
[ -d "$PRIV_DIR" ] || { echo "PRIV_DIR is not a directory"; exit 2; }
# every per-machine image carries the OWNER'S name for the machine (his machines are Harry Potter places; ctg-infrastructure hosts/<name>/HOSTNAME),
# shown prefilled by the installer for confirmation. A generic default ('surface-pro') must never be possible again.
[ -s "$PRIV_DIR/hostname" ] || { echo "PRIV_DIR/hostname is missing: put the machine's name there (copy ctg-infrastructure hosts/<name>/HOSTNAME)"; exit 2; }
case "$(tr -d ' \t\r\n' < "$PRIV_DIR/hostname")" in surface-pro|surface|localhost|ubuntu|debian|gentoo|"") echo "PRIV_DIR/hostname is a generic name, not the owner's name for this machine"; exit 2 ;; esac
docker build $PLAT $ARCHARGS --build-context priv="$PRIV_DIR" -f common/Dockerfile.private --build-arg BASE=$ROOTFS_IMG -t $TAG-priv . 2>&1 | tail -12
docker image inspect $TAG-priv >/dev/null 2>&1 || { echo "private layer failed"; exit 1; }
ROOTFS_IMG=$TAG-priv; VNAME_PRIV="private-"
fi
lap "stage 3: assembly toolbox"
# Per-build tag: a shared live-iso-tools:latest could be untagged by the runner disk guard (or replaced by a
# parallel build) between this build and the docker run below (Horcrux run 7066: "pull access denied").
docker build $PLAT $ARCHARGS -q -f common/Dockerfile.tools -t $TAG-tools .
lap "stage 4: export rootfs + assemble ISO (no bind mounts: works from a job container using the host docker)"
ISO_NAME=$ISO_PREFIX${HW_PROFILE:+-$HW_PROFILE}-${ISO_VNAME:-${IMG_HW}$IMG-}$SUFFIX-$ARCH.iso   # owner rule: horcrux-surface-xfce-openrc-<date>-x86_64.iso (ISO_VNAME=surface-xfce-openrc-)
docker rm -f $TAG-asm >/dev/null 2>&1 || true
cid=$(docker create $ROOTFS_IMG /bin/true)
# Secure Boot signing (common/boot/secureboot-sign.sh): the key travels as an environment variable (no bind mounts here);
# a key FILE on the build host (bring your own key) is read into it. Neither is ever written into the image.
if [ -n "${SECUREBOOT_KEY_FILE:-}" ] && [ -z "${SECUREBOOT_SIGNING_KEY:-}" ]; then SECUREBOOT_SIGNING_KEY=$(cat "$SECUREBOOT_KEY_FILE"); fi
if [ -n "${SECUREBOOT_CERT_FILE:-}" ] && [ -z "${SECUREBOOT_CERT:-}" ]; then SECUREBOOT_CERT=$(cat "$SECUREBOOT_CERT_FILE"); fi
export SECUREBOOT=${SECUREBOOT:-auto} SECUREBOOT_SIGNING_KEY=${SECUREBOOT_SIGNING_KEY:-} SECUREBOOT_CERT=${SECUREBOOT_CERT:-}
# The runner's disk janitor can still untag the just-built tools image on a busy shared host (Horcrux run 9268: "pull access denied for
# horcrux-live-<pid>-tools" right after the build printed its id). The build is BuildKit-cached, so re-making it costs seconds: rebuild
# whenever the image is gone and retry the assembly run (up to 3 tries), instead of failing a 50-minute ISO build on a race.
assemble_run() {
  docker image inspect "$TAG-tools" >/dev/null 2>&1 || docker build $PLAT $ARCHARGS -q -f common/Dockerfile.tools -t $TAG-tools . >/dev/null
  docker export "$cid" | docker run -i $PLAT -e ARCH=$ARCH -e "SQUASH_COMP=${SQUASH_COMP:-}" -e SECUREBOOT -e SECUREBOOT_SIGNING_KEY -e SECUREBOOT_CERT --name $TAG-asm --memory=8g --cpus=$JOBS $TAG-tools \
    sh -c "mkdir -p /work/root /out && tar -x -C /work/root --anchored --exclude='dev/*' && assemble-iso.sh /work/root /out/$ISO_NAME '$ISO_LABEL' '$PROJECT_TITLE' '$PROJECT'"
}
for _try in 1 2 3; do
  assemble_run && break
  rc=$?
  [ "$_try" = 3 ] && exit "$rc"
  # rc 137 = SIGKILL (kernel/cgroup OOM on a busy shared runner: horcrux run 11559 server-systemd-aarch64 died here with an empty
  # error). The assembly is deterministic and BuildKit-cached, so a bounded retry (max 3 runs) is safe; any other rc is a real failure.
  if [ "$rc" = 137 ]; then
    echo "WARN: assembly run was SIGKILLed (rc=137, likely OOM on the runner); retrying ($_try/3)"; docker rm -f $TAG-asm >/dev/null 2>&1 || true; sleep 30
  else
    docker image inspect "$TAG-tools" >/dev/null 2>&1 && exit "$rc"   # the image is there: a real assembly failure, not the untag race
    echo "WARN: $TAG-tools vanished before the assembly run (rc=$rc); rebuilding it and retrying ($_try/3)"
  fi
  docker rm -f $TAG-asm >/dev/null 2>&1 || true
done
docker rm -v "$cid" >/dev/null; cid=
docker cp $TAG-asm:/out/$ISO_NAME "$OUT/$ISO_NAME"
( cd "$OUT" && sha256sum "$ISO_NAME" > "$ISO_NAME.sha256" && cat "$ISO_NAME.sha256" )
lap "done: $OUT/$ISO_NAME ($(du -h "$OUT/$ISO_NAME" | cut -f1))"
