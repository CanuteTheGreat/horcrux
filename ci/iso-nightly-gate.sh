#!/usr/bin/env bash
# iso-nightly-gate.sh MODE [--all | variant-id...]     (--all = every .forgejo/workflows/live-iso-<id>.yml of the checkout; variant id = <DE|server>-<init>-<arch>, e.g. server-openrc-x86_64)
# Shared by the nightly ISO workflow (live-iso-nightly.yml) and the v* release ISO workflows. Reads the Forgejo API of $GITHUB_REPOSITORY.
#   gate     NO STACKING (details: ci/iso-queue.py): skips itself (go=no) when another ISO run is running or a NEWER queued nightly covers it;
#            prints go/reason/sel (the selected variants) to $GITHUB_OUTPUT. A Forgejo API error never blocks the build (go=yes).
#   release  RELEASE BLOCK: every listed variant's `daily-status-<id>` marker (written by ci-run.sh after every build, also failed ones) must say
#            result=pass, i.e. the last nightly/daily build of that image was green. Exit 1 otherwise. ISO_RELEASE_OVERRIDE=1 (workflow_dispatch
#            input allow_red_nightly=yes) lets a release through with a loud warning. Missing marker = block (never built = never tested).
#   status   print the table (same data as release) and exit 0.
# Ordinary merges never call this: ff-merge-when-green.sh / main-guard gate on ci.yml / rust-ci.yml only.
set -u
mode=${1:?gate|release|status}; shift
srv=${GITHUB_SERVER_URL:-https://git.canutethegreat.com}; repo=${GITHUB_REPOSITORY:?}
api=$srv/api/v1/repos/$repo
H=(); [ -n "${FORGEJO_TOKEN:-}" ] && H=(-H "Authorization: token $FORGEJO_TOKEN")
case $mode in
gate)
  # NO STACKING (iso-queue.py gate): go=no when another ISO run is RUNNING, or a newer queued nightly COVERS this one (same-or-more variants,
  # same-or-higher mode); an unknown variant name fails the run with the valid list. Prints go/reason/sel to $GITHUB_OUTPUT; a Forgejo API
  # error never blocks the build (the run is then go=yes).
  ISO_ONLY=${ISO_ONLY:-} ISO_VARIANT=${ISO_VARIANT:-} ISO_MODE=${ISO_MODE:-} \
    python3 -I "$(dirname "$0")/iso-queue.py" gate --out "${GITHUB_OUTPUT:-/dev/null}"
  exit $? ;;
release|status)
  rc=0; bad=""
  if [ "${1:-}" = --all ]; then   # every image that has a per-variant workflow in this checkout
    set -- $(cd "$(dirname "$0")/.." && ls .forgejo/workflows/ | sed -n 's/^live-iso-\(.*-.*-.*\)\.yml$/\1/p')
  fi
  [ $# -gt 0 ] || { echo "give the variant ids (or --all)" >&2; exit 2; }
  for id in "$@"; do
    body=$(curl -fsS --max-time 30 "${H[@]}" "$api/releases/tags/daily-status-$id" 2>/dev/null) || body=""
    line=$(printf '%s' "$body" | python3 -I -c '
import json, sys
try:
    d = json.load(sys.stdin); b = json.loads(d.get("body") or "{}")
    print("%s|%s|%s" % (b.get("result", "?"), (b.get("sha") or "")[:10], (b.get("failed_step") or "")[:60]))
except Exception:
    print("missing||")' 2>/dev/null)
    IFS='|' read -r res sha step <<<"${line:-missing||}"
    printf '%-34s %-8s sha=%s %s\n' "$id" "$res" "${sha:--}" "${step:+failed_step=$step}"
    [ "$res" = pass ] || { rc=1; bad="$bad $id"; }
  done
  [ "$mode" = status ] && exit 0
  if [ $rc != 0 ]; then
    if [ "${ISO_RELEASE_OVERRIDE:-}" = 1 ]; then echo "::warning::RELEASE OVERRIDE: last nightly ISO not green for:$bad (allow_red_nightly=yes); releasing anyway"; exit 0; fi
    echo "::error::release blocked: the last nightly/daily ISO build is not green for:$bad. Fix the red nightly (ci-red tracker) or dispatch with allow_red_nightly=yes."
    exit 1
  fi
  echo "all listed ISO images passed their last nightly: release allowed"; exit 0 ;;
*) echo "bad mode" >&2; exit 2 ;;
esac
