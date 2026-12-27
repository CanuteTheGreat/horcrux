#!/usr/bin/env bash
# iso-nightly-gate.sh MODE [--all | variant-id...]     (--all = every .forgejo/workflows/live-iso-<id>.yml of the checkout; variant id = <DE|server>-<init>-<arch>, e.g. server-openrc-x86_64)
# Shared by the nightly ISO workflow (live-iso-nightly.yml) and the v* release ISO workflows. Reads the Forgejo API of $GITHUB_REPOSITORY.
#   gate     NO STACKING: when another ISO run (any live-iso-*.yml, incl. a manual dispatch or a release build, or an earlier nightly) is still
#            running/waiting, this nightly SKIPS ITSELF (go=no). Prints go=yes|no to $GITHUB_OUTPUT. A Forgejo API error never blocks the build (go=yes).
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
  out=${GITHUB_OUTPUT:-/dev/null}
  busy=$(python3 -I - "$api" "${GITHUB_RUN_NUMBER:-0}" "${H[@]:-}" <<'PY'
import json, sys, urllib.request
api, me = sys.argv[1], sys.argv[2]
hdr = {}
a = sys.argv[3:]
while len(a) >= 2 and a[0] == "-H":
    k, v = a[1].split(": ", 1); hdr[k] = v; a = a[2:]
found = []
for st in ("running", "waiting", "blocked"):
    try:
        req = urllib.request.Request(f"{api}/actions/runs?status={st}&limit=50", headers=hdr)
        rs = json.load(urllib.request.urlopen(req, timeout=30)).get("workflow_runs", [])
    except Exception as e:
        print("api-error", file=sys.stderr); print(f"API-ERROR {e}", file=sys.stderr); continue
    for r in rs:
        wf = r.get("workflow_id", "")
        if not wf.startswith("live-iso") or wf == "live-iso-fresh-install.yml":
            continue   # the daily fresh-install test builds nothing (it only installs the existing image)
        if r.get("html_url", "").rstrip("/").endswith(f"/runs/{me}"):
            continue   # this run
        if (r.get("title") or "").startswith("Live ISO reuse of run"):
            continue   # a reuse_run test/publish run builds nothing (live-iso-nightly.yml reuse_run input)
        found.append(f'{wf} run {r["html_url"].rsplit("/", 1)[-1]} ({st}, {r.get("event")}, {r.get("prettyref")})')
print("; ".join(found))
PY
)
  if [ -n "$busy" ]; then
    echo "::notice::another ISO run is still going, so this nightly skips itself (no stacking): $busy"
    { echo "go=no"; echo "reason=earlier ISO run still going"; } >> "$out"
    [ -n "${GITHUB_STEP_SUMMARY:-}" ] && printf '### Nightly ISO skipped (no stacking)\nEarlier ISO run(s) still going: %s\n' "$busy" >> "$GITHUB_STEP_SUMMARY"
  else
    echo "no other ISO run in flight: building"
    { echo "go=yes"; echo "reason=clear"; } >> "$out"
  fi
  exit 0 ;;
release|status)
  rc=0; bad=""
  if [ "${1:-}" = --all ]; then   # every image that has a per-variant workflow in this checkout
    set -- $(cd "$(dirname "$0")/.." && ls .forgejo/workflows/ | sed -n 's/^live-iso-\(.*-.*-.*\)\.yml$/\1/p')
  fi
  [ $# -gt 0 ] || { echo "give the variant ids (or --all)" >&2; exit 2; }
  for id in "$@"; do
    body=$(curl -fsS --max-time 30 "${H[@]}" "$api/releases/tags/daily-status-$id" 2>/dev/null) || body=""
    line=$(printf '%s' "$body" | python3 -I -c '
import json, re, sys
try:
    d = json.load(sys.stdin); b = json.loads(d.get("body") or "{}")
    ch = [l for l in (b.get("changes") or "").splitlines() if re.match(r"^[0-9a-f]{10} ", l)]
    print("%s|%s|%s|%s|%d" % (b.get("result", "?"), (b.get("sha") or "")[:10], (b.get("failed_step") or "")[:60], (b.get("time") or "")[:10], len(ch)))
except Exception:
    print("missing||||0")' 2>/dev/null)
    IFS='|' read -r res sha step day nch <<<"${line:-missing||||0}"
    # image date + what the image holds (Ron 2026-12-26): the image is only the installer and base system; the installation fetches the newest packages
    printf '%-34s %-8s image=%s sha=%s changes=%s installs=newest-packages %s\n' "$id" "$res" "${day:--}" "${sha:--}" "${nch:-0}" "${step:+failed_step=$step}"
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
