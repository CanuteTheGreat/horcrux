#!/usr/bin/env bash
# Print the Horcrux Console client version: the `version` of horcrux-desktop/Cargo.toml. The client has its own version
# and its own tags (console-vX.Y.Z, cut by ci/release-console.sh), independent of the Horcrux (hypervisor) release.
f="$(dirname "$0")/../horcrux-desktop/Cargo.toml"
awk '/^\[package\]/{p=1;next} /^\[/{p=0} p&&/^version *=/{gsub(/[" ]/,"",$3);print $3;exit}' "$f"
