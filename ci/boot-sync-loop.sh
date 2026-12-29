#!/bin/bash
# Runs build/live-iso/common/tests test_boot_sync_space.test_full_copy_repair for REAL in a privileged sibling container.
# Why: in the unprivileged job container of the rw-man hosts it is silently skipped ("needs root + usable loop devices"), while on a
# borrowed machine with a privileged job container (the Mac's Linux VM, HOGSMEADE) it runs; so one normal runner must run it too
# (2026-12-29, patronus iso-guard 67366: it ran on the Mac and failed on a missing rsync). HX_REQUIRE_FULL_COPY=1 makes a skip a failure.
set -euo pipefail
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd); ROOT=$(cd "$HERE/.." && pwd)
. "$ROOT/horcrux-api/tests/sibling-apt.sh"
IMAGE=${1:-catthehacker/ubuntu:act-latest}
NAME="hx-bootsync-${HX_RUN_TAG:-$$}"; LOG=$(mktemp)
cleanup() { docker rm -f "$NAME" >/dev/null 2>&1 || true; rm -f "$LOG"; }
trap cleanup EXIT
docker run -d --name "$NAME" --privileged --memory 1g --memory-swap 1g "$IMAGE" sleep 900 >/dev/null
hx_sibling_apt_prep "$NAME"
docker exec "$NAME" sh -c 'apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends rsync e2fsprogs >/dev/null'
C=build/live-iso/common
docker exec "$NAME" mkdir -p /w/$C/overlay/usr/bin /w/$C/tests
docker cp "$ROOT/$C/overlay/usr/bin/horcrux-boot-sync" "$NAME:/w/$C/overlay/usr/bin/horcrux-boot-sync"
docker cp "$ROOT/$C/tests/." "$NAME:/w/$C/tests/"
docker exec -e HX_REQUIRE_FULL_COPY=1 -w /w/$C/tests "$NAME" python3 -m unittest -v test_boot_sync_space.BootSyncSpace.test_full_copy_repair 2>&1 | tee "$LOG"
grep -q "test_full_copy_repair .* ok$" "$LOG" || { echo "FAIL: test_full_copy_repair did not run to an ok (skipped or failed)"; exit 1; }
