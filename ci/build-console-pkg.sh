#!/usr/bin/env bash
# Build the Horcrux Console (desktop client) macOS installers: a universal
# (arm64 + x86_64) "Horcrux Console.app" (icon, horcrux-console:// links)
#   $OUT_DIR/horcrux-console-<version>-macos.pkg   installer (Applications)
#   $OUT_DIR/horcrux-console-<version>-macos.dmg   disk image: drag the app to Applications
# Runs ON macOS (needs Xcode command line tools: the Apple SDK frameworks
# VideoToolbox, CoreMedia, CoreVideo, GameController and AppKit are linked,
# and pkgbuild/productbuild/lipo/iconutil/hdiutil are Apple tools). Linux can
# only `cargo clippy` these targets (see .forgejo/workflows/console-desktop.yml).
# Signing: the app is ad-hoc signed (Apple silicon needs a signature to run).
# A Developer ID signature + notarization needs the Apple Developer Program
# (not enrolled yet): set APP_SIGN_IDENTITY ("Developer ID Application: ...")
# and PKG_SIGN_IDENTITY ("Developer ID Installer: ...") once it exists; until
# then Gatekeeper asks the user to allow the app once (System Settings >
# Privacy & Security > Open Anyway), see docs/CONSOLE-DESKTOP.md.
# Env: OUT_DIR (default dist), SKIP_BUILD=1 to reuse a build, HX_BUILD (build
#      number for CFBundleVersion, e.g. the daily stamp YYYYMMDDHHMM; default
#      the workspace version), APP_SIGN_IDENTITY, PKG_SIGN_IDENTITY.
set -euo pipefail
cd "$(dirname "$0")/.."
[ "$(uname -s)" = Darwin ] || { echo "build-console-pkg.sh runs on macOS only" >&2; exit 1; }
OUT_DIR="${OUT_DIR:-dist}"
VERSION="$(awk '/^\[workspace.package\]/{f=1;next} /^\[/{f=0} f&&/^version *=/{gsub(/[" ]/,"",$3);print $3;exit}' Cargo.toml)"
[ -n "$VERSION" ] || { echo "cannot read the workspace version from Cargo.toml" >&2; exit 1; }
BUILD="${HX_BUILD:-$VERSION}"
TARGET_DIR="${CARGO_TARGET_DIR:-target}"
if [ -z "${SKIP_BUILD:-}" ]; then
  for t in aarch64-apple-darwin x86_64-apple-darwin; do
    rustup target add "$t" >/dev/null
    MACOSX_DEPLOYMENT_TARGET=11.0 cargo build -p horcrux-desktop --release --locked --target "$t"
  done
fi
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
APP="$WORK/root/Applications/Horcrux Console.app"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
lipo -create -output "$APP/Contents/MacOS/horcrux-console" \
  "$TARGET_DIR/aarch64-apple-darwin/release/horcrux-console" \
  "$TARGET_DIR/x86_64-apple-darwin/release/horcrux-console"
strip -x "$APP/Contents/MacOS/horcrux-console"
sed -e "s/@VERSION@/$VERSION/g" -e "s/@BUILD@/$BUILD/g" packaging/macos/Info.plist > "$APP/Contents/Info.plist"
plutil -lint "$APP/Contents/Info.plist"
# icon: the crest scales from branding/ (crops/scales only, see branding/README.md)
IS="$WORK/HorcruxConsole.iconset"; mkdir -p "$IS"
for px in 16 32 128 256 512; do
  cp "branding/horcrux-mark-$px.png" "$IS/icon_${px}x${px}.png"
done
cp branding/horcrux-mark-32.png "$IS/icon_16x16@2x.png"
cp branding/horcrux-mark-64.png "$IS/icon_32x32@2x.png"
cp branding/horcrux-mark-256.png "$IS/icon_128x128@2x.png"
cp branding/horcrux-mark-512.png "$IS/icon_256x256@2x.png"
iconutil -c icns -o "$APP/Contents/Resources/HorcruxConsole.icns" "$IS"
# the settings example (= the defaults); each user's own settings live in
# ~/Library/Application Support/horcrux/console.toml
cp packaging/linux/horcrux-console.toml "$APP/Contents/Resources/console.toml.example"
cp LICENSE "$APP/Contents/Resources/LICENSE"
if [ -n "${APP_SIGN_IDENTITY:-}" ]; then
  codesign --force --options runtime --timestamp --sign "$APP_SIGN_IDENTITY" "$APP"   # hardened runtime: needed for notarization
else
  codesign --force --sign - "$APP"
fi
codesign --verify --strict --verbose=1 "$APP"
mkdir -p "$OUT_DIR"
OUT="$(cd "$OUT_DIR" && pwd)"
pkgbuild --root "$WORK/root" --identifier solutions.errant.horcrux.console --version "$VERSION.$BUILD" \
  --install-location / "$WORK/component.pkg"
PKG="$OUT/horcrux-console-$VERSION-macos.pkg"
if [ -n "${PKG_SIGN_IDENTITY:-}" ]; then
  productbuild --package "$WORK/component.pkg" --sign "$PKG_SIGN_IDENTITY" "$PKG"
else
  productbuild --package "$WORK/component.pkg" "$PKG"
fi
pkgutil --payload-files "$PKG" | grep -q 'Horcrux Console.app/Contents/MacOS/horcrux-console'
# disk image: the app + a link to /Applications (drag to install)
DMGROOT="$WORK/dmg"; mkdir -p "$DMGROOT"
cp -R "$APP" "$DMGROOT/"
ln -s /Applications "$DMGROOT/Applications"
DMG="$OUT/horcrux-console-$VERSION-macos.dmg"
rm -f "$DMG"
hdiutil create -quiet -volname "Horcrux Console" -srcfolder "$DMGROOT" -fs HFS+ -format UDZO "$DMG"
hdiutil verify -quiet "$DMG"
echo "built $PKG and $DMG (version $VERSION, build $BUILD)"
