#!/usr/bin/env bash
# The version of app-emulation/horcrux-guest-tools-iso: always one that Portage accepts, and every later cut counts as newer.
# (2026-12-28: Cargo.toml 0.2.0-dev became horcrux-guest-tools-iso-0.2.0-dev_p...: "Invalid ebuild name" on every machine.)
set -euo pipefail
cd "$(dirname "$0")/.."
t=$(mktemp -d); trap 'rm -rf "$t"' EXIT
fail() { echo "FAIL $*" >&2; exit 1; }
v=$(bash ci/publish-guest-tools-iso.sh --print-version)
[[ $v =~ ^[0-9]+\.[0-9]+\.[0-9]+_(p|pre)[0-9]{12}$ ]] || fail "publish would use '$v'"
if ISO_VERSION=0.2.0-dev_p202612281330 bash ci/publish-guest-tools-iso.sh --print-version >/dev/null 2>&1; then fail "publish accepts an invalid version"; fi
python3 - "$t/x.iso" <<'P'
import sys
b=bytearray(40000); b[32769:32774]=b"CD001"; b[32808:32840]=b"HXTOOLS".ljust(32); open(sys.argv[1],"wb").write(b)
P
d=$t/ov/app-emulation/horcrux-guest-tools-iso
cut() { bash ci/bump-guest-tools-iso.sh --version "$1" --iso "$t/x.iso" --dir "$d" >/dev/null 2>&1; }
cut 0.1.5_p202612251323 || fail "first cut"
cut 0.2.0_pre202612280100 || fail "a dev build after the last release must be newer"
cut 0.2.0_pre202612280200 || fail "the next dev build must be newer"
cut 0.2.0_p202701010000 || fail "the release after its dev builds must be newer"
if cut 0.2.0_pre202701020000; then fail "a dev build of a released version must be refused"; fi
if cut 0.3.0-dev_p202701020000; then fail "an invalid version must be refused"; fi
[ "$(ls "$d"/*.ebuild | wc -l)" = 3 ] && [ ! -e "$d/horcrux-guest-tools-iso-0.1.5_p202612251323.ebuild" ] || fail "the oldest cut must be the one that is pruned"
touch "$d/horcrux-guest-tools-iso-0.3.0-dev_p1.ebuild"
if python3 gentoo/ci/check-ebuild-names.py "$t/ov" >/dev/null; then fail "check-ebuild-names.py misses an invalid name"; fi
echo "ok - guest tools image versions"
