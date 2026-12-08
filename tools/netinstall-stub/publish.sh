#!/usr/bin/env bash
# publish.sh DIST: attach the boot payload to the rolling pre-release `netinstall-daily` of this repository (Forgejo).
#   Assets: horcrux-netinstall-boot-x86_64.tar, horcrux-netinstall-stub.img, horcrux-netinstall-SHA256SUMS (sha256 of both),
#   and a detached release-key signature (.asc, build/live-iso/common/sign-artifacts.sh) of each. Signed before the first upload:
#   no key / a bad signature = nothing uploaded. Consumers verify SHA256SUMS.asc against keys/release-signing.asc, then the sums.
# Env: FORGEJO_TOKEN, GITHUB_SERVER_URL, GITHUB_REPOSITORY, GITHUB_SHA, RELEASE_SIGNING_KEY. Releases are edited, never recreated.
set -euo pipefail
D=${1:?usage: publish.sh DIST}
: "${FORGEJO_TOKEN:?}" "${GITHUB_SERVER_URL:?}" "${GITHUB_REPOSITORY:?}"
REPO=$(cd "$(dirname "$0")/../.." && pwd)
TAG=${NETINSTALL_TAG:-netinstall-daily}
api="$GITHUB_SERVER_URL/api/v1/repos/$GITHUB_REPOSITORY"; auth=(-H "Authorization: token $FORGEJO_TOKEN")
sha=${GITHUB_SHA:-$(git -C "$REPO" rev-parse HEAD)}
P=$(mktemp -d); trap 'rm -rf "$P"' EXIT
cp "$D/horcrux-netinstall-boot-x86_64.tar" "$D/horcrux-netinstall-stub.img" "$P/"
(cd "$P" && sha256sum horcrux-netinstall-boot-x86_64.tar horcrux-netinstall-stub.img > horcrux-netinstall-SHA256SUMS)
bash "$REPO/build/live-iso/common/sign-artifacts.sh" "$P/horcrux-netinstall-SHA256SUMS" "$P/horcrux-netinstall-boot-x86_64.tar" "$P/horcrux-netinstall-stub.img"
rel_id() { curl -fsS "${auth[@]}" "$api/releases/tags/$1" 2>/dev/null | python3 -c 'import json,sys;print(json.load(sys.stdin)["id"])' 2>/dev/null || true; }
id=$(rel_id "$TAG")
if [ -z "$id" ]; then
  b=$(python3 -c 'import json,sys;print(json.dumps({"tag_name":sys.argv[1],"target_commitish":sys.argv[2],"name":"Horcrux netinstall boot payload + stub (rolling, pre-release)","body":"pending","prerelease":True}))' "$TAG" "$sha")
  curl -fsS "${auth[@]}" -H 'Content-Type: application/json' -d "$b" "$api/releases" >/dev/null
  id=$(rel_id "$TAG")
fi
[ -n "$id" ] || { echo "publish: cannot create release $TAG" >&2; exit 1; }
for f in "$P"/*; do
  name=$(basename "$f") ok=0
  for try in 1 2 3 4 5 6; do
    old=$(curl -fsS "${auth[@]}" "$api/releases/$id/assets?limit=100" | python3 -c 'import json,sys;print(" ".join(str(a["id"]) for a in json.load(sys.stdin) if a["name"]==sys.argv[1]))' "$name") || old=
    for a in $old; do curl -fsS -X DELETE "${auth[@]}" "$api/releases/$id/assets/$a" || true; done
    if curl -fsS --retry 3 "${auth[@]}" -F "attachment=@$f" "$api/releases/$id/assets?name=$name" >/dev/null; then ok=1; break; fi
    sleep $((try * 20))
  done
  [ "$ok" = 1 ] || { echo "publish: upload of $name failed" >&2; exit 1; }
  echo "attached $name"
done
body=$(python3 -c 'import json,sys;print(json.dumps({"body":"source "+sys.argv[1]+"\n\n"+open(sys.argv[2]).read()}))' "$sha" "$P/horcrux-netinstall-SHA256SUMS")
curl -fsS "${auth[@]}" -X PATCH -H 'Content-Type: application/json' -d "$body" "$api/releases/$id" >/dev/null
echo "published $TAG from $sha"
