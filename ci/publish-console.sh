#!/usr/bin/env bash
# publish-console.sh <daily|tag> <stamp> <file>...
# Deliver Horcrux Console desktop client packages (ci/build-console-{linux,msi,pkg}.sh output) the way every
# Horcrux download is delivered: on the public GitHub mirror's release (the product site's /download/ URLs
# redirect there; owner rule: no downloads on Forgejo), each file with a .sha256 and a detached OpenPGP
# signature (.asc, the Errant Solutions release key, verified against keys/release-signing.asc before upload),
# plus SHA256SUMS-console-<channel> (+ .asc) over every console package on that release.
#   daily: the rolling pre-release `daily` (assets replaced in place, stable names horcrux-console-daily-*);
#          the Linux tarballs also go up under their stamped, never-replaced name
#          horcrux-console-<version>_p<stamp>-linux-<arch>.tar.gz for the Gentoo package (newest 3 kept).
#   tag:   the release of the pushed v* tag (GITHUB_REF_NAME), names horcrux-console-<tag>-*.
# Published names (CH = daily or the tag):
#   horcrux-console-CH-linux-{x86_64,aarch64}.tar.gz   horcrux-console-CH-{amd64,arm64}.deb
#   horcrux-console-CH-{x86_64,aarch64}.rpm            horcrux-console-CH-windows-x64.msi
#   horcrux-console-CH-macos.pkg  horcrux-console-CH-macos.dmg
# Env: GH_RELEASE_TOKEN, RELEASE_SIGNING_KEY (unset = nothing is published), GH_REPO (CanuteTheGreat/horcrux),
#      DAILY_TAG (daily), FORGEJO_TOKEN/GITHUB_SERVER_URL/GITHUB_REPOSITORY (mirror sync for a new tag).
set -euo pipefail
mode=${1:?usage: publish-console.sh <daily|tag> <stamp> <file>...}; stamp=${2:?stamp}; shift 2
[ $# -ge 1 ] || { echo "no files" >&2; exit 2; }
: "${GH_RELEASE_TOKEN:?GH_RELEASE_TOKEN is not set: nothing can be delivered}"
HERE=$(cd "$(dirname "$0")" && pwd)
SIGN=$HERE/../build/live-iso/common/sign-artifacts.sh
repo=${GH_REPO:-CanuteTheGreat/horcrux}
api=https://api.github.com/repos/$repo; upl=https://uploads.github.com/repos/$repo
H=(-H "Authorization: Bearer $GH_RELEASE_TOKEN" -H "Accept: application/vnd.github+json" -H "X-GitHub-Api-Version: 2022-11-28")
case "$mode" in
  daily) ch=${DAILY_TAG:-daily}; tag=$ch;;
  tag) tag=${GITHUB_REF_NAME:?}; ch=$tag;;
  *) echo "mode must be daily or tag" >&2; exit 2;;
esac
VERSION="$(sed -n '/^\[workspace.package\]/,/^\[/{s/^version *= *"\(.*\)"/\1/p}' "$HERE/../Cargo.toml" | head -1)"
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
pyj() { python3 -c "$@"; }

pubname() { # built file -> published name
  local b; b=$(basename "$1")
  case "$b" in
    horcrux-console-*-linux-x86_64.tar.gz) echo "horcrux-console-$ch-linux-x86_64.tar.gz";;
    horcrux-console-*-linux-aarch64.tar.gz) echo "horcrux-console-$ch-linux-aarch64.tar.gz";;
    horcrux-console_*_amd64.deb) echo "horcrux-console-$ch-amd64.deb";;
    horcrux-console_*_arm64.deb) echo "horcrux-console-$ch-arm64.deb";;
    horcrux-console-*.x86_64.rpm) echo "horcrux-console-$ch-x86_64.rpm";;
    horcrux-console-*.aarch64.rpm) echo "horcrux-console-$ch-aarch64.rpm";;
    horcrux-console-*-x64.msi) echo "horcrux-console-$ch-windows-x64.msi";;
    horcrux-console-*-macos.pkg) echo "horcrux-console-$ch-macos.pkg";;
    horcrux-console-*-macos.dmg) echo "horcrux-console-$ch-macos.dmg";;
    *) echo "unknown package file $b" >&2; return 1;;
  esac
}

