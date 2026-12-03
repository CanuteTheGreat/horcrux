#!/bin/bash
# bump-console-bin.sh --pv PV --tag TAG --dist FILE... [--keep N]
# Cut gentoo/app-emulation/horcrux-console-bin/horcrux-console-bin-PV.ebuild from the template
# (horcrux-console-bin.ebuild.in, @TAG@ = the GitHub release holding the tarballs) and write the Manifest DIST
# lines (BLAKE2B + SHA512, like repoman/pkgdev) for the given tarballs (named horcrux-console-PV-linux-<arch>.tar.gz).
# Keeps the newest N (default 3) versions. Idempotent: an existing PV with the same Manifest lines = "unchanged".
set -eu
dir="$(cd "$(dirname "$0")" && pwd)"; pv=""; tag=""; keep=3; dists=()
while [ $# -gt 0 ]; do
  case "$1" in
    --pv) pv=$2; shift 2;;
    --tag) tag=$2; shift 2;;
    --keep) keep=$2; shift 2;;
    --dist) shift; while [ $# -gt 0 ] && [ "${1#--}" = "$1" ]; do dists+=("$1"); shift; done;;
    *) echo "bad argument: $1" >&2; exit 64;;
  esac
done
case "$pv" in [0-9]*.[0-9]*_p[0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9]) ;; *) echo "PV must be <version>_p<YYYYMMDDHHMM>: $pv" >&2; exit 64;; esac
[ -n "$tag" ] && [ ${#dists[@]} -ge 1 ] || { echo "need --tag and --dist" >&2; exit 64; }
lines=$(python3 - "$pv" "${dists[@]}" <<'PY'
import hashlib, os, sys
pv, files = sys.argv[1], sys.argv[2:]
for f in sorted(files):
    n = os.path.basename(f)
    if not n.startswith(f"horcrux-console-{pv}-linux-") or not n.endswith(".tar.gz"):
        raise SystemExit(f"{n}: not a horcrux-console-{pv}-linux-<arch>.tar.gz")
    d = open(f, "rb").read()
    print(f"DIST {n} {len(d)} BLAKE2B {hashlib.blake2b(d).hexdigest()} SHA512 {hashlib.sha512(d).hexdigest()}")
PY
)
eb="$dir/horcrux-console-bin-$pv.ebuild"; man="$dir/Manifest"
if [ -f "$eb" ] && [ -f "$man" ] && [ "$(grep -F -x -c -f <(printf '%s\n' "$lines") "$man")" = "$(printf '%s\n' "$lines" | wc -l)" ]; then
  echo "unchanged $eb"; exit 0
fi
sed "s|@TAG@|$tag|g" "$dir/horcrux-console-bin.ebuild.in" > "$eb"
echo "created $eb"
# prune old versions (sorted as Portage would: same base version, stamp order) and rebuild the Manifest
(cd "$dir" && ls horcrux-console-bin-*_p*.ebuild | sort -V | head -n -"$keep" | xargs -r rm -v)
{ [ -f "$man" ] && cat "$man"; printf '%s\n' "$lines"; } | sort -u > "$man.new"
keepv=$(cd "$dir" && ls horcrux-console-bin-*_p*.ebuild | sed 's/^horcrux-console-bin-//; s/\.ebuild$//')
grep -F -f <(printf 'horcrux-console-%s-linux-\n' $keepv) "$man.new" > "$man" || true
rm -f "$man.new"
cat "$man"
