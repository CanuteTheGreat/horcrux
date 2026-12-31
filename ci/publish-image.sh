#!/usr/bin/env bash
# Publish a VM image (a directory: initrd.img, vmlinuz, manifest.json, manifest.json.asc made by the build workflow) so sys-apps/horcrux-<IMAGE>-image can fetch it.
#   publish-image.sh netvm|usbvm|audiovm DIR      prints  IMAGE_VERSION=<workspace version>_p<UTC YYYYMMDDHHMM>  on its last line
# Same channel and rules as ci/publish-guest-tools-iso.sh: the GitHub mirror's rolling `daily` release, a VERSIONED never-replaced name
# horcrux-<IMAGE>-image-<IMAGE_VERSION>.tar (+ .sha256, + OpenPGP .asc by build/live-iso/common/sign-artifacts.sh, the release key's process).
# The directory must ALREADY carry manifest.json.asc: an unsigned image is never uploaded. The manifest inside is what the HOST verifies.
# Env: GH_RELEASE_TOKEN, RELEASE_SIGNING_KEY, IMAGE_VERSION (optional), GH_REPO, RELEASE_TAG, KEEP.
set -euo pipefail
cd "$(dirname "$0")/.."
img=${1:?netvm, usbvm or audiovm}; dir=${2:?image directory}
case "$img" in netvm|usbvm|audiovm) ;; *) echo "image must be netvm, usbvm or audiovm: $img" >&2; exit 64;; esac
: "${GH_RELEASE_TOKEN:?GH_RELEASE_TOKEN is empty: no $img image is published}"
repo=${GH_REPO:-CanuteTheGreat/horcrux}; tag=${RELEASE_TAG:-daily}; keep=${KEEP:-4}
api=https://api.github.com/repos/$repo; upl=https://uploads.github.com/repos/$repo
H=(-H "Authorization: Bearer $GH_RELEASE_TOKEN" -H "Accept: application/vnd.github+json" -H "X-GitHub-Api-Version: 2022-11-28")
# the image's own kernel is part of the published archive (and of the signed manifest): an image without it is not published
for f in initrd.img vmlinuz manifest.json manifest.json.asc; do [ -s "$dir/$f" ] || { echo "$dir/$f is missing: nothing published" >&2; exit 66; }; done
IMAGE_VERSION=${IMAGE_VERSION:-$(python3 -I ci/relkit.py format image-pv "$(python3 -I ci/relkit.py cargo-version)" "$(date -u +%Y%m%d%H%M)")}   # _pre<stamp> for a -dev version
pn=horcrux-$img-image; name=$pn-$IMAGE_VERSION.tar
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
tar -C "$dir" --owner=0 --group=0 --numeric-owner --sort=name -cf "$tmp/$name" initrd.img vmlinuz manifest.json manifest.json.asc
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
curl -fsSL --retry 6 --retry-delay 10 --retry-all-errors -o "$tmp/back.tar" "https://github.com/$repo/releases/download/$tag/$name"
[ "$(sha256sum < "$tmp/back.tar")" = "$(sha256sum < "$tmp/$name")" ] || { echo "the published $name differs from the built image" >&2; exit 1; }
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
old=$(sed -nE "s/^[0-9]+\t$pn-(.*)\.tar\$/\1/p" "$tmp/assets.tsv" | sort -V | head -n -"$keep")
for v in $old; do
  for aid in $(awk -F'\t' -v p="$pn-$v.tar" '$2==p||$2==p".sha256"||$2==p".asc"||$2==p".sha256.asc"{print $1}' "$tmp/assets.tsv"); do
    curl -fsS -X DELETE "${H[@]}" "$api/releases/assets/$aid" && echo "pruned asset $aid (version $v)"
  done
done
echo "IMAGE_VERSION=$IMAGE_VERSION"
