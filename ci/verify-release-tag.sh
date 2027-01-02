#!/usr/bin/env bash
# ci/verify-release-tag.sh: the "no unsigned stable release" check of release.yml (job Verify release tag).
# A pushed v* tag, or a dispatch with a tag input, must name an annotated tag signed by the release key. The key is read from
# origin/main (keys/release-signing.asc), not from the tagged commit, so a tag cannot vouch for its own key.
# A run that is neither (a dispatch on a branch) publishes nothing and is not checked. Exit 1 = no release (docs/RELEASE-KEY.md).
# Env: TAG (the tag), GITHUB_REF (refs/tags/... for a tag push), PUBKEY_REF (default origin/main), GITHUB_SHA (tag must point at it on a tag push).
set -eu
cd "$(dirname "$0")/.."
tag=${TAG:?verify-release-tag: TAG is not set}
case "${GITHUB_REF:-}" in
  refs/tags/*) commit=${GITHUB_SHA:-} ;;
  *) commit=""; case "$tag" in v*) ;; *) echo "not a tag push and no tag input: nothing to verify (this run publishes nothing)"; exit 0 ;; esac ;;
esac
ref=${PUBKEY_REF:-origin/main}
git fetch -q --no-tags origin "+refs/tags/$tag:refs/tags/$tag" 2>/dev/null || true   # a shallow checkout may hold a bare commit
git rev-parse -q --verify "refs/remotes/$ref" >/dev/null || git rev-parse -q --verify "$ref" >/dev/null || git fetch -q --no-tags origin main:refs/remotes/origin/main
python3 -I ci/verify-release-signatures.py --tag "$tag" --tag-only --pubkey-ref "$ref" ${commit:+--commit "$commit"} ||
  { echo "::error::tag $tag is not an annotated tag signed by the release key: nothing is built or published (docs/RELEASE-KEY.md)"; exit 1; }
