#!/bin/bash
# Runs the hostile-guest policy test (tests/occ_hostile.rs) for real: the CI Test job container is unprivileged, so the
# test binary goes into a throwaway privileged sibling container (its own network namespace: it unshares another one for
# the bridge it builds; nothing on the runner host is touched) with iproute2 + nftables. HX_POLICY_REQUIRE_NETNS=1 turns a
# skip into a failure. Passes only when the test printed its ok line.
# Usage: crates/horcrux-policy/tests/occ_hostile.sh <occ_hostile test binary> [image]
set -euo pipefail
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
. "$HERE/../../../horcrux-api/tests/sibling-apt.sh"
BIN=${1:?usage: $0 <occ_hostile test binary> [image]}
IMAGE=${2:-catthehacker/ubuntu:act-26.04}
NAME="horcrux-occ-hostile-${HX_RUN_TAG:-$$}"
LOG=$(mktemp)
cleanup() { docker rm -f "$NAME" >/dev/null 2>&1 || true; rm -f "$LOG"; }
trap cleanup EXIT
docker run -d --name "$NAME" --privileged --memory 1g --memory-swap 1g "$IMAGE" sleep 900 >/dev/null
hx_sibling_apt_prep "$NAME"
# Never let this container change host-global sysctls (see ci/sysctl-guard.sh).
bash "$HERE/../../../ci/sysctl-guard.sh" harden "$NAME"
docker cp "$BIN" "$NAME":/usr/local/bin/occ_hostile
docker exec "$NAME" sh -c '(command -v ip >/dev/null && command -v nft >/dev/null) || { apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq iproute2 nftables >/dev/null; }'
docker exec -e HX_POLICY_REQUIRE_NETNS=1 "$NAME" /usr/local/bin/occ_hostile --nocapture 2>&1 | tee "$LOG"
grep -q "test hostile_guests_against_a_real_bridge ... ok" "$LOG"
