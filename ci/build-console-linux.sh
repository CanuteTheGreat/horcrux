#!/usr/bin/env bash
# Build the Horcrux Console desktop client for Linux on this machine's
# architecture (x86_64 or aarch64) and package it three ways:
#   $OUT_DIR/horcrux-console-<version>-linux-<arch>.tar.gz   portable tarball
#       (bin/, share/ with the menu entry, icons and settings example,
#       install.sh for ~/.local or a prefix, README, LICENSE)
#   $OUT_DIR/horcrux-console_<version>-<release>_<amd64|arm64>.deb
#   $OUT_DIR/horcrux-console-<version>-<release>.<x86_64|aarch64>.rpm
# The binary links only glibc (everything else is loaded at run time), so
# build it on the OLDEST glibc we support: CI runs this in ubuntu:22.04
# (ubuntu:22.04, glibc 2.35: Ubuntu 22.04+, Debian 12+, Fedora 36+, RHEL 10+); the script
# refuses a binary that needs a newer glibc than MAX_GLIBC.
# Env: OUT_DIR (dist), HX_RELEASE (package release: build stamp YYYYMMDDHHMM
#      for the daily, default 1), SKIP_BUILD=1, CARGO_TARGET_DIR, MAX_GLIBC
#      (2.35), NFPM_VERSION / NFPM_SHA256_<arch>.
set -euo pipefail
cd "$(dirname "$0")/.."
OUT_DIR="${OUT_DIR:-dist}"
HX_RELEASE="${HX_RELEASE:-1}"
MAX_GLIBC="${MAX_GLIBC:-2.35}"
NFPM_VERSION="${NFPM_VERSION:-2.49.0}"
NFPM_SHA256_x86_64="${NFPM_SHA256_x86_64:-2afaa5ffb5e3493402e31e7c67a5a1fb42133e3f66fc315ca0051934125561c7}"
NFPM_SHA256_arm64="${NFPM_SHA256_arm64:-d4eee71839e92c68cbd3b101640bad32d2856fc551acae0635be9118e48c9d9c}"
case "$HX_RELEASE" in *[!0-9]*|'') echo "HX_RELEASE must be digits: $HX_RELEASE" >&2; exit 64;; esac
ARCH="$(uname -m)"
case "$ARCH" in
  x86_64) DEBARCH=amd64; NFPM_ARCH=x86_64;;
  aarch64|arm64) ARCH=aarch64; DEBARCH=arm64; NFPM_ARCH=arm64;;
  *) echo "unsupported architecture $ARCH" >&2; exit 1;;
esac
VERSION="$(bash ci/console-version.sh)"
[ -n "$VERSION" ] || { echo "no client version (ci/console-version.sh)" >&2; exit 1; }
TARGET_DIR="${CARGO_TARGET_DIR:-target}"
[ -n "${SKIP_BUILD:-}" ] || cargo build -p horcrux-desktop --release --locked
BIN="$TARGET_DIR/release/horcrux-console"
[ -x "$BIN" ] || { echo "missing $BIN" >&2; exit 1; }
WORK="$(mktemp -d)"; trap 'rm -rf "$WORK"' EXIT
NAME="horcrux-console-$VERSION-linux-$ARCH"
S="$WORK/$NAME"
mkdir -p "$S/bin" "$S/share/applications" "$S/share/horcrux-console" "$S/share/doc/horcrux-console"
cp "$BIN" "$S/bin/horcrux-console"; strip "$S/bin/horcrux-console"
# glibc baseline: the newest GLIBC_x.y symbol version the binary needs
need="$(objdump -T "$S/bin/horcrux-console" | grep -o 'GLIBC_[0-9][0-9.]*' | sed 's/GLIBC_//' | sort -V | tail -1)"
[ "$(printf '%s\n%s\n' "$need" "$MAX_GLIBC" | sort -V | tail -1)" = "$MAX_GLIBC" ] \
  || { echo "the binary needs glibc $need, newer than the supported baseline $MAX_GLIBC: build on an older system" >&2; exit 1; }
if objdump -p "$S/bin/horcrux-console" | awk '/NEEDED/{print $2}' | grep -v -E '^(libc|libm|libdl|libpthread|librt|libgcc_s|libasound|ld-linux.*)\.so' ; then
  echo "the binary links a library other than glibc/libgcc/ALSA (listed above): it would not run everywhere" >&2; exit 1
fi
echo "binary: glibc >= $need, links only glibc (and libasound, the audio dependency declared in nfpm-console.yaml)"
cp packaging/linux/horcrux-console.desktop "$S/share/applications/"
cp packaging/linux/horcrux-console.toml "$S/share/horcrux-console/console.toml.example"
for px in 16 32 48 64 128 256 512; do
  mkdir -p "$S/share/icons/hicolor/${px}x${px}/apps"
  cp "branding/horcrux-mark-$px.png" "$S/share/icons/hicolor/${px}x${px}/apps/horcrux-console.png"
done
cp packaging/linux/horcrux-console.README "$S/share/doc/horcrux-console/README"
cp LICENSE "$S/share/doc/horcrux-console/LICENSE"
cp packaging/linux/horcrux-console.README "$S/README"
cp LICENSE "$S/LICENSE"
install -m 0755 packaging/linux/horcrux-console-install.sh "$S/install.sh"
mkdir -p "$OUT_DIR"; OUT="$(cd "$OUT_DIR" && pwd)"
# reproducible-ish: fixed owner and order
tar --owner=0 --group=0 --numeric-owner --sort=name -C "$WORK" -czf "$OUT/$NAME.tar.gz" "$NAME"
# nfpm (pinned, checksum-checked)
if command -v nfpm >/dev/null 2>&1 && nfpm --version 2>/dev/null | grep -q "$NFPM_VERSION"; then NFPM=nfpm; else
  t="nfpm_${NFPM_VERSION}_Linux_${NFPM_ARCH}.tar.gz"; want_var="NFPM_SHA256_$NFPM_ARCH"
  curl -fsSL --retry 3 -o "$WORK/$t" "https://github.com/goreleaser/nfpm/releases/download/v${NFPM_VERSION}/$t"
  echo "${!want_var}  $WORK/$t" | sha256sum -c --quiet
  tar -xzf "$WORK/$t" -C "$WORK" nfpm; NFPM="$WORK/nfpm"
fi
# the stage tree minus the tarball-only files; rendered recipe (nfpm does not expand env vars in paths)
sed -e "s|\${HX_VERSION}|$VERSION|g" -e "s|\${HX_RELEASE}|$HX_RELEASE|g" -e "s|\${HX_ARCH}|$DEBARCH|g" -e "s|\${HX_STAGE}|$S|g" \
  packaging/linux/nfpm-console.yaml > "$WORK/nfpm.yaml"
"$NFPM" package -f "$WORK/nfpm.yaml" -p deb -t "$OUT/horcrux-console_${VERSION}-${HX_RELEASE}_${DEBARCH}.deb"
"$NFPM" package -f "$WORK/nfpm.yaml" -p rpm -t "$OUT/horcrux-console-${VERSION}-${HX_RELEASE}.${ARCH}.rpm"
ls -l "$OUT"/horcrux-console*"$VERSION"*
