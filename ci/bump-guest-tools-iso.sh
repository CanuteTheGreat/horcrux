#!/usr/bin/env bash
# Cut app-emulation/horcrux-guest-tools-iso-<ver>.ebuild + its thin Manifest for a PUBLISHED guest tools image.
#   bump-guest-tools-iso.sh --version <PV> [--iso FILE] [--dir DIR] [--keep N] [--url URL] [--wire]
# PV = <X.Y.Z>_p<YYYYMMDDHHMM>, or <X.Y.Z>_pre<YYYYMMDDHHMM> while the workspace version is X.Y.Z-dev (ci/publish-guest-tools-iso.sh prints it). Without --iso the image is DOWNLOADED from the
# release URL the ebuild's SRC_URI points at, so the digests are those of the bytes users will fetch; they are computed here, never typed.
# The image must be an ISO9660 volume labelled HXTOOLS. Writes the ebuild from ci/guest-tools-iso.ebuild.in, DIST line (BLAKE2B + SHA512),
# prunes all but the newest N ebuilds (default 3). Idempotent for an existing version with the same digests; a different digest for an
# existing version is refused (exit 3). Exit 2: the version is not newer than the newest cut one.
# --wire: ALSO make the node packages depend on it (RDEPEND app-emulation/horcrux-guest-tools-iso in every horcrux-bin and horcrux ebuild
# next to --dir). This is what makes the CD present after a plain `emerge horcrux-bin` with no configuration. It happens in the SAME run
# that cuts the first ebuild on purpose: a dependency on a package with no ebuild breaks every emerge of the node (gentoo/ci/
# check-guest-tools-iso.py refuses that state). Idempotent.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
wire=0; ver=""; iso=""; dir="$here/../gentoo/app-emulation/horcrux-guest-tools-iso"; keep=3; url=""
while [ $# -gt 0 ]; do
  case "$1" in
    --version) ver=$2; shift 2;; --iso) iso=$2; shift 2;; --dir) dir=$2; shift 2;; --keep) keep=$2; shift 2;; --url) url=$2; shift 2;; --wire) wire=1; shift;;
    *) echo "bad argument: $1" >&2; exit 64;;
  esac
done
[[ $ver =~ ^[0-9]+\.[0-9]+\.[0-9]+_(p|pre)[0-9]{12}$ ]] || { echo "--version must be X.Y.Z_pYYYYMMDDHHMM or X.Y.Z_preYYYYMMDDHHMM: '$ver'" >&2; exit 64; }
vsort() { sed 's/_pre/~/' | sort -V | sed 's/~/_pre/'; }   # _pre comes before _p of the same X.Y.Z
pn=horcrux-guest-tools-iso; p="$pn-$ver"
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
if [ -z "$iso" ]; then
  url=${url:-https://github.com/CanuteTheGreat/horcrux/releases/download/daily/$p.iso}
  curl -fsSL --retry 6 --retry-delay 10 --retry-all-errors --max-time 600 -o "$tmp/$p.iso" "$url"
  iso="$tmp/$p.iso"
fi
[ -s "$iso" ] || { echo "no image: $iso" >&2; exit 66; }
[ "$(dd if="$iso" bs=1 skip=32769 count=5 2>/dev/null)" = CD001 ] || { echo "$iso is not an ISO9660 image" >&2; exit 65; }
label=$(dd if="$iso" bs=1 skip=32808 count=32 2>/dev/null | tr -d ' \0')
[ "$label" = HXTOOLS ] || { echo "$iso has volume label '$label', not HXTOOLS" >&2; exit 65; }
size=$(stat -c %s "$iso")
b2=$(b2sum "$iso" | cut -d' ' -f1); s512=$(sha512sum "$iso" | cut -d' ' -f1)
[ "${#b2}" = 128 ] && [ "${#s512}" = 128 ] || { echo "digest computation failed" >&2; exit 70; }
line="DIST $p.iso $size BLAKE2B $b2 SHA512 $s512"
wire_deps() {
  [ "$wire" = 1 ] || return 0
  local f
  # real ebuilds only: an alias (a pruned build, no source) is never wired (ci/real-ebuilds.sh)
  for f in $("$(dirname "${BASH_SOURCE[0]}")/real-ebuilds.sh" "$dir"/../horcrux-bin/horcrux-bin-*.ebuild "$dir"/../horcrux/horcrux-*.ebuild); do
    [ -f "$f" ] || continue
    grep -q '^[[:space:]]*app-emulation/horcrux-guest-tools-iso$' "$f" && continue
    grep -q '^RDEPEND="$' "$f" || { echo "cannot wire $f: no RDEPEND=\" line" >&2; exit 70; }
    sed -i '0,/^RDEPEND="$/s//RDEPEND="\n\tapp-emulation\/horcrux-guest-tools-iso/' "$f"
    echo "wired the dependency into $f"
  done
}
mkdir -p "$dir"; mf="$dir/Manifest"; touch "$mf"
if grep -q "^DIST $p.iso " "$mf"; then
  [ "$(grep "^DIST $p.iso " "$mf")" = "$line" ] || { echo "$p is already cut with different digests; never re-cut a version" >&2; exit 3; }
  wire_deps; echo "unchanged $dir/$p.ebuild"; exit 0
fi
newest=$(cd "$dir" && ls $pn-*.ebuild 2>/dev/null | sed -E "s/^$pn-(.*)\.ebuild/\1/" | vsort | tail -1 || true)
if [ -n "$newest" ] && [ "$(printf '%s\n%s\n' "$newest" "$ver" | vsort | tail -1)" != "$ver" ]; then
  echo "version $ver is not newer than $newest" >&2; exit 2
fi
cp "$here/guest-tools-iso.ebuild.in" "$dir/$p.ebuild"
echo "$line" >> "$mf"
echo "created $dir/$p.ebuild ($size bytes, sha512 ${s512:0:16}...)"
# prune the older cuts and their DIST lines
for old in $(cd "$dir" && ls $pn-*.ebuild | sed -E "s/^$pn-(.*)\.ebuild/\1/" | vsort | head -n -"$keep"); do
  rm -v "$dir/$pn-$old.ebuild"; sed -i "/^DIST $pn-$old\.iso /d" "$mf"
done
sort -o "$mf" "$mf"
wire_deps
python3 "$here/../gentoo/ci/check-ebuild-names.py" "$dir"   # never hand Portage a name that it refuses
