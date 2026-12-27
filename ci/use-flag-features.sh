#!/usr/bin/env bash
# Lists the horcrux-api features the "USE-flag feature builds" job checks:
#   gated=<features that some cfg(feature = "..") gate uses>
#   plain=<the remaining features, compiled identical code, checked together>
# Only features DECLARED in horcrux-api/Cargo.toml [features] count. A cfg gate on
# a feature of another crate (e.g. horcrux-convert "live", which horcrux-api and
# horcrux-cli switch on by themselves) is not a flag a Gentoo user can pick, and
# `cargo check -p horcrux-api --features <it>` would fail with "does not contain
# this feature". Usage: use-flag-features.sh [repo-root]
set -euo pipefail
root=${1:-.}
cd "$root"
seen=$({ grep -rhoE 'feature *= *"[a-z0-9-]+"' horcrux-api/src horcrux-api/tests crates --include='*.rs' | grep -oE '"[a-z0-9-]+"' | tr -d '"' || true; } 2>/dev/null | sort -u)
all=$(sed -n '/^\[features\]/,/^\[/p' horcrux-api/Cargo.toml | grep -oE '^[a-z0-9-]+' | grep -v '^default$' | sort -u)
gated=$(comm -12 <(echo "$seen") <(echo "$all"))
plain=$(comm -13 <(echo "$seen") <(echo "$all") | grep -vE '^nas-(full|basic|apple|enterprise)$' | tr '\n' ',' | sed 's/,$//')
echo "gated=$(echo $gated)"
echo "plain=$plain"