rel_id() { curl -fsS "${H[@]}" "$api/releases/tags/$1" 2>/dev/null | pyj 'import json,sys
try: print(json.load(sys.stdin)["id"])
except Exception: pass' 2>/dev/null || true; }
tag_on_github() { curl -fsS "${H[@]}" "$api/git/ref/tags/$1" >/dev/null 2>&1; }
ensure_release() {
  local id; id=$(rel_id "$tag"); [ -n "$id" ] && { echo "$id"; return; }
  [ "$mode" = tag ] || { echo "no GitHub release $tag" >&2; return 1; }
  # the mirror is a push mirror: never create tags there, wait for Forgejo's tag to arrive
  if ! tag_on_github "$tag" && [ -n "${FORGEJO_TOKEN:-}" ] && [ -n "${GITHUB_SERVER_URL:-}" ]; then
    curl -fsS -X POST -H "Authorization: token $FORGEJO_TOKEN" "$GITHUB_SERVER_URL/api/v1/repos/$GITHUB_REPOSITORY/push_mirrors-sync" >/dev/null 2>&1 || true
  fi
  local i; for i in $(seq 1 30); do tag_on_github "$tag" && break; sleep 10; done
  tag_on_github "$tag" || { echo "tag $tag is not on the GitHub mirror" >&2; return 1; }
  local b; b=$(pyj 'import json,sys;print(json.dumps({"tag_name":sys.argv[1],"name":sys.argv[1],"body":"Release "+sys.argv[1]+". Downloads: https://horcrux.errant.solutions/#download - every file has an OpenPGP signature (.asc, key https://horcrux.errant.solutions/signing-key.asc).","prerelease":False,"make_latest":"false"}))' "$tag")
  curl -fsS "${H[@]}" -H 'Content-Type: application/json' -d "$b" "$api/releases" >/dev/null || true
  rel_id "$tag"
}
assets_json() { curl -fsS "${H[@]}" "$api/releases/$1/assets?per_page=100&page=$2"; }
all_assets() { # id -> JSON list of every asset (paged)
  local p=1 out="[]" page
  while :; do
    page=$(assets_json "$1" "$p"); [ "$(pyj 'import json,sys;print(len(json.load(sys.stdin)))' <<<"$page")" -gt 0 ] || break
    out=$(pyj 'import json,sys;a=json.loads(sys.argv[1]);b=json.loads(sys.argv[2]);print(json.dumps(a+b))' "$out" "$page"); p=$((p+1))
  done
  echo "$out"
}
del_asset() { # id name
  local a
  for a in $(all_assets "$1" | pyj 'import json,sys;print(" ".join(str(a["id"]) for a in json.load(sys.stdin) if a["name"]==sys.argv[1]))' "$2"); do
    curl -fsS -X DELETE "${H[@]}" "$api/releases/assets/$a"
  done
}
put_asset() { # id file name
  local ct=application/octet-stream
  case $3 in *.sha256|*.asc|SHA256SUMS*) ct=text/plain;; *.tar.gz) ct=application/gzip;; esac
  del_asset "$1" "$3"
  curl -fsS --retry 3 --retry-delay 10 --max-time 1800 "${H[@]}" -H "Content-Type: $ct" -X POST -T "$2" "$upl/releases/$1/assets?name=$3" >/dev/null
  echo "github: attached $3 ($(stat -c %s "$2") bytes)"
}

