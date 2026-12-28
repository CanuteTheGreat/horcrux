#!/usr/bin/env bash
# Publish the guest tools CD (ci/build-guest-tools-iso.sh output) so app-emulation/horcrux-guest-tools-iso can fetch it.
#   publish-guest-tools-iso.sh [ISO]          prints  ISO_VERSION=<version>_p<UTC YYYYMMDDHHMM>  on its last line
# (a workspace version X.Y.Z-dev becomes X.Y.Z_pre<stamp>, like app-emulation/horcrux-bin: "-dev" is no valid Gentoo version)
# The image goes onto the GitHub mirror's rolling `daily` release (the channel app-emulation/horcrux-bin already uses) under a VERSIONED,
# never-replaced name  horcrux-guest-tools-iso-<ISO_VERSION>.iso  (+ .sha256, + OpenPGP .asc). Unsigned = not uploaded (sign-artifacts.sh,
# same rule as every other release asset). Assets of all but the newest KEEP (default 4) versions are deleted afterwards; the overlay keeps
# 3 ebuilds (ci/bump-guest-tools-iso.sh), so every ebuild still has its file.
# Env: GH_RELEASE_TOKEN (GitHub token with repo scope, Forgejo secret), RELEASE_SIGNING_KEY (secret), ISO_VERSION (optional override),
#      GH_REPO (default CanuteTheGreat/horcrux), RELEASE_TAG (default daily), KEEP.
# The `daily` release must already exist (the live-iso daily creates it): a GitHub release is never created from here, because the
# GitHub repo is a push mirror and a tag made there would be pruned.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo_ver=$(sed -n '/^\[workspace.package\]/,/^\[/{s/^version *= *"\(.*\)"/\1/p}' Cargo.toml | head -1)
stamp=$(date -u +%Y%m%d%H%M)
case "$cargo_ver" in *-dev) pv=${cargo_ver%-dev}_pre$stamp;; *) pv=${cargo_ver}_p$stamp;; esac
ISO_VERSION=${ISO_VERSION:-$pv}
[[ $ISO_VERSION =~ ^[0-9]+\.[0-9]+\.[0-9]+_(p|pre)[0-9]{12}$ ]] || { echo "'$ISO_VERSION' is no valid package version (workspace version '$cargo_ver'): nothing published" >&2; exit 64; }
[ "${1:-}" != --print-version ] || { echo "$ISO_VERSION"; exit 0; }
iso=${1:-dist/horcrux-guest-tools.iso}
: "${GH_RELEASE_TOKEN:?GH_RELEASE_TOKEN is empty: no guest tools image is published}"
repo=${GH_REPO:-CanuteTheGreat/horcrux}; tag=${RELEASE_TAG:-daily}; keep=${KEEP:-4}
api=https://api.github.com/repos/$repo; upl=https://uploads.github.com/repos/$repo
H=(-H "Authorization: Bearer $GH_RELEASE_TOKEN" -H "Accept: application/vnd.github+json" -H "X-GitHub-Api-Version: 2022-11-28")
[ -s "$iso" ] || { echo "no image at $iso" >&2; exit 66; }
[ "$(dd if="$iso" bs=1 skip=32769 count=5 2>/dev/null)" = CD001 ] || { echo "$iso is not an ISO9660 image" >&2; exit 65; }
name=horcrux-guest-tools-iso-$ISO_VERSION.iso
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
cp "$iso" "$tmp/$name"
( cd "$tmp" && sha256sum "$name" > "$name.sha256" )
bash build/live-iso/common/sign-artifacts.sh "$tmp/$name" "$tmp/$name.sha256"
id=$(curl -fsS "${H[@]}" "$api/releases/tags/$tag" | python3 -c 'import json,sys;print(json.load(sys.stdin)["id"])') \
  || { echo "no GitHub release '$tag' on $repo (the live-iso daily creates it); nothing published" >&2; exit 1; }
for f in "$name" "$name.sha256" "$name.asc" "$name.sha256.asc"; do
  curl -fsS --retry 3 --retry-delay 10 --max-time 1800 "${H[@]}" -H 'Content-Type: application/octet-stream' -X POST -T "$tmp/$f" \
    "$upl/releases/$id/assets?name=$f" >/dev/null
  echo "attached $f ($(stat -c %s "$tmp/$f") bytes) to release $tag"
done
# read the asset back: the bytes users will fetch must be the bytes just built
curl -fsSL --retry 6 --retry-delay 10 --retry-all-errors -o "$tmp/back.iso" "https://github.com/$repo/releases/download/$tag/$name"
[ "$(sha256sum < "$tmp/back.iso")" = "$(sha256sum < "$iso")" ] || { echo "the published $name differs from the built image" >&2; exit 1; }
# prune: every asset of a version older than the newest $keep
page=1; : > "$tmp/assets.tsv"
while :; do
  curl -fsS "${H[@]}" "$api/releases/$id/assets?per_page=100&page=$page" > "$tmp/p.json"
  python3 - "$tmp/p.json" >> "$tmp/assets.tsv" <<'PY'
import json, sys
for a in json.load(open(sys.argv[1])):
    print(a["id"], a["name"], sep="\t")
PY
  [ "$(python3 -c 'import json,sys;print(len(json.load(open(sys.argv[1]))))' "$tmp/p.json")" -ge 100 ] && [ "$page" -lt 20 ] || break
  page=$((page+1))
done
# "_pre" sorts before "_p" of the same X.Y.Z (sort -V alone gets that wrong: compare with "~"); names that are no valid version
# (0.2.0-dev_p..., 2026-12-28) can never be installed and always go
all=$(sed -nE 's/^[0-9]+\thorcrux-guest-tools-iso-(.*)\.iso$/\1/p' "$tmp/assets.tsv")
old=$(printf '%s\n' "$all" | grep -E '^[0-9.]+_(p|pre)[0-9]+$' | sed 's/_pre/~/' | sort -V | sed 's/~/_pre/' | head -n -"$keep"; printf '%s\n' "$all" | grep -vE '^[0-9.]+_(p|pre)[0-9]+$' || true)
for v in $old; do
  for aid in $(awk -F'\t' -v p="horcrux-guest-tools-iso-$v.iso" '$2==p||$2==p".sha256"||$2==p".asc"||$2==p".sha256.asc"{print $1}' "$tmp/assets.tsv"); do
    curl -fsS -X DELETE "${H[@]}" "$api/releases/assets/$aid" && echo "pruned asset $aid (version $v)"
  done
done
echo "ISO_VERSION=$ISO_VERSION"
