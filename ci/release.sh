#!/usr/bin/env bash
# Cut a Horcrux release: ci/release.sh X.Y.Z[-pre]
#
#   1. checks: on main, clean tree, up to date with origin/main, X.Y.Z is valid
#      semver and newer than the last v* tag, HEAD's ci.yml run is green
#   2. sets the workspace version in Cargo.toml (+ Cargo.lock), regenerates
#      CHANGELOG.md with ci/changelog.py --release, commits "release: vX.Y.Z"
#   3. creates the annotated tag vX.Y.Z SIGNED with the release key (git tag -s), then checks it with
#      ci/verify-release-signatures.py: release.yml refuses a tag that is not signed (docs/RELEASE-KEY.md).
#      RELEASE_SIGN=0 makes an unsigned tag for a local rehearsal only.
#
# Nothing is pushed: review, then `git push origin main vX.Y.Z`. (The weekly job ci/release-weekly.py calls this, then moves main to the next -dev version.) The tag push
# runs release.yml (binaries + UI + release notes from CHANGELOG.md) and the
# live-ISO workflows. What each kind of version means and the update/rollback
# policy: docs/UPDATE-POLICY.md.
#
# Env: SKIP_CI_CHECK=1 skips the green-CI check (offline use only).
set -euo pipefail

ver="${1:?usage: ci/release.sh X.Y.Z[-pre]}"
ver="${ver#v}"
tag="v$ver"
cd "$(git rev-parse --show-toplevel)"

[[ "$tag" =~ ^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[0-9A-Za-z.-]+)?$ ]] ||
    { echo "not a semver version: $ver" >&2; exit 2; }
[ "$(git branch --show-current)" = main ] || { echo "release from main only" >&2; exit 2; }
git diff --quiet && git diff --cached --quiet || { echo "working tree not clean" >&2; exit 2; }
git fetch -q --tags origin main
[ "$(git rev-parse HEAD)" = "$(git rev-parse origin/main)" ] ||
    { echo "HEAD is not origin/main: pull first" >&2; exit 2; }
git rev-parse -q --verify "refs/tags/$tag" >/dev/null && { echo "$tag already exists" >&2; exit 2; }

if [ "${SKIP_CI_CHECK:-0}" != 1 ]; then
    : "${FORGEJO_TOKEN:?set FORGEJO_TOKEN (read access) or SKIP_CI_CHECK=1}"
    sha="$(git rev-parse HEAD)"
    state="$(curl -fsS -H "Authorization: token $FORGEJO_TOKEN" \
        "https://git.canutethegreat.com/api/v1/repos/CanuteTheGreat/horcrux/actions/runs?head_sha=$sha" |
        python3 -c 'import json,sys
runs=[r for r in json.load(sys.stdin).get("workflow_runs",[]) if r.get("workflow_id")=="ci.yml" and r.get("status")!="cancelled"]
print(runs[0]["status"] if runs else "none")')"
    [ "$state" = success ] || { echo "ci.yml on $sha is '$state', not success: release a green commit" >&2; exit 3; }
fi

# ISO builds run once a day (live-iso-nightly.yml): a red nightly of any image blocks the release (override: SKIP_ISO_CHECK=1).
if [ "${SKIP_CI_CHECK:-0}" != 1 ] && [ "${SKIP_ISO_CHECK:-0}" != 1 ]; then
    GITHUB_REPOSITORY=CanuteTheGreat/horcrux bash ci/iso-nightly-gate.sh release --all >&2 ||
        { echo "the last nightly ISO build is red for an image: fix it (ci-red tracker) or SKIP_ISO_CHECK=1" >&2; exit 3; }
fi

# workspace version (the [workspace.package] block of the root Cargo.toml) and the Cargo.lock entries of the workspace crates (no cargo needed,
# so this also runs where nothing may compile); ci/relkit.py is shared with ci/release-weekly.py
python3 ci/relkit.py set-version "$ver"

python3 ci/changelog.py --release "$ver"
git add Cargo.toml Cargo.lock CHANGELOG.md horcrux-ios/Config/Version.xcconfig
git commit -q -m "release: $tag"
if [ "${RELEASE_SIGN:-1}" = 0 ]; then
    git tag -a -m "Horcrux $tag" "$tag"
    echo "WARNING: $tag is NOT signed: release.yml will refuse to publish it" >&2
else
    git tag -s -m "Horcrux $tag" "$tag"
    python3 -I ci/verify-release-signatures.py --tag "$tag" --tag-only ||
        { echo "the new tag does not verify against keys/release-signing.asc: is user.signingkey the release key? (git tag -d $tag to redo)" >&2; exit 1; }
fi
python3 ci/changelog.py --check
echo "release commit $(git rev-parse --short HEAD) tagged $tag."
echo "next: git push origin main $tag"
