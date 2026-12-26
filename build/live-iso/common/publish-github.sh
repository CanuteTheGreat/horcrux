#!/usr/bin/env bash
# publish-github.sh <mode> <project> <iso> <evidence.tgz> <status-json>      (ARCH env: x86_64 (default) | aarch64 | riscv64)
# Publish step run by ci-run.sh (the ONLY place the ISO is delivered; Forgejo only gets the status marker): puts the files on the public GitHub mirror
# (github.com/CanuteTheGreat/<project>) so the product site can redirect its stable download URLs there.
#   mode=daily  -> rolling PRE-release tag `daily` (stable asset names, replaced in place)
#   mode=stable -> release of the pushed tag (GITHUB_REF_NAME), a normal (non-pre) release
# Env: FORGEJO_TOKEN (optional, to trigger a mirror sync), GH_RELEASE_TOKEN (Forgejo repo secret; a GitHub token with `repo` scope), GITHUB_SHA, GITHUB_REF_NAME (stable),
#      GH_REPO (default CanuteTheGreat/<project>), DAILY_TAG (default daily; tests use a throw-away tag).
# SIGNED + SBOM (enterprise supply chain): every file uploaded here (ISO, .sha256, CycloneDX SBOM, test evidence) gets a detached
# OpenPGP signature <asset>.asc made with the release key (RELEASE_SIGNING_KEY, sign-artifacts.sh) and verified against the public
# key committed to the repo (keys/release-signing.asc) BEFORE the first upload. No key, a foreign key or a bad signature = exit 1
# with nothing uploaded. SBOM env: path of the CycloneDX JSON for this ISO (sbom.py), published as <image>.cdx.json (+ .asc).
# GitHub allows 2 GiB per release asset; a bigger ISO is refused here with a clear message (split it first).
set -euo pipefail
mode=$1; project=$2; iso=${3:-}; evidence=${4:-}; statusfile=${5:-}
: "${GH_RELEASE_TOKEN:?}"
repo=${GH_REPO:-CanuteTheGreat/$project}
api=https://api.github.com/repos/$repo
upl=https://uploads.github.com/repos/$repo
H=(-H "Authorization: Bearer $GH_RELEASE_TOKEN" -H "Accept: application/vnd.github+json" -H "X-GitHub-Api-Version: 2022-11-28")
sha=${GITHUB_SHA:-$(git rev-parse HEAD)}
ARCH=${ARCH:-x86_64}
VARIANT=${VARIANT:-}
. "$(dirname "$0")/image-name.sh"      # IMG=<DE|server>-<init> (scheme: common/image-name.sh)
VPFX="$IMG-"
DAILY_TAG=${DAILY_TAG:-daily}
LIMIT=2147483648
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
pyj() { python3 -c "$@"; }

