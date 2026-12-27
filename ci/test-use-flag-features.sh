#!/usr/bin/env bash
# Test of ci/use-flag-features.sh: a cfg gate on another crate's own feature
# ("live" of horcrux-convert) must not become a horcrux-api feature to build.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
t=$(mktemp -d); trap 'rm -rf "$t"' EXIT
mkdir -p "$t/horcrux-api/src" "$t/crates/other/src"
cat > "$t/horcrux-api/Cargo.toml" <<'T'
[features]
default = ["a"]
a = []
b = []
nas-full = []
T
echo '#[cfg(feature = "a")] fn x() {}' > "$t/horcrux-api/src/lib.rs"
echo '#[cfg(feature = "live")] fn y() {}
#[cfg(feature = "a")] fn z() {}' > "$t/crates/other/src/lib.rs"
out=$(bash "$here/use-flag-features.sh" "$t")
[ "$(echo "$out" | grep '^gated=')" = "gated=a" ] || { echo "FAIL gated: $out"; exit 1; }
[ "$(echo "$out" | grep '^plain=')" = "plain=b" ] || { echo "FAIL plain: $out"; exit 1; }
# the real tree: every gated name is a horcrux-api feature, "live" is not among them
r=$(bash "$here/use-flag-features.sh" "$here/..")
echo "$r" | grep -qw live && { echo "FAIL: live listed: $r"; exit 1; }
echo "ok: use-flag-features"
