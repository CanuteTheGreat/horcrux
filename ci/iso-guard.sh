#!/usr/bin/env bash
# iso-guard.sh: the cheap check that replaces a full ISO build on pushes/branches that touch ISO-affecting paths (a few minutes, linux-any).
# Catches the breakage the nightly would otherwise find a day later: shell/python syntax, the shared-installer tree hash, workflow generators
# out of date, the 'image builds are collected, one weekly build' trigger policy, installer unit tests, the stall guard self-test.
set -u; cd "$(dirname "$0")/.." || exit 1
COMMON=$(ls -d build/live-iso/common gentoo/live-iso/common 2>/dev/null | head -1); LIVE=$(dirname "$COMMON"); rc=0
step() { echo "::group::$1"; shift; "$@"; local r=$?; echo "::endgroup::"; [ $r = 0 ] || { echo "::error::iso-guard: FAILED: $*"; rc=1; }; }
sh_syntax() { local r=0 f; for f in $(git ls-files "$LIVE" ci | grep -E '\.sh$'); do bash -n "$f" || { echo "syntax error: $f"; r=1; }; done; return $r; }
py_syntax() { git ls-files "$LIVE" ci | grep -E '\.py$' | xargs -r python3 -I -m py_compile; }
yaml_ok() { python3 -I - <<'PY'
import glob, sys, yaml
bad = 0
for f in glob.glob(".forgejo/workflows/*.y*ml"):
    try: yaml.safe_load(open(f))
    except Exception as e: print("bad yaml", f, e); bad = 1
sys.exit(bad)
PY
}
step "shell syntax (bash -n)" sh_syntax
step "python syntax" py_syntax
step "workflow yaml" yaml_ok
step "shared installer tree hash" bash "$LIVE/sync-common.sh" --check
[ -f ci/gen-systemd-workflows.py ] && step "systemd twin workflows are generated" python3 ci/gen-systemd-workflows.py --check
step "nightly ISO workflow is generated" python3 ci/gen-iso-nightly.py --check
step "one variant never gates another (publish independence)" python3 ci/check-iso-independence.py
step "ISO trigger policy (one weekly build of collected changes)" python3 ci/check-iso-triggers.py
[ -f ci/test-iso-plan.py ] && step "image build plan (ci/iso-plan.py)" python3 -I ci/test-iso-plan.py
step "reuse_run handoff checks (fake API)" python3 -I ci/test-iso-reuse.py
step "stall guard self-test" bash ci/test-iso-stall-guard.sh
step "release signature gate (throw-away keys: good passes; unsigned, foreign, tampered, missing, expired, revoked fail)" bash ci/test_verify_release_signatures.sh
step "installer unit tests" python3 -m unittest discover -s "$COMMON/tests"
exit $rc
