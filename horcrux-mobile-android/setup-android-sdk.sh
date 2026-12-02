#!/bin/bash
# Android SDK for building the app on a bare CI runner or build container:
# cmdline-tools, platform-tools, platform + build-tools for compileSdk 37
# (the NDK is installed by build-native.sh). ANDROID_HOME defaults to
# $HOME/android-sdk; a populated SDK is left as it is.
set -euo pipefail
SDK_ROOT="${ANDROID_HOME:-$HOME/android-sdk}"
TOOLS_ZIP="${ANDROID_CMDLINE_TOOLS_ZIP:-commandlinetools-linux-11076708_latest.zip}"
if [ ! -x "$SDK_ROOT/cmdline-tools/latest/bin/sdkmanager" ]; then
  mkdir -p "$SDK_ROOT/cmdline-tools"
  tmp="$(mktemp -d)"
  for i in 1 2 3; do
    curl -fsSL -o "$tmp/tools.zip" "https://dl.google.com/android/repository/$TOOLS_ZIP" && break
    sleep 5
  done
  unzip -q "$tmp/tools.zip" -d "$tmp"
  rm -rf "$SDK_ROOT/cmdline-tools/latest"
  mv "$tmp/cmdline-tools" "$SDK_ROOT/cmdline-tools/latest"
  rm -rf "$tmp"
fi
SM="$SDK_ROOT/cmdline-tools/latest/bin/sdkmanager"
(yes 2>/dev/null || true) | "$SM" --sdk_root="$SDK_ROOT" --licenses >/dev/null 2>&1 || true
"$SM" --sdk_root="$SDK_ROOT" "platform-tools" "platforms;android-37.0" "build-tools;37.0.0" >/dev/null
echo "Android SDK ready in $SDK_ROOT"
