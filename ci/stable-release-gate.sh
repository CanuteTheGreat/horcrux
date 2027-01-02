#!/usr/bin/env bash
# ci/stable-release-gate.sh: run by the live-ISO workflows when the run is a pushed v* tag (mode=stable), BEFORE the build starts.
# A stable ISO is only built and published for a tag that is an annotated tag signed by the release key (keys/release-signing.asc on
# main); exit 1 = no stable release (docs/RELEASE-KEY.md). The files' own signatures are checked after signing by
# gentoo/live-iso/common/sign-artifacts.sh (every .asc verified against the committed key before anything is uploaded).
# Env: GITHUB_REF_NAME (the tag), GITHUB_SHA (the commit the tag must point at).
set -eu
cd "$(dirname "$0")/.."
tag=${GITHUB_REF_NAME:?stable gate: GITHUB_REF_NAME (the tag) is not set}
git fetch -q --no-tags origin "+refs/tags/$tag:refs/tags/$tag" 2>/dev/null || true   # a shallow tag checkout may hold a bare commit ref
git rev-parse -q --verify refs/remotes/origin/main >/dev/null || git fetch -q --no-tags origin main:refs/remotes/origin/main
python3 -I ci/verify-release-signatures.py --tag "$tag" --tag-only --pubkey-ref origin/main ${GITHUB_SHA:+--commit "$GITHUB_SHA"} ||
  { echo "::error::stable release gate: tag $tag is not signed by the release key: no stable ISO is built or published"; exit 1; }