rel_json() { curl -fsS "${H[@]}" "$api/releases/tags/$1" 2>/dev/null || true; }
rel_id() { rel_json "$1" | pyj 'import json,sys
try: print(json.load(sys.stdin)["id"])
except Exception: pass' 2>/dev/null || true; }
# GitHub is a Forgejo PUSH MIRROR (git push --mirror): never create tags/branches there, the mirror would prune them.
# Releases are only attached to tags that already arrived from Forgejo; if the tag is not there yet, ask Forgejo to
# sync the mirror (best effort, needs FORGEJO_TOKEN) and wait for it.
tag_on_github() { curl -fsS "${H[@]}" "$api/git/ref/tags/$1" >/dev/null 2>&1; }
wait_for_tag() {
  tag_on_github "$1" && return 0
  if [ -n "${FORGEJO_TOKEN:-}" ] && [ -n "${GITHUB_SERVER_URL:-}" ] && [ -n "${GITHUB_REPOSITORY:-}" ]; then
    curl -fsS -X POST -H "Authorization: token $FORGEJO_TOKEN" "$GITHUB_SERVER_URL/api/v1/repos/$GITHUB_REPOSITORY/push_mirrors-sync" >/dev/null 2>&1 \
      && echo "asked Forgejo to sync the GitHub mirror" || echo "could not trigger a mirror sync (token lacks rights?); waiting for the scheduled/on-commit sync"
  fi
  local i; for i in $(seq 1 30); do sleep 10; tag_on_github "$1" && return 0; done
  return 1
}
ensure_release() { # tag name prerelease body
  local id; id=$(rel_id "$1")
  if [ -z "$id" ]; then
    wait_for_tag "$1" || { echo "tag $1 is not on the GitHub mirror yet; not creating it from here" >&2; return 0; }
    local b; b=$(pyj 'import json,sys;print(json.dumps({"tag_name":sys.argv[1],"name":sys.argv[2],"body":sys.argv[4],"prerelease":sys.argv[3]=="true","make_latest":"false"}))' "$1" "$2" "$3" "$4")
    curl -fsS "${H[@]}" -H 'Content-Type: application/json' -d "$b" "$api/releases" >/dev/null || true
    id=$(rel_id "$1")
  fi
  echo "$id"
}
patch_body() { # id body prerelease
  local b; b=$(pyj 'import json,sys;print(json.dumps({"body":sys.argv[1],"prerelease":sys.argv[2]=="true"}))' "$2" "$3")
  curl -fsS "${H[@]}" -X PATCH -H 'Content-Type: application/json' -d "$b" "$api/releases/$1" >/dev/null
}
# ALL assets of a release as one JSON array: the daily release holds >100 assets (4 variants x 2 inits x 2 arches x 8 files + console/manager), and a single
# per_page=100 page hid the tail, so put_asset never saw the old same-named asset, did not delete it and GitHub answered 422 already_exists (run 10576, xfce-openrc).
assets_json() {
  local p=1 d n; d=$(mktemp -d "$tmp/assets.XXXXXX")
  while :; do
    curl -fsS "${H[@]}" "$api/releases/$1/assets?per_page=100&page=$p" > "$d/$p.json" || return 1
    n=$(pyj 'import json,sys;print(len(json.load(open(sys.argv[1]))))' "$d/$p.json") || return 1
    [ "$n" -ge 100 ] && [ "$p" -lt 20 ] || break
    p=$((p+1))
  done
  pyj 'import json,sys
r=[]
for f in sys.argv[1:]: r+=json.load(open(f))
print(json.dumps(r))' "$d"/*.json
  rm -rf "$d"
}
put_asset() { # id file name   (delete the same-named asset, then upload)
  local id=$1 f=$2 name=$3 size a
  size=$(stat -c %s "$f")
  if [ "$size" -ge "$LIMIT" ]; then echo "::error::$name is $size bytes, over GitHub's 2 GiB per-asset limit; not uploaded"; return 1; fi
  for a in $(assets_json "$id" | pyj 'import json,sys;print(" ".join(str(a["id"]) for a in json.load(sys.stdin) if a["name"]==sys.argv[1]))' "$name"); do
    curl -fsS -X DELETE "${H[@]}" "$api/releases/assets/$a"
  done
  local ct=application/octet-stream; case $name in *.sha256|*.asc) ct=text/plain;; *.tgz) ct=application/gzip;; *.json) ct=application/json;; esac
  curl -fsS --retry 3 --retry-delay 10 --max-time 3600 "${H[@]}" -H "Content-Type: $ct" -X POST -T "$f" "$upl/releases/$id/assets?name=$name" >/dev/null
  echo "github: attached $name ($((size>>20)) MiB) to release $id"
}

