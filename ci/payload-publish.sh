#!/usr/bin/env bash
# The Horcrux manager as an ordinary, updatable Portage package, published on its own (Ron 2026-12-07: "all Gentoo based projects must update via
# normal emerge, never need a new image"; owner rule: software and kernel come as packages, images only for first installs, security fixes first).
# Same shape as Patronus' ci/payload-publish.sh; the workflow is .forgejo/workflows/payload-daily.yml. The ebuild is NOT written here: the one
# mechanism that cuts horcrux-bin versions is bump-horcrux-bin.yml (gentoo/app-emulation/horcrux-bin/bump-horcrux-bin.sh), which reads what this
# publishes and lets overlay-sync carry it to horcrux-overlay on GitHub.
#
#   payload-publish.sh gate                   choose the commit and print go=yes|no (also sha, stamp, base, pv, reason to $GITHUB_OUTPUT)
#   payload-publish.sh build <arch> <outdir>  build the manager with the image's own application stage (build/live-iso/project/Dockerfile.app: the
#                                             same binaries, same CPU baseline) for the chosen commit, write <outdir>/horcrux-manager-<arch>.tar.zst
#                                             (also <outdir>/horcrux-payload-src-<sha12>-<arch>.tar.zst: the workflow hands it over as an artifact)
#   payload-publish.sh publish <workdir>      take the two built tarballs from <workdir> (the downloaded artifacts), SIGN them, attach them under their final immutable names
#                                             horcrux-manager-<base>_pre<stamp>-<arch>.tar.zst (+ .asc) and horcrux-payload-<pv>.meta (+ .asc),
#                                             move the rolling horcrux-manager-daily-<arch> alias to the same bytes, drop the
#                                             payload assets of versions older than the newest KEEP
#   payload-publish.sh newest                 print the newest published version (pv, stamp) from the release assets and the overlay
#
# Earlier work is reused, a red check is remembered (2026-12-31, runs 73132 / 73371: the same commit and version were built twice, 1-3 h of x86 each):
#   * gate looks at the last 30 finished payload-daily runs (NOT the last 10: the 15-minute ticks that find nothing to do pushed a red run out of that
#     window, and the next tick built the same commit again). A run that holds a complete payload of this very commit (both architectures, the commit is read
#     from the file names inside the artifacts) is named in the output `payload_run`; the workflow then checks/publishes that payload instead of building.
#   * a version whose update check was red with the same test scripts (hash of ci/payload-check-paths.txt, the artifact `payload-verdict-failure-<pv>-<hash>-<init>`)
#     is not started again (go=no, the reason says so). Other scripts, force=yes or an explicit payload_run start it.
#   * the check, the fetch and the publish run the scripts of the workflow's own ref (newest main), only the product comes from the payload's commit.
#
# Rules this script enforces:
#   * the commit is a main commit whose ci.yml run on main is green (Forgejo API, anonymous read);
#   * the version says the date and time of that commit: <Cargo X.Y.Z>_pre<commit time UTC YYYYMMDDHHMM>;
#   * NEVER publish something older than what is out: the stamp must be strictly newer than the newest one in the release assets AND in the overlay;
#   * skips when nothing the package ships changed since the last published payload's source commit (PRODUCT_PATHS);
#   * runs when: forced (workflow_dispatch force=yes), a commit since the last payload carries the trailer `Security-Fix: yes` (at once), or the last
#     payload is at least MAX_AGE_H (20) hours old and something relevant changed (the daily).
# Env: GH_RELEASE_TOKEN (GitHub token, repo scope; publish uploads), RELEASE_SIGNING_KEY (OpenPGP release key, publish; the same secret
# the image release jobs use, checked against keys/release-signing.asc by build/live-iso/common/sign-artifacts.sh). Neither is ever printed.
set -euo pipefail
cd "$(dirname "$0")/.."
GH_REPO=${GH_REPO:-CanuteTheGreat/horcrux}
FORGEJO_REPO=${FORGEJO_REPO:-CanuteTheGreat/horcrux}
FORGEJO_URL=${FORGEJO_URL:-https://git.canutethegreat.com}
OVERLAY_URL=${OVERLAY_URL:-https://github.com/CanuteTheGreat/horcrux-overlay.git}
RELTAG=${RELTAG:-daily}
MAX_AGE_H=${MAX_AGE_H:-20}
KEEP=${KEEP:-5}
# what the horcrux-bin tarball is made of (one list, shared with ci/payload-alarm.py): a change outside it is not a reason to publish
mapfile -t PRODUCT_SPECS < <(grep -vE '^[[:space:]]*(#|$)' ci/payload-paths.txt)

api=https://api.github.com/repos/$GH_REPO
gh_init() {
  H=(-H "Authorization: Bearer $GH_RELEASE_TOKEN" -H "Accept: application/vnd.github+json" -H "X-GitHub-Api-Version: 2022-11-28")
  rid=$(curl -fsS --retry 3 "${H[@]}" "$api/releases/tags/$RELTAG" | python3 -I -c 'import json,sys;print(json.load(sys.stdin)["id"])')
}
gh_assets() { # all assets of the release (the daily release holds more than 100)
  local p=1 n
  while :; do
    curl -fsS --retry 3 "${H[@]}" "$api/releases/$rid/assets?per_page=100&page=$p" > "$tmpd/a$p.json"
    n=$(python3 -I -c 'import json,sys;print(len(json.load(open(sys.argv[1]))))' "$tmpd/a$p.json")
    [ "$n" -ge 100 ] && [ "$p" -lt 20 ] || break
    p=$((p+1))
  done
  python3 -I -c 'import glob,json,sys
r=[]
for f in sorted(glob.glob(sys.argv[1]+"/a*.json")): r+=json.load(open(f))
print(json.dumps(r))' "$tmpd"
  rm -f "$tmpd"/a*.json
}
gh_delete_named() { local id; for id in $(gh_assets | python3 -I -c 'import json,sys
for a in json.load(sys.stdin):
    if a["name"] in sys.argv[1:]: print(a["id"])' "$@"); do curl -fsS -X DELETE "${H[@]}" "$api/releases/assets/$id" || true; done; }
gh_upload() { # file name  (retries; removes a partial asset between attempts)
  local f=$1 n=$2 try ct=application/octet-stream
  case $n in *.asc|*.meta) ct=text/plain;; esac
  for try in 1 2 3 4 5 6; do
    gh_delete_named "$n"
    if curl -fsS --retry 3 "${H[@]}" -H "Content-Type: $ct" --data-binary "@$f" "https://uploads.github.com/repos/$GH_REPO/releases/$rid/assets?name=$n" >/dev/null; then return 0; fi
    echo "upload of $n failed (attempt $try/6)"; sleep $((try * 20))
  done
  return 1
}
anon_assets() { # the public release, no token (gate, newest)
  curl -fsS --retry 3 --max-time 60 -H 'Accept: application/vnd.github+json' "$api/releases/tags/$RELTAG" \
    | python3 -I -c 'import json,sys;print(json.dumps(json.load(sys.stdin)["assets"]))'
}
# newest published payload by version stamp: prints "<pv> <stamp>" (assets) - nothing when none
newest_asset_pv() {
  python3 -I -c 'import json,re,sys
best=None
for a in json.load(sys.stdin):
    m=re.fullmatch(r"horcrux-payload-(\d+\.\d+\.\d+_pre(\d{12}))\.meta", a["name"])
    if m and (best is None or m.group(2) > best[1]): best=(m.group(1), m.group(2))
if best: print(*best)'
}
# newest horcrux-bin in the overlay on GitHub (what an installed system can actually get): prints "<stamp> <version>" (12-digit stamp first)
newest_overlay() {
  local d=$tmpd/ov
  git init -q "$d" 2>/dev/null
  git -C "$d" fetch -q --depth 1 "$OVERLAY_URL" main 2>/dev/null || { echo "overlay unreachable" >&2; return 1; }
  git -C "$d" ls-tree -r --name-only FETCH_HEAD -- app-emulation/horcrux-bin/ \
    | sed -nE 's#.*/horcrux-bin-([0-9.]+_(pre|p)([0-9]{12}))(-r[0-9]+)?\.ebuild$#\3 \1#p' | sort | tail -1
}
newest_overlay_stamp() { local r; r=$(newest_overlay) || return 1; echo "${r%% *}"; }
newest_overlay_pv() { local r; r=$(newest_overlay) || return 1; echo "${r#* }"; }

tmpd=$(mktemp -d); trap 'rm -rf "$tmpd"' EXIT
out_kv() { echo "$1=$2"; [ -z "${GITHUB_OUTPUT:-}" ] || echo "$1=$2" >> "$GITHUB_OUTPUT"; }

# hash of the scripts the update check runs (ci/payload-check-paths.txt, in this checkout): "the same test scripts" = the same hash
tools_hash() {
  local p h=""
  while read -r p; do h+="$p $(git rev-parse "HEAD:$p" 2>/dev/null || echo missing)"$'\n'; done < <(grep -vE '^[[:space:]]*(#|$)' ci/payload-check-paths.txt)
  printf '%s' "$h" | sha256sum | cut -c1-12
}
# scan_payload_runs <sha> <pv> <tools> <dry>: looks at the last 30 finished payload-daily runs and sets
#   reuse   id of the newest run (a run of main unless dry) that holds both payload tarballs of <sha> (commit read from the names inside the zips)
#   red / redinit   a run whose update check of <pv> was red with the same <tools> hash (artifact payload-verdict-failure-<pv>-<tools>-<init>)
#   lf_tools   the scripts hash of the newest FAILED run's verdict (any version): when it differs from <tools> the scripts changed since, so the 6 h wait is pointless
scan_payload_runs() {
  local sha=$1 pv=$2 tools=$3 dry=$4 n=0 probes=0 id st ref arts line aid nm xid aaid
  reuse=""; red=""; redinit=""; lf_tools=""; local seen_fail=""
  local runs; runs=$(curl -fsS --retry 2 --max-time 60 "$FORGEJO_URL/api/v1/repos/$FORGEJO_REPO/actions/runs?workflow_id=payload-daily.yml&limit=50" 2>/dev/null) || return 0
  local list; list=$(printf '%s' "$runs" | python3 -I -c 'import json,sys
rs=[r for r in json.load(sys.stdin)["workflow_runs"] if r.get("status") in ("success","failure")]
rs.sort(key=lambda r:r["id"], reverse=True)
for r in rs: print(r["id"], r["status"], r.get("prettyref") or "-")' 2>/dev/null) || return 0
  while read -r id st ref; do
    [ -n "$id" ] || continue
    n=$((n+1)); [ "$n" -le 30 ] || break
    arts=$(curl -fsS --retry 2 --max-time 60 "$FORGEJO_URL/api/v1/repos/$FORGEJO_REPO/actions/runs/$id/artifacts" 2>/dev/null) || continue
    xid=""; aaid=""
    while read -r aid nm; do
      case $nm in
        payload-x86_64) xid=$aid;;
        payload-aarch64) aaid=$aid;;
        payload-verdict-failure-*)
          [ -z "$seen_fail" ] && [ "$st" = failure ] && { seen_fail=$id; lf_tools=$(sed -E 's/^payload-verdict-failure-[^-]+-([0-9a-f]+)-.*/\1/' <<<"$nm"); }
          case $nm in "payload-verdict-failure-$pv-$tools-"*) [ -n "$red" ] || { red=$id; redinit=${nm##*-}; };; esac;;
      esac
    done < <(printf '%s' "$arts" | python3 -I -c 'import json,sys
for a in json.load(sys.stdin):
    if not a.get("expired"): print(a["id"], a["name"])' 2>/dev/null)
    if [ -z "$reuse" ] && [ -n "$xid" ] && [ -n "$aaid" ] && { [ "$dry" = yes ] || [ "$ref" = main ]; } && [ "$probes" -lt 3 ]; then
      probes=$((probes+1))
      if payload_zip_has "$xid" "${sha:0:12}" x86_64 && payload_zip_has "$aaid" "${sha:0:12}" aarch64; then reuse=$id; fi
    fi
  done <<<"$list"
}
# payload_zip_has <artifact id> <sha12> <arch>: the artifact holds horcrux-payload-src-<sha12>-<arch>.tar.zst (the zips are a few MB: the gate can look inside)
payload_zip_has() {
  curl -fsS --retry 2 --max-time 300 -o "$tmpd/probe.zip" "$FORGEJO_URL/api/v1/repos/$FORGEJO_REPO/actions/artifacts/$1/zip" 2>/dev/null || return 1
  python3 -I -c 'import sys,zipfile
sys.exit(0 if any(n.rsplit("/",1)[-1]==sys.argv[2] for n in zipfile.ZipFile(sys.argv[1]).namelist()) else 1)' "$tmpd/probe.zip" "horcrux-payload-src-$2-$3.tar.zst" 2>/dev/null
  local rc=$?; rm -f "$tmpd/probe.zip"; return $rc
}

case "${1:-}" in
newest)
  pv=$(anon_assets | newest_asset_pv)
  echo "assets: ${pv:-none}; overlay stamp: $(newest_overlay_stamp || echo unknown)"
  ;;

gate)
  force=${PAYLOAD_FORCE:-no}
  # PAYLOAD_SHA_OVERRIDE (workflow_dispatch input `sha`, only together with dry=yes): build and CHECK this commit, publish nothing. It lets the exact tree
  # of a branch go through build + update check before it is on main.
  # Without dry=yes the sha must be a commit of main that has a green ci.yml push run (it can be an older one than the newest: a payload built from it
  # earlier, `payload_run`, is then published without building again)
  if [ -n "${PAYLOAD_SHA_OVERRIDE:-}" ] && [ "${PAYLOAD_DRY:-no}" != yes ]; then
    full=$(git rev-parse "${PAYLOAD_SHA_OVERRIDE}^{commit}" 2>/dev/null) || { out_kv go no; out_kv reason "unknown commit ${PAYLOAD_SHA_OVERRIDE}"; exit 0; }
    git merge-base --is-ancestor "$full" origin/main 2>/dev/null || { out_kv go no; out_kv reason "$full is not on main: a sha input without dry=yes must be a commit of main"; exit 0; }
    cir=$(curl -fsS --retry 3 --max-time 60 "$FORGEJO_URL/api/v1/repos/$FORGEJO_REPO/actions/runs?workflow_id=ci.yml&branch=main&status=success&limit=50" \
      | FULL=$full python3 -I -c 'import json,os,sys
for r in json.load(sys.stdin)["workflow_runs"]:
    if r.get("prettyref")=="main" and r.get("event")=="push" and r["commit_sha"]==os.environ["FULL"]: print(r["id"]); break') || cir=""
    [ -n "$cir" ] || { out_kv go no; out_kv reason "no green ci.yml push run on main for $full"; exit 0; }
  fi
  # 1. the newest main commit whose ci.yml run on main is green
  if [ -n "${PAYLOAD_SHA_OVERRIDE:-}" ]; then ci="$(git rev-parse "${PAYLOAD_SHA_OVERRIDE}^{commit}") ${cir:-dry}"; else
  ci=$(curl -fsS --retry 3 --max-time 60 "$FORGEJO_URL/api/v1/repos/$FORGEJO_REPO/actions/runs?workflow_id=ci.yml&branch=main&status=success&limit=30" \
    | python3 -I -c 'import json,sys
rs=[r for r in json.load(sys.stdin)["workflow_runs"] if r.get("prettyref")=="main" and r.get("event")=="push"]
rs.sort(key=lambda r:r["id"], reverse=True)
print(rs[0]["commit_sha"], rs[0]["id"]) if rs else print("")') || { out_kv go no; out_kv reason "the Forgejo API did not answer"; exit 0; }
  fi
  [ -n "$ci" ] || { out_kv go no; out_kv reason "no green ci.yml run on main"; exit 0; }
  set -- $ci; sha=$1; cirun=$2
  git cat-file -e "$sha^{commit}" 2>/dev/null || git fetch -q origin "$sha" 2>/dev/null || { out_kv go no; out_kv reason "commit $sha is not in this checkout"; exit 0; }
  if [ -z "${PAYLOAD_SHA_OVERRIDE:-}" ]; then
    git merge-base --is-ancestor "$sha" origin/main 2>/dev/null || git merge-base --is-ancestor "$sha" HEAD || { out_kv go no; out_kv reason "$sha is not on main"; exit 0; }
  fi
  # the chosen commit must carry everything this run needs (the jobs check it out and run its scripts): a green main commit from before the payload
  # landed has none of it, so the run is "not due yet" and waits for a green main that has it
  # (only what the BUILD needs from the payload's commit: the check, fetch and publish run the scripts of the workflow's own ref, so the commit need not carry
  #  tools/vmtest or the workflow; 2026-12-31 the check of 73132 could not be repeated with a fixed test because the jobs ran the test of the payload's commit)
  for need in ci/payload-publish.sh build/live-iso/project/Dockerfile.app ci/job-stall-guard.sh ci/apt-install.sh; do
    git cat-file -e "$sha:$need" 2>/dev/null || { out_kv go no; out_kv reason "not due yet: the newest green main commit ${sha:0:10} has no $need (the build needs it); waiting for a green main that has it"; exit 0; }
  done
  epoch=$(git log -1 --format=%ct "$sha"); stamp=$(date -u -d "@$epoch" +%Y%m%d%H%M)
  # the version rules live in ci/relkit.py only (no script cuts a version out of Cargo.toml itself)
  rk=$(cd "$(dirname "$0")" && pwd)/relkit.py; mkdir -p "$tmpd/cv"; git show "$sha:Cargo.toml" > "$tmpd/cv/Cargo.toml" 2>/dev/null || true
  base=$(cd "$tmpd/cv" && python3 -I "$rk" base 2>/dev/null) || base=""
  [ -n "$base" ] || { out_kv go no; out_kv reason "no workspace version at $sha"; exit 0; }
  pv=$(python3 -I "$rk" daily-pv "$stamp" "$base")
  # 2. what is out: release assets and overlay; refuse anything not strictly newer than both
  assets=$(anon_assets) || { out_kv go no; out_kv reason "the GitHub release did not answer"; exit 0; }
  set -- $(printf '%s' "$assets" | newest_asset_pv); lastpv=${1:-}; laststamp=${2:-000000000000}
  ovstamp=$(newest_overlay_stamp) || { out_kv go no; out_kv reason "the overlay did not answer"; exit 0; }
  newest=$laststamp; [ "${ovstamp:-0}" \> "$newest" ] && newest=$ovstamp
  last=""; lastepoch=0
  if [ -n "$lastpv" ]; then
    # -L: a release asset is a redirect. Without it the answer was empty with exit 0, the gate said "first payload" every time and every green main
    # was built and published (three versions on 2027-01-01). A version whose meta cannot be read is never "the first one": try again at the next tick.
    # download-allow: our own release note of the last payload; only its commit id and date are read, nothing of it is run or shipped
    curl -fsSL --retry 3 --max-time 60 "https://github.com/$GH_REPO/releases/download/$RELTAG/horcrux-payload-$lastpv.meta" -o "$tmpd/meta" || : > "$tmpd/meta"
    last=$(sed -n 's/^commit=//p' "$tmpd/meta"); lastepoch=$(sed -n 's/^published=//p' "$tmpd/meta")
    if [ -z "$last" ] || [ -z "$lastepoch" ]; then
      if [ "${PAYLOAD_FORCE:-no}" != yes ] && [ "${PAYLOAD_DRY:-no}" != yes ]; then
        out_kv go no; out_kv reason "the meta of the last payload $lastpv cannot be read (no commit or date in it): trying again at the next tick"; exit 0
      fi
    fi
  fi
  out_kv old_pv "$(newest_overlay_pv)"
  out_kv sha "$sha"; out_kv stamp "$stamp"; out_kv base "$base"; out_kv pv "$pv"; out_kv ci_run "$cirun"
  if [ "${PAYLOAD_DRY:-no}" != yes ] && { [ "$stamp" \< "$newest" ] || [ "$stamp" = "$newest" ]; }; then
    out_kv go no; out_kv reason "commit $sha ($pv) is not newer than what is out (assets $laststamp, overlay ${ovstamp:-none}): never publish older"; exit 0
  fi
  go=yes; why="first payload"
  if [ -n "$last" ] && git cat-file -e "$last^{commit}" 2>/dev/null; then
    if git diff --quiet "$last" "$sha" -- "${PRODUCT_SPECS[@]}"; then
      go=no; why="nothing the package ships changed since the last payload ($lastpv, source ${last:0:10})"
    else
      sec=$(git log --format=%B "$last..$sha" | grep -ciE '^Security-Fix:[[:space:]]*yes[[:space:]]*$' || true)
      age=$(( ($(date -u +%s) - ${lastepoch:-0}) / 3600 ))
      if [ "${sec:-0}" -gt 0 ]; then why="a commit since $lastpv is marked Security-Fix: yes"
      elif [ "$age" -ge "$MAX_AGE_H" ]; then why="relevant changes and the last payload is $age h old"
      else go=no; why="relevant changes, but the last payload is only $age h old (daily after ${MAX_AGE_H} h; a Security-Fix: yes commit goes at once)"; fi
    fi
  fi
  # Earlier work: a complete payload of this commit (reused, not built again) and a red check of this version with the same test scripts (not repeated)
  tools=$(tools_hash); out_kv tools "$tools"
  reuse=""; red=""; redinit=""; lf_tools=""
  if [ "$go" = yes ] || [ "$force" = yes ] || [ "${PAYLOAD_DRY:-no}" = yes ]; then scan_payload_runs "$sha" "$pv" "$tools" "${PAYLOAD_DRY:-no}"; fi
  if [ "$go" = yes ] && [ "$force" != yes ] && [ "${PAYLOAD_DRY:-no}" != yes ] && [ -z "${PAYLOAD_RUN_INPUT:-}" ] && [ -n "$red" ]; then
    go=no; why="the update check of $pv was red with the same test scripts (hash $tools, run $red, $redinit): not run again; change tools/vmtest or ci/payload-publish.sh, or dispatch with force=yes"
  fi
  # A red payload run (build or update check) is not retried every 15 minutes: a scheduled tick waits RETRY_H hours after the last failed run on main
  # (a Security-Fix: yes commit, a forced or a dry run goes at once; so does a run after the update check's scripts changed, 2026-12-31). The red run itself is
  # what the CI red tracker hands to an agent. The window is the last 50 runs: with 10 the 15-minute ticks pushed a red run out after 2.5 h
  # (73132 red 18:36, 73371 built the same commit again at 18:52).
  if [ "$go" = yes ] && [ "$force" != yes ] && [ "${PAYLOAD_DRY:-no}" != yes ] && [ "${sec:-0}" -le 0 ] && { [ -z "$lf_tools" ] || [ "$lf_tools" = "$tools" ]; }; then
    bo=$(curl -fsS --retry 2 --max-time 60 "$FORGEJO_URL/api/v1/repos/$FORGEJO_REPO/actions/runs?workflow_id=payload-daily.yml&branch=main&limit=50" 2>/dev/null \
      | RETRY_H="${RETRY_H:-6}" python3 -I -c 'import json,os,sys,datetime
try:
    rs=[r for r in json.load(sys.stdin)["workflow_runs"] if r.get("prettyref")=="main" and r.get("status")=="failure" and r.get("stopped")]
except Exception:
    rs=[]
rs.sort(key=lambda r:r["id"], reverse=True)
if rs:
    t=datetime.datetime.fromisoformat(rs[0]["stopped"]).timestamp(); h=(datetime.datetime.now().timestamp()-t)/3600
    if h < float(os.environ["RETRY_H"]): print("%d %.1f" % (rs[0]["id"], h))') || bo=""
    if [ -n "$bo" ]; then set -- $bo; go=no; why="the payload run $1 failed $2 h ago: next try after ${RETRY_H:-6} h (dispatch with force=yes to retry now)"; fi
  fi
  if [ "$force" = yes ] && [ "$go" = no ]; then go=yes; why="forced"; fi
  if [ "${PAYLOAD_DRY:-no}" = yes ]; then go=yes; why="dry run: built and checked, nothing is published"; fi
  # the payload to check/publish without building: the one named by hand (workflow_dispatch payload_run), else an earlier run that holds this commit's
  pr=""
  if [ "$go" = yes ]; then
    pr=${PAYLOAD_RUN_INPUT:-}
    if [ -z "$pr" ] && [ -n "$reuse" ]; then pr=$reuse; why="$why; reusing the payload built by run $reuse (no new build)"; fi
  fi
  echo "last payload ${lastpv:-none} (source ${last:-none}); candidate $pv from ${sha:0:10} (ci run $cirun): go=$go ($why)"
  out_kv go "$go"; out_kv reason "$why"; out_kv payload_run "$pr"
  ;;

fetch)
  # fetch <arch> <dir> <run>: the payload artifact of an earlier payload-daily run (Forgejo artifacts are readable anonymously); it must be built from the
  # commit the gate chose (the commit id is in the file name), so an old run can never publish another commit's bytes
  arch=${2:?arch}; dir=${3:?dir}; run=${4:?run}; sha=${PAYLOAD_SHA:?PAYLOAD_SHA}
  mkdir -p "$dir"
  if [ "${PAYLOAD_REQUIRE_MAIN:-no}" = yes ]; then   # a payload that is published must come from a run of this workflow on main
    curl -fsS --retry 3 --max-time 60 "$FORGEJO_URL/api/v1/repos/$FORGEJO_REPO/actions/runs/$run" | python3 -I -c 'import json,sys
r=json.load(sys.stdin); sys.exit(0 if r.get("prettyref")=="main" and r.get("workflow_id")=="payload-daily.yml" else 1)' \
      || { echo "run $run is not a run of payload-daily.yml on main: its payload is not published"; exit 1; }
  fi
  id=$(curl -fsS --retry 3 --max-time 60 "$FORGEJO_URL/api/v1/repos/$FORGEJO_REPO/actions/runs/$run/artifacts" | python3 -I -c 'import json,sys
for a in json.load(sys.stdin):
    if a["name"]=="payload-'"$arch"'" and not a.get("expired"): print(a["id"]); break') || id=""
  [ -n "$id" ] || { echo "run $run has no unexpired payload-$arch artifact"; exit 1; }
  curl -fsS --retry 3 --max-time 900 -o "$dir/a.zip" "$FORGEJO_URL/api/v1/repos/$FORGEJO_REPO/actions/artifacts/$id/zip"
  python3 -I -c 'import sys,zipfile
z=zipfile.ZipFile(sys.argv[1]); [z.extract(n,sys.argv[2]) for n in z.namelist()]' "$dir/a.zip" "$dir"; rm -f "$dir/a.zip"
  ls "$dir"/horcrux-payload-src-"${sha:0:12}"-"$arch".tar.zst >/dev/null 2>&1 || { echo "run $run built another commit than ${sha:0:12}: $(ls "$dir")"; exit 1; }
  echo "payload $arch from run $run, commit ${sha:0:12}"
  ;;

build)
  arch=${2:?x86_64|aarch64}; outdir=${3:?outdir}; sha=${PAYLOAD_SHA:?PAYLOAD_SHA, the commit the gate chose}
  case "$arch:$(uname -m)" in x86_64:x86_64|aarch64:aarch64|aarch64:arm64) ;; *) echo "build $arch on a $(uname -m) host: the payload is built natively" >&2; exit 2 ;; esac
  [ "$(git rev-parse HEAD)" = "$(git rev-parse "$sha^{commit}")" ] || { echo "the checkout is not the gate's commit $sha"; exit 1; }
  mkdir -p "$outdir"; stage=$(mktemp -d "$outdir/stage.XXXXXX")
  epoch=$(git log -1 --format=%ct HEAD)
  # Same application stage as the images (Dockerfile.app): portable CPU baseline, check-cpu-baseline.py, `horcrux-api incus list` smoke, build-info.
  # BuildKit cache mounts (/cache/target, cargo registry) keep what an earlier payload build compiled on this runner. The shared build cache
  # (rw-build-cache) is NOT used here: it only serves third-party crates and keys them by distro (ubuntu for CI, debian for this build).
  DOCKER_BUILDKIT=1 docker build -f build/live-iso/project/Dockerfile.app --build-arg JOBS="${JOBS:-4}" \
    --build-arg HORCRUX_BUILD_COMMIT="$sha" --build-arg HORCRUX_BUILD_EPOCH="$epoch" --build-arg HORCRUX_BUILD_CHANNEL=daily \
    --output "type=local,dest=$stage" . > "$outdir/app-build-$arch.log" 2>&1 || { tail -40 "$outdir/app-build-$arch.log"; echo "application build failed"; exit 1; }
  t=$stage/out/usr/share/horcrux/prebuilt/horcrux-manager-$(uname -m | sed 's/arm64/aarch64/').tar.zst
  [ -s "$t" ] || { echo "no manager tarball in the build output"; ls -R "$stage" | head; exit 1; }
  list=$(zstd -dc "$t" | tar -t)
  for need in usr/bin/horcrux usr/bin/horcrux-api usr/bin/horcrux-relay usr/bin/horcrux-helperd usr/share/horcrux/ui/index.html usr/share/horcrux/build-info; do
    grep -qx "$need" <<<"$list" || { echo "the tarball lacks $need"; exit 1; }
  done
  bi=$(zstd -dc "$t" | tar -xO usr/share/horcrux/build-info)
  grep -qx "COMMIT=$sha" <<<"$bi" || { echo "build-info does not name commit $sha"; exit 1; }
  n=horcrux-payload-src-$(git rev-parse --short=12 HEAD)-$arch.tar.zst
  cp "$t" "$outdir/$n"; rm -rf "$stage"
  ls -l "$outdir/$n"
  ;;

publish)
  # PAYLOAD_REHEARSE=yes: everything up to and including the checks and the planning runs for real against the real artifacts and the public GitHub API
  # (anonymous reads); nothing is signed, uploaded, deleted or dispatched, the operations are printed as "DRY:".
  rehearse=${PAYLOAD_REHEARSE:-no}
  [ "${PAYLOAD_DRY:-no}" != yes ] || { echo "dry run: refusing to publish"; exit 1; }
  dir=${2:?workdir}; sha=${PAYLOAD_SHA:?PAYLOAD_SHA}; pv=${PAYLOAD_PV:?PAYLOAD_PV}; stamp=${PAYLOAD_STAMP:?PAYLOAD_STAMP}
  # the signing key and the release token are only ever used by a run of main (a branch's run, a rehearsal and a dry run never publish)
  if [ "$rehearse" != yes ]; then
    [ "${GITHUB_REF:-}" = refs/heads/main ] || { echo "refusing: publishing is only done by a run of refs/heads/main (this is ${GITHUB_REF:-unknown})"; exit 1; }
    : "${GH_RELEASE_TOKEN:?}" "${RELEASE_SIGNING_KEY:?no RELEASE_SIGNING_KEY: unsigned artifacts are never published}"
  fi
  # The checkout is the script's own ref (main now), NOT necessarily the packaged commit: every name comes from $sha. The packaged commit is proven
  # by (1) build-info inside each tarball (COMMIT=$sha, below), (2) $sha is an ancestor of origin/main, (3) a green ci.yml push run of main for it,
  # (4) the artifact comes from a run of this workflow on main (fetch, PAYLOAD_REQUIRE_MAIN).
  case $sha in [0-9a-f]*) [ ${#sha} -eq 40 ] || { echo "PAYLOAD_SHA must be the full commit id"; exit 1; };; *) echo "bad PAYLOAD_SHA"; exit 1;; esac
  git cat-file -e "$sha^{commit}" 2>/dev/null || git fetch -q --no-tags origin "$sha" 2>/dev/null || { echo "commit $sha is not available in this checkout (fetch-depth 0?)"; exit 1; }
  git fetch -q --no-tags origin main 2>/dev/null || true
  git merge-base --is-ancestor "$sha" origin/main 2>/dev/null || { echo "$sha is not an ancestor of origin/main: not publishing"; exit 1; }
  curl -fsS --retry 3 --max-time 60 "$FORGEJO_URL/api/v1/repos/$FORGEJO_REPO/actions/runs?workflow_id=ci.yml&branch=main&status=success&limit=50" \
    | FULL=$sha python3 -I -c 'import json,os,sys
sys.exit(0 if any(r.get("prettyref")=="main" and r.get("event")=="push" and r["commit_sha"]==os.environ["FULL"] for r in json.load(sys.stdin)["workflow_runs"]) else 1)' \
    || { echo "no green ci.yml push run of main for $sha: not publishing"; exit 1; }
  s12=${sha:0:12}
  if [ "$rehearse" = yes ]; then
    rid=$(curl -fsS --retry 3 "$api/releases/tags/$RELTAG" | python3 -I -c 'import json,sys;print(json.load(sys.stdin)["id"])'); H=()
  else
    gh_init
  fi
  # never older than what is out, checked again right before the first upload (the gate ran hours ago)
  set -- $(anon_assets | newest_asset_pv); laststamp=${2:-000000000000}
  ovstamp=$(newest_overlay_stamp) || { echo "the overlay did not answer: not publishing"; exit 1; }
  for s in "$laststamp" "${ovstamp:-0}"; do
    [ "$stamp" \> "$s" ] || { echo "$pv is not newer than what is out (stamp $s): not publishing"; exit 1; }
  done
  mkdir -p "$dir"
  : > "$tmpd/sums"
  for arch in x86_64 aarch64; do
    staged=horcrux-payload-src-$s12-$arch.tar.zst; f=$dir/$staged
    [ -s "$f" ] || { echo "no built payload $f (did the $arch build job's artifact arrive?)"; exit 1; }
    lst=$(zstd -dc "$f" | tar -t)   # (a list in a variable: `| grep -q` ends the pipe early and pipefail then calls it a failure)
    grep -qx usr/bin/horcrux-helperd <<<"$lst" || { echo "$staged is not a manager tarball"; exit 1; }
    for need in usr/bin/horcrux usr/bin/horcrux-api usr/bin/horcrux-relay usr/share/horcrux/ui/index.html usr/share/horcrux/build-info; do
      grep -qx "$need" <<<"$lst" || { echo "$staged lacks $need"; exit 1; }
    done
    bi=$(zstd -dc "$f" | tar -xO usr/share/horcrux/build-info)
    grep -qx "COMMIT=$sha" <<<"$bi" || { echo "$staged: build-info does not name commit $sha"; exit 1; }
    final=$dir/horcrux-manager-$pv-$arch.tar.zst
    cp "$f" "$final"
    echo "$(sha256sum "$final" | cut -d' ' -f1) $arch" >> "$tmpd/sums"
  done
  published=$(date -u +%s)
  { echo "version=$pv"; echo "commit=$sha"; echo "stamp=$stamp"; echo "published=$published"
    while read -r h a; do echo "sha256_$a=$h"; done < "$tmpd/sums"; } > "$dir/horcrux-payload-$pv.meta"
  # every operation that changes something goes through act(): a rehearsal prints it instead
  act() { if [ "$rehearse" = yes ]; then echo "DRY: $*"; else "$@"; fi; }
  # sign everything BEFORE the first upload; nothing unsigned goes out (sign-artifacts.sh exits 1 and leaves no .asc otherwise)
  [ -f build/live-iso/common/sign-artifacts.sh ] || { echo "no build/live-iso/common/sign-artifacts.sh"; exit 1; }
  if [ "$rehearse" = yes ]; then
    bash -n build/live-iso/common/sign-artifacts.sh && echo "DRY: sign horcrux-manager-$pv-{x86_64,aarch64}.tar.zst and horcrux-payload-$pv.meta (sign-artifacts.sh parses)"
  else
    bash build/live-iso/common/sign-artifacts.sh "$dir"/horcrux-manager-"$pv"-x86_64.tar.zst "$dir"/horcrux-manager-"$pv"-aarch64.tar.zst "$dir/horcrux-payload-$pv.meta" \
      || { echo "signing failed: nothing is published"; exit 1; }
  fi
  for arch in x86_64 aarch64; do
    for ext in tar.zst tar.zst.asc; do act gh_upload "$dir/horcrux-manager-$pv-$arch.$ext" "horcrux-manager-$pv-$arch.$ext" || { echo "upload failed"; exit 1; }; done
    # prove the published bytes are the ones that were signed and measured (what Portage and curl will fetch)
    if [ "$rehearse" != yes ]; then
      want=$(sha256sum "$dir/horcrux-manager-$pv-$arch.tar.zst" | cut -d' ' -f1)
      got=$(curl -fsSL --retry 5 "https://github.com/$GH_REPO/releases/download/$RELTAG/horcrux-manager-$pv-$arch.tar.zst" | sha256sum | cut -d' ' -f1)
      [ "$got" = "$want" ] || { echo "downloaded horcrux-manager-$pv-$arch differs from the uploaded file"; exit 1; }
    else
      echo "DRY: download https://github.com/$GH_REPO/releases/download/$RELTAG/horcrux-manager-$pv-$arch.tar.zst and compare sha256 $(sha256sum "$dir/horcrux-manager-$pv-$arch.tar.zst" | cut -c1-16)..."
    fi
  done
  # the meta goes LAST: bump-horcrux-bin and the gate treat a version as published only when its meta exists, so a half upload is invisible
  for ext in meta meta.asc; do act gh_upload "$dir/horcrux-payload-$pv.$ext" "horcrux-payload-$pv.$ext" || { echo "upload failed"; exit 1; }; done
  # the rolling asset the older ebuilds (and the 0.1.0 template) fetch follows the newest payload; images no longer touch it
  for arch in x86_64 aarch64; do
    for ext in tar.zst tar.zst.asc; do act gh_upload "$dir/horcrux-manager-$pv-$arch.$ext" "horcrux-manager-daily-$arch.$ext" || echo "::warning::rolling alias horcrux-manager-daily-$arch.$ext not moved"; done
  done
  if [ "$rehearse" = yes ]; then echo "rehearsal done: $pv from $sha would be published"; else echo "published $pv from $sha"; fi
  # payload assets of versions older than the newest KEEP (the new stamp counts even when the listing does not show it yet: a rehearsal)
  if [ "$rehearse" = yes ]; then listing=$(anon_assets); else listing=$(gh_assets); fi
  python3 -I -c 'import json,re,sys
keep = int(sys.argv[1]); new = sys.argv[2]; a = json.loads(sys.stdin.read())
stamps = {re.search(r"_pre(\d{12})", x["name"]).group(1) for x in a if re.fullmatch(r"horcrux-payload-\d+\.\d+\.\d+_pre\d{12}\.meta", x["name"])} | {new}
live = set(sorted(stamps, reverse=True)[:keep])
for x in a:
    n = x["name"]
    m = re.match(r"horcrux-(?:manager|payload)-\d+\.\d+\.\d+_pre(\d{12})[-.]", n)
    if m and m.group(1) not in live: print(x["id"], n)' "$KEEP" "$stamp" <<<"$listing" > "$tmpd/prune"
  while read -r id nm; do echo "removing $nm"; act curl -fsS -X DELETE "${H[@]}" "$api/releases/assets/$id" || true; done < "$tmpd/prune"
  # ask the bump workflow to cut the ebuild now instead of at its next hourly poll (best effort: it polls anyway)
  if [ "$rehearse" = yes ]; then
    git cat-file -e origin/main:.forgejo/workflows/bump-horcrux-bin.yml 2>/dev/null || { echo "bump-horcrux-bin.yml is not on main"; exit 1; }
    echo "DRY: POST $FORGEJO_URL/api/v1/repos/$FORGEJO_REPO/actions/workflows/bump-horcrux-bin.yml/dispatches {ref: main} (workflow file is on main)"
  elif [ -n "${FORGEJO_TOKEN:-}" ]; then
    curl -fsS -X POST -H "Authorization: token $FORGEJO_TOKEN" -H 'Content-Type: application/json' -d '{"ref":"main"}' \
      "$FORGEJO_URL/api/v1/repos/$FORGEJO_REPO/actions/workflows/bump-horcrux-bin.yml/dispatches" >/dev/null 2>&1 \
      && echo "bump-horcrux-bin dispatched" || echo "bump-horcrux-bin not dispatched (its hourly poll will cut the ebuild)"
  fi
  ;;

*) sed -n '2,25p' "$0"; exit 64 ;;
esac
