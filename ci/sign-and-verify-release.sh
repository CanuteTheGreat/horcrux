#!/usr/bin/env bash
# ci/sign-and-verify-release.sh FILE...: the publish gate of release.yml. For each FILE it writes FILE.sha256, signs FILE and FILE.sha256
# with the release key (build/live-iso/common/sign-artifacts.sh, RELEASE_SIGNING_KEY) and verifies every signature, and the checksums,
# against keys/release-signing.asc of origin/main (ci/verify-release-signatures.py). Any failure = exit 1 and nothing is attached.
# Env: RELEASE_SIGNING_KEY (secret key), PUBKEY_REF (default origin/main), RELEASE_PUBKEY (passed to sign-artifacts.sh).
set -eu
cd "$(dirname "$0")/.."
[ $# -ge 1 ] || { echo "usage: sign-and-verify-release.sh FILE..." >&2; exit 2; }
ref=${PUBKEY_REF:-origin/main}
git rev-parse -q --verify "$ref" >/dev/null || git fetch -q --no-tags origin main:refs/remotes/origin/main
all=()
for f in "$@"; do
  [ -s "$f" ] || { echo "::error::$f is missing or empty: nothing is published"; exit 1; }
  ( cd "$(dirname "$f")" && sha256sum "$(basename "$f")" ) > "$f.sha256"
  all+=("$f" "$f.sha256")
done
bash build/live-iso/common/sign-artifacts.sh "${all[@]}"
python3 -I ci/verify-release-signatures.py --no-tag --pubkey-ref "$ref" --artifacts "${all[@]}"