# stage <iso-asset-name> <evidence-asset-name>: copy every small file under its asset name into $tmp/pub, sign all of them and the
# ISO (in place, its .asc is copied as <iso-asset-name>.asc). Fails (nothing uploaded yet) when anything cannot be signed.
SIGN=$(dirname "$0")/sign-artifacts.sh
stage() {
  local isoname=$1 evname=$2 base=${1%.iso}
  mkdir -p "$tmp/pub"
  printf '%s  %s\n' "$(cut -d' ' -f1 "$iso.sha256")" "$isoname" > "$tmp/pub/$isoname.sha256"
  [ -n "${SBOM:-}" ] && [ -s "$SBOM" ] || { echo "::error::no SBOM for $isoname (SBOM env): not publishing"; return 1; }
  cp "$SBOM" "$tmp/pub/$base.cdx.json"
  [ -z "$evidence" ] || cp "$evidence" "$tmp/pub/$evname"
  bash "$SIGN" "$iso" "$tmp/pub/$isoname.sha256" "$tmp/pub/$base.cdx.json" ${evidence:+"$tmp/pub/$evname"} || { echo "::error::signing failed: not publishing $isoname"; return 1; }
  mv "$iso.asc" "$tmp/pub/$isoname.asc"
}
# upload_signed <release id> <iso-asset-name> <evidence-asset-name>: the ISO, then every staged file and its signature
upload_signed() {
  local id=$1 isoname=$2 evname=$3 base=${2%.iso} f a
  # The ISO is replaced first and its sidecars after: if the job dies between the two, the release would hold the NEW ISO with the OLD
  # .sha256/.asc (qa-manager 2026-12-22: openrc x86_64 ISO of 12-18 next to the 12-17 checksum + signature = every download fails verification).
  # So drop the old checksum + signatures BEFORE touching the ISO: an interrupted publish leaves them missing (loud), never mismatched.
  for f in "$isoname.sha256" "$isoname.sha256.asc" "$isoname.asc"; do
    for a in $(assets_json "$id" | pyj 'import json,sys;print(" ".join(str(a["id"]) for a in json.load(sys.stdin) if a["name"]==sys.argv[1]))' "$f"); do
      curl -fsS -X DELETE "${H[@]}" "$api/releases/assets/$a"
    done
  done
  put_asset "$id" "$iso" "$isoname"
  for f in "$isoname.asc" "$isoname.sha256" "$isoname.sha256.asc" "$base.cdx.json" "$base.cdx.json.asc" ${evidence:+"$evname" "$evname.asc"}; do
    put_asset "$id" "$tmp/pub/$f" "$f"
  done
}

