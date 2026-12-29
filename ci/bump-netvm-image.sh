#!/usr/bin/env bash
# Cut sys-apps/horcrux-netvm-image-<ver>.ebuild + its thin Manifest for a PUBLISHED net VM image archive.
#   bump-netvm-image.sh --version <PV> [--file FILE] [--dir DIR] [--keep N]
# Same rules as ci/bump-guest-tools-iso.sh: digests are computed here from the bytes users will fetch, never typed; a different digest for an
# existing version is refused (exit 3); a version that is not newer is refused (exit 2); the newest N (default 3) ebuilds are kept, so the previous
# images stay installable for the way back.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
ver=""; file=""; dir="$here/../gentoo/sys-apps/horcrux-netvm-image"; keep=3
while [ $# -gt 0 ]; do case "$1" in
  --version) ver=$2; shift 2;; --file) file=$2; shift 2;; --dir) dir=$2; shift 2;; --keep) keep=$2; shift 2;; *) echo "bad argument: $1" >&2; exit 64;; esac; done
case "$ver" in [0-9]*.[0-9]*.[0-9]*_p[0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9]|[0-9]*.[0-9]*.[0-9]*_pre[0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9]) ;; *) echo "--version must be X.Y.Z_p[re]YYYYMMDDHHMM (or _pre for a -dev line): '$ver'" >&2; exit 64;; esac
pn=horcrux-netvm-image; p="$pn-$ver"
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
if [ -z "$file" ]; then
  curl -fsSL --retry 6 --retry-delay 10 --retry-all-errors --max-time 600 -o "$tmp/$p.tar" "https://github.com/CanuteTheGreat/horcrux/releases/download/daily/$p.tar"
  file="$tmp/$p.tar"
fi
[ -s "$file" ] || { echo "no archive: $file" >&2; exit 66; }
tar -tf "$file" | grep -qx 'manifest.json.asc' || { echo "$file carries no manifest.json.asc: unsigned images are never cut" >&2; exit 65; }
size=$(stat -c %s "$file"); b2=$(b2sum "$file" | cut -d' ' -f1); s512=$(sha512sum "$file" | cut -d' ' -f1)
[ "${#b2}" = 128 ] && [ "${#s512}" = 128 ] || { echo "digest computation failed" >&2; exit 70; }
line="DIST $p.tar $size BLAKE2B $b2 SHA512 $s512"
mkdir -p "$dir"; mf="$dir/Manifest"; touch "$mf"
if grep -q "^DIST $p.tar " "$mf"; then
  [ "$(grep "^DIST $p.tar " "$mf")" = "$line" ] || { echo "$p is already cut with different digests; never re-cut a version" >&2; exit 3; }
  echo "unchanged $dir/$p.ebuild"; exit 0
fi
newest=$(cd "$dir" && ls $pn-*.ebuild 2>/dev/null | sed -E "s/^$pn-(.*)\.ebuild/\1/" | sort -V | tail -1 || true)
if [ -n "$newest" ] && [ "$(printf '%s\n%s\n' "$newest" "$ver" | sort -V | tail -1)" != "$ver" ]; then echo "version $ver is not newer than $newest" >&2; exit 2; fi
cp "$here/netvm-image.ebuild.in" "$dir/$p.ebuild"
echo "$line" >> "$mf"
echo "created $dir/$p.ebuild ($size bytes)"
for old in $(cd "$dir" && ls $pn-*.ebuild | sed -E "s/^$pn-(.*)\.ebuild/\1/" | sort -V | head -n -"$keep"); do
  rm -v "$dir/$pn-$old.ebuild"; sed -i "/^DIST $pn-$old\.tar /d" "$mf"
done
sort -o "$mf" "$mf"
