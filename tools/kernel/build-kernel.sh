#!/bin/bash
# build-kernel.sh OUTDIR [VERSION]: build the Occlumency reference host kernel = allnoconfig + base.config + the hardened fragment (+ netless overlay),
# check every fragment line took effect, count the compiled source lines. Produces OUTDIR/{bzImage,config,fragment-check.txt,loc.json,modules/}.
# Needs: gcc make flex bison bc libssl-dev libelf-dev xz-utils curl python3.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
REPO=$(cd "$HERE/../.." && pwd)
OUT=$(mkdir -p "${1:?outdir}" && cd "$1" && pwd)
VER=${2:-$(awk '$1=="version"{print $2}' "$HERE/kernel.pin")}
SHA=$(awk -v v="$VER" '$1=="sha256"&&$2==v{print $3}' "$HERE/kernel.pin")
[ -n "$SHA" ] || { echo "no pinned sha256 for $VER in kernel.pin" >&2; exit 2; }
PROFILE=${PROFILE:-host}   # host: base + hardened fragment (+ netless); guest: the tiny test-guest kernel (no fragment, no line count); svc: guest + USB host stack + ALSA/HDA (the nested lab's own, until the lab uses the packages); usbvm / audiovm: the kernels of the USB VM and the audio VM (svcvm-base.config + the role's file: no network device)
FRAG=$REPO/gentoo/sys-kernel/horcrux-occlumency-kconfig/files/occlumency.config
NETLESS=$HERE/netless.config
J=${JOBS:-$(nproc)}
W=$OUT/work-$PROFILE; mkdir -p "$W"; cd "$W"
# one tarball cache for both profiles
[ -n "${TARBALL_DIR:-}" ] && mkdir -p "$TARBALL_DIR" && [ -f "$TARBALL_DIR/linux-$VER.tar.xz" ] && ln -sf "$TARBALL_DIR/linux-$VER.tar.xz" .
if [ ! -d "linux-$VER" ]; then
  [ -f "linux-$VER.tar.xz" ] || curl -fsSL --retry 5 -o "linux-$VER.tar.xz" "https://cdn.kernel.org/pub/linux/kernel/v${VER%%.*}.x/linux-$VER.tar.xz"
  echo "$SHA  linux-$VER.tar.xz" | sha256sum -c -
  tar xf "linux-$VER.tar.xz"
fi
cd "linux-$VER"
make -s allnoconfig
if [ "$PROFILE" = guest ]; then
  cp "$HERE/guest.config" "$W/merged.config"
elif [ "$PROFILE" = svc ]; then
  cat "$HERE/guest.config" "$HERE/svc.config" > "$W/merged.config"
elif [ "$PROFILE" = usbvm ] || [ "$PROFILE" = audiovm ]; then
  # the product kernels of the USB VM and the audio VM (packages sys-apps/horcrux-usbvm-image, horcrux-audiovm-image): what each needs and nothing else
  cat "$HERE/svcvm-base.config" "$HERE/$PROFILE.config" > "$W/merged.config"
else
  cat "$HERE/base.config" "$FRAG" > "$W/merged.config"
  [ "${NETLESS_OVERLAY:-1}" = 1 ] && cat "$NETLESS" >> "$W/merged.config"
fi
scripts/kconfig/merge_config.sh -m -O . .config "$W/merged.config" >/dev/null
# the kernel build key must not be generated per build into a shared tree: a throwaway key signs modules (lockdown refuses unsigned ones)
make -s olddefconfig
if [ "$PROFILE" = guest ] || [ "$PROFILE" = svc ] || [ "$PROFILE" = usbvm ] || [ "$PROFILE" = audiovm ]; then
  FR_G="$HERE/guest.config"; [ "$PROFILE" = svc ] && FR_G="$FR_G $HERE/svc.config"; { [ "$PROFILE" = usbvm ] || [ "$PROFILE" = audiovm ]; } && FR_G="$HERE/svcvm-base.config $HERE/$PROFILE.config"
  python3 "$HERE/check-fragment.py" .config $FR_G | tee "$OUT/fragment-check.txt" || { cp .config "$OUT/config.failed"; exit 3; }
  [ -z "${CONFIG_ONLY:-}" ] || { cp .config "$OUT/config"; echo "$PROFILE config checked (CONFIG_ONLY: not compiled)"; exit 0; }
  make -s -j"$J" bzImage 2>&1 | tail -n 40
  cp arch/x86/boot/bzImage "$OUT/bzImage"; cp .config "$OUT/config"
  echo "$PROFILE kernel $VER built"; exit 0
fi
FR="$HERE/base.config $FRAG"; [ "${NETLESS_OVERLAY:-1}" = 1 ] && FR="$FR $NETLESS"
python3 "$HERE/check-fragment.py" .config $FR | tee "$OUT/fragment-check.txt" || { cp .config "$OUT/config.failed"; exit 3; }
make -s -j"$J" bzImage modules 2>&1 | tail -n 40
make -s INSTALL_MOD_PATH="$OUT/modules" modules_install >/dev/null
cp arch/x86/boot/bzImage "$OUT/bzImage"; cp .config "$OUT/config"
python3 "$HERE/loc.py" . "$OUT/loc.json" "$W/linux-$VER.tar.xz" >/dev/null
echo "kernel $VER built: $(du -h "$OUT/bzImage" | cut -f1) bzImage, config options set: $(grep -c '^CONFIG_.*=[ym]' .config)"
