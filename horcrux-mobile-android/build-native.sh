#!/bin/bash
# Builds the Horcrux Console client core for the Android app:
#   app/src/main/jniLibs/<abi>/libhorcrux_console_ffi.so   (NDK cross-builds)
#   app/build/generated/uniffi/uniffi/horcrux_console_ffi/*.kt (Kotlin bindings)
# The protocol lives in crates/horcrux-console-client; the app only binds it.
# Needs the Android SDK (ANDROID_HOME, cmdline-tools) and a Rust toolchain.
#   ABIS="arm64-v8a x86_64" PROFILE=dev bash horcrux-mobile-android/build-native.sh
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
SDK_ROOT="${ANDROID_HOME:-$HOME/android-sdk}"
NDK_VERSION="${NDK_VERSION:-27.2.12479018}"
API="${ANDROID_MIN_API:-26}"   # the app's minSdk
ABIS="${ABIS:-arm64-v8a armeabi-v7a x86_64}"
PROFILE="${PROFILE:-release}"
OUT="$HERE/app/src/main/jniLibs"
GEN="$HERE/app/build/generated/uniffi"

if ! command -v cargo >/dev/null 2>&1; then
  curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain stable >/dev/null
  export PATH="$HOME/.cargo/bin:$PATH"
fi
if [ ! -d "$SDK_ROOT/ndk/$NDK_VERSION" ]; then
  "$SDK_ROOT/cmdline-tools/latest/bin/sdkmanager" --sdk_root="$SDK_ROOT" "ndk;$NDK_VERSION" >/dev/null
fi
BIN="$SDK_ROOT/ndk/$NDK_VERSION/toolchains/llvm/prebuilt/linux-x86_64/bin"
[ -x "$BIN/aarch64-linux-android$API-clang" ] || { echo "NDK clang not found in $BIN" >&2; exit 1; }

dir=release
[ "$PROFILE" = dev ] && dir=debug
for abi in $ABIS; do
  case "$abi" in
    arm64-v8a)   target=aarch64-linux-android;   triple=aarch64-linux-android ;;
    armeabi-v7a) target=armv7-linux-androideabi; triple=armv7a-linux-androideabi ;;
    x86_64)      target=x86_64-linux-android;    triple=x86_64-linux-android ;;
    x86)         target=i686-linux-android;      triple=i686-linux-android ;;
    *) echo "unknown ABI $abi" >&2; exit 1 ;;
  esac
  rustup target add "$target" >/dev/null
  up="$(echo "$target" | tr 'a-z-' 'A-Z_')"
  lo="$(echo "$target" | tr '-' '_')"
  export "CARGO_TARGET_${up}_LINKER=$BIN/${triple}${API}-clang"
  export "CC_${lo}=$BIN/${triple}${API}-clang"
  export "AR_${lo}=$BIN/llvm-ar"
  # 16 KB page alignment (Android 15+ devices, required by Google Play)
  export "CARGO_TARGET_${up}_RUSTFLAGS=-C link-arg=-Wl,-z,max-page-size=16384"
  (cd "$ROOT" && cargo build -p horcrux-console-ffi --lib --profile "$PROFILE" --target "$target" \
    --config 'profile.release.strip=true')
  mkdir -p "$OUT/$abi"
  cp "$ROOT/target/$target/$dir/libhorcrux_console_ffi.so" "$OUT/$abi/"
  echo "libhorcrux_console_ffi.so $abi: $(stat -c %s "$OUT/$abi/libhorcrux_console_ffi.so") bytes"
done

# Kotlin bindings from a host build of the same crate (uniffi reads the
# interface from the library's metadata).
(cd "$ROOT" && cargo build -p horcrux-console-ffi --lib && \
  rm -rf "$GEN" && \
  cargo run -q -p horcrux-console-ffi --features bindgen --bin uniffi-bindgen -- \
    generate --library target/debug/libhorcrux_console_ffi.so --language kotlin --no-format --out-dir "$GEN")
find "$GEN" -name '*.kt' -printf 'bindings: %p\n'
