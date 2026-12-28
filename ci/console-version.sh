#!/usr/bin/env bash
# Print the Horcrux Console client version: the `version` of horcrux-desktop/Cargo.toml. The client has its own version
# and its own tags (console-vX.Y.Z, cut by ci/release-console.sh), independent of the Horcrux (hypervisor) release.
f="$(dirname "$0")/../horcrux-desktop/Cargo.toml"
v=$(awk '/^\[package\]/{p=1;next} /^\[/{p=0} p&&/^version *=/{gsub(/[" ]/,"",$3);print $3;exit}' "$f")
# the client's MSI, macOS pkg/plist and Linux packages all need plain numbers: a "-dev" here would break each of them (2026-12-28)
[[ $v =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "client version '$v' in horcrux-desktop/Cargo.toml must be X.Y.Z (MSI, pkg and deb/rpm versions)" >&2; exit 1; }
echo "$v"
