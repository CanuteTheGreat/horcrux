#!/usr/bin/env bash
# Cut a Horcrux Console (client) release: ci/release-console.sh X.Y.Z[-pre]
#
# The client (horcrux-desktop, horcrux-console-client, horcrux-console-ffi, the Android and iOS apps, the web console
# page) has its own version and its own tags, independent of the Horcrux (hypervisor) release ci/release.sh:
#   * sets `version` in the three client crates (and their Cargo.lock entries), commits "console release: vX.Y.Z"
#   * creates the annotated tag console-vX.Y.Z, which console-desktop-release.yml publishes (names horcrux-console-<tag>-*)
# The Android versionName/versionCode (horcrux-mobile-android/app/build.gradle) and the iOS MARKETING_VERSION
# (horcrux-ios/project.yml) are bumped for their store tracks by the mobile release flow, not by this script.
# Nothing is pushed: `git push origin main console-vX.Y.Z`.
set -euo pipefail
ver="${1:?usage: ci/release-console.sh X.Y.Z[-pre]}"; ver="${ver#v}"; tag="console-v$ver"
cd "$(git rev-parse --show-toplevel)"
[[ "$ver" =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[0-9A-Za-z.-]+)?$ ]] || { echo "not a semver version: $ver" >&2; exit 2; }
[ "$(git branch --show-current)" = main ] || { echo "release from main only" >&2; exit 2; }
git diff --quiet && git diff --cached --quiet || { echo "working tree not clean" >&2; exit 2; }
git fetch -q --tags origin main
[ "$(git rev-parse HEAD)" = "$(git rev-parse origin/main)" ] || { echo "HEAD is not origin/main: pull first" >&2; exit 2; }
git rev-parse -q --verify "refs/tags/$tag" >/dev/null && { echo "$tag already exists" >&2; exit 2; }
crates=(horcrux-desktop crates/horcrux-console-client crates/horcrux-console-ffi)
python3 - "$ver" "${crates[@]}" <<'PY'
import re, sys
ver, dirs = sys.argv[1], sys.argv[2:]
names = []
for d in dirs:
    p = d + "/Cargo.toml"
    s = open(p).read()
    m = re.search(r'(\[package\]\s*\nname\s*=\s*"([^"]+)"[^\[]*?\nversion\s*=\s*")([^"]+)(")', s)
    if not m:
        sys.exit(f"{p}: no own `version` in [package] (the client versions itself)")
    names.append(m.group(2))
    open(p, "w").write(s[:m.start(3)] + ver + s[m.end(3):])
    print(f"{p}: {m.group(3)} -> {ver}")
blocks = open("Cargo.lock").read().split("\n[[package]]\n")
for i, b in enumerate(blocks):
    m = re.match(r'name = "([^"]+)"\nversion = "[^"]+"', b)
    if m and m.group(1) in names and "\nsource = " not in b:
        blocks[i] = re.sub(r'^(name = "[^"]+"\nversion = ")[^"]+"', r"\g<1>" + ver + '"', b, count=1)
open("Cargo.lock", "w").write("\n[[package]]\n".join(blocks))
PY
[ "$(bash ci/console-version.sh)" = "$ver" ] || { echo "version did not change" >&2; exit 1; }
git add "${crates[@]/%//Cargo.toml}" Cargo.lock
git commit -q -m "console release: $tag"
if [ "${RELEASE_SIGN:-0}" = 1 ]; then git tag -s -m "Horcrux Console $tag" "$tag"; else git tag -a -m "Horcrux Console $tag" "$tag"; fi
echo "client release commit $(git rev-parse --short HEAD) tagged $tag."
echo "next: git push origin main $tag"