case "$mode" in
daily)
  [ -s "$iso" ] || { echo "no ISO at $iso"; exit 1; }
  name=$project-${VPFX}daily-$ARCH.iso; evn=$project-${VPFX}daily-$ARCH-test-evidence.tgz
  stage "$name" "$evn" || exit 1
  id=$(ensure_release "$DAILY_TAG" "$project daily ISO (rolling, pre-release)" true "pending")
  [ -n "$id" ] || { echo "cannot create GitHub release $DAILY_TAG"; exit 1; }
  upload_signed "$id" "$name" "$evn"
  # the manager tarball app-emulation/horcrux-bin fetches on installed machines (HORCRUX_MANAGER_URL default); same asset name from every variant of one arch
  mgr=$(ls "$(dirname "$iso")"/mgr/horcrux-manager-*.tar.zst 2>/dev/null | head -1 || true)   # no match = ls exit 2 under pipefail: without || true a patronus daily died here, silently, after its last upload (run 865)
  if [ -n "$mgr" ] && [ "$project" = horcrux ]; then
    # signed like every other asset (the ebuild also pins its sha256 in the overlay Manifest); unsigned = not uploaded
    if bash "$SIGN" "$mgr"; then
      put_asset "$id" "$mgr" "horcrux-manager-daily-$ARCH.tar.zst" && put_asset "$id" "$mgr.asc" "horcrux-manager-daily-$ARCH.tar.zst.asc" || echo "::warning::manager tarball not uploaded"
    else echo "::warning::manager tarball could not be signed: not uploaded"; fi
  fi
  # assets of the older naming schemes: removed once the same image is up under its new name (the product-domain redirects keep the old URLs working)
  for old in "$project-${IMG_OLD_VPFX}daily-$ARCH.iso" "$project-${IMG_OLD_VPFX}daily-$ARCH.iso.sha256" "$project-${IMG_OLD_VPFX}daily-$ARCH-test-evidence.tgz"; do
    for a in $(assets_json "$id" | pyj 'import json,sys;print(" ".join(str(a["id"]) for a in json.load(sys.stdin) if a["name"]==sys.argv[1]))' "$old"); do curl -fsS -X DELETE "${H[@]}" "$api/releases/assets/$a" || true; done
  done
  body=$(assets_json "$id" | ARCH=$ARCH SUMMARY="$(pyj 'import json,sys;print(json.load(open(sys.argv[1])).get("summary",""))' "$statusfile" 2>/dev/null || true)" SHA=$sha PROJECT=$project python3 -c '
import json, os, re, sys, time
a = json.load(sys.stdin); p = os.environ["PROJECT"]
DE = {"server": "Server", "gnome-light": "GNOME (light)", "gnome": "GNOME", "xfce": "XFCE", "kde": "KDE"}
rows = []
for x in sorted(a, key=lambda x: x["name"]):
    n = x["name"]
    m = re.match(re.escape(p) + r"-((?:[a-z0-9]+-)*?[a-z0-9]+)-(openrc|systemd)-daily-(.+)\.iso$", n)
    if m:
        de = DE.get(m.group(1), m.group(1))
        rows.append("- **%s %s - %s**: `%s` (%d MiB, built %s UTC), SHA256 in `%s.sha256`, OpenPGP signature `%s.asc`, SBOM `%s.cdx.json`" % (de, m.group(2).replace("openrc", "OpenRC").replace("systemd", "systemd"), m.group(3), n, x["size"] >> 20, (x.get("updated_at") or x.get("created_at") or "?")[:16].replace("T", " "), n, n, n[:-4]))
print("Rolling **pre-release** build of the %s live/installer ISO from `main` (%s), updated %s UTC." % (p, os.environ["SHA"][:10], time.strftime("%F %T", time.gmtime())))
print("Rebuilt once a night (live-iso-nightly); the build time of each file is listed with it. Each architecture is replaced in place by its job, only after the QEMU boot + install + reboot + web-probe tests passed on that architecture.\n")
print("\n".join(rows)); print()
print("Last test result (%s): %s" % (os.environ["ARCH"], os.environ["SUMMARY"]))
print("\nVerify: `gpg --verify <file>.asc <file>` with the release key https://%s.errant.solutions/signing-key.asc (fingerprint on that page)." % p)
print("\nTest builds, not releases: use test hardware or a VM. Secure Boot must be OFF. Install guide: https://%s.errant.solutions/docs/iso-install/" % p)
')
  patch_body "$id" "$body" true
  echo "GITHUB DOWNLOAD https://github.com/$repo/releases/download/$DAILY_TAG/$name" ;;
stable)
  tag=${GITHUB_REF_NAME:?}
  [ -s "$iso" ] || { echo "no ISO at $iso"; exit 1; }
  stage "$project-$IMG-$tag-$ARCH.iso" "$project-$IMG-$tag-$ARCH-iso-test-evidence.tgz" || exit 1
  id=$(ensure_release "$tag" "$tag" false "Release $tag. Install guide: https://$project.errant.solutions/docs/iso-install/ - every file has an OpenPGP signature (.asc, key https://$project.errant.solutions/signing-key.asc) and the ISO a CycloneDX SBOM (.cdx.json).")
  [ -n "$id" ] || { echo "no GitHub release for $tag"; exit 1; }
  n=$project-$IMG-$tag-$ARCH.iso      # <product>-<DE|server>-<init>-<tag>-<arch>.iso
  upload_signed "$id" "$n" "$project-$IMG-$tag-$ARCH-iso-test-evidence.tgz"
  # the manager tarball of THIS release (docs/VERSIONING.md): app-emulation/horcrux-bin-X.Y.Z fetches it by its fixed, versioned name and pins its sha256,
  # so machines on the release channel get exactly the build the tag was cut from (same asset name from every variant of one arch)
  mgr=$(ls "$(dirname "$iso")"/mgr/horcrux-manager-*.tar.zst 2>/dev/null | head -1 || true)
  if [ -n "$mgr" ] && [ "$project" = horcrux ]; then
    if bash "$SIGN" "$mgr"; then
      put_asset "$id" "$mgr" "horcrux-manager-$tag-$ARCH.tar.zst" && put_asset "$id" "$mgr.asc" "horcrux-manager-$tag-$ARCH.tar.zst.asc" || echo "::warning::manager tarball not uploaded"
    else echo "::warning::manager tarball could not be signed: not uploaded"; fi
  fi
  echo "GITHUB DOWNLOAD https://github.com/$repo/releases/download/$tag/$n" ;;
*) echo "bad mode"; exit 2 ;;
esac