# stage under the published names, checksum, sign (nothing is uploaded unless everything is signed)
mkdir -p "$tmp/pub"; names=()
for f in "$@"; do
  n=$(pubname "$f"); cp "$f" "$tmp/pub/$n"; names+=("$n")
  ( cd "$tmp/pub" && sha256sum "$n" > "$n.sha256" )
  if [ "$mode" = daily ]; then
    case "$n" in horcrux-console-daily-linux-*.tar.gz)
      s=horcrux-console-${VERSION}_p${stamp}-linux-${n#horcrux-console-daily-linux-}
      cp "$f" "$tmp/pub/$s"; names+=("$s"); ( cd "$tmp/pub" && sha256sum "$s" > "$s.sha256" );;
    esac
  fi
done
signfiles=(); for n in "${names[@]}"; do signfiles+=("$tmp/pub/$n" "$tmp/pub/$n.sha256"); done
bash "$SIGN" "${signfiles[@]}" || { echo "::error::signing failed: nothing published"; exit 1; }

id=$(ensure_release) || exit 1
[ -n "$id" ] || { echo "no release id" >&2; exit 1; }
for n in "${names[@]}"; do
  put_asset "$id" "$tmp/pub/$n" "$n"
  put_asset "$id" "$tmp/pub/$n.asc" "$n.asc"
  put_asset "$id" "$tmp/pub/$n.sha256" "$n.sha256"
  put_asset "$id" "$tmp/pub/$n.sha256.asc" "$n.sha256.asc"
  echo "GITHUB DOWNLOAD https://github.com/$repo/releases/download/$tag/$n"
done
# daily: keep the newest 3 stamped tarballs per architecture (the Gentoo package keeps 3 versions)
if [ "$mode" = daily ]; then
  all_assets "$id" | pyj '
import json, re, sys
a = json.load(sys.stdin)
by = {}
for x in a:
    m = re.match(r"horcrux-console-(.+_p(\d{12}))-linux-(x86_64|aarch64)\.tar\.gz$", x["name"])
    if m:
        by.setdefault(m.group(3), []).append((m.group(2), m.group(1)))
for arch, v in by.items():
    for _, pv in sorted(v)[:-3]:
        base = "horcrux-console-%s-linux-%s.tar.gz" % (pv, arch)
        print(" ".join(base + s for s in ("", ".asc", ".sha256", ".sha256.asc")))
' | while read -r old; do for o in $old; do del_asset "$id" "$o" && echo "github: removed old $o"; done; done
fi
# SHA256SUMS over every console package on the release (from GitHub's own asset digests)
all_assets "$id" | CH="$ch" pyj '
import json, os, re, sys
ch = os.environ["CH"]
rows = []
for x in json.load(sys.stdin):
    n = x["name"]
    if re.match(r"horcrux-console-" + re.escape(ch) + r"-.*\.(tar\.gz|deb|rpm|msi|pkg|dmg)$", n) and (x.get("digest") or "").startswith("sha256:"):
        rows.append("%s  %s" % (x["digest"][7:], n))
print("\n".join(sorted(rows, key=lambda r: r.split()[1])))
' > "$tmp/SHA256SUMS-console-$ch"
[ -s "$tmp/SHA256SUMS-console-$ch" ] || { echo "::error::no console packages with digests on the release"; exit 1; }
# the digests GitHub reports must match what we uploaded
( cd "$tmp/pub" && grep -F -f <(printf '%s\n' "${names[@]}" | sed 's/^/  /;s/$//') "$tmp/SHA256SUMS-console-$ch" | sha256sum -c --quiet ) || { echo "::error::GitHub digests differ from the uploaded files"; exit 1; }
bash "$SIGN" "$tmp/SHA256SUMS-console-$ch"
put_asset "$id" "$tmp/SHA256SUMS-console-$ch" "SHA256SUMS-console-$ch"
put_asset "$id" "$tmp/SHA256SUMS-console-$ch.asc" "SHA256SUMS-console-$ch.asc"
cat "$tmp/SHA256SUMS-console-$ch"
