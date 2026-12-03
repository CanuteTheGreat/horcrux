#!/bin/bash
# Runs the relay reply-address test (tests/pktinfo_netns.rs) for real: the CI Test
# job container is unprivileged, so the test binary goes into a throwaway
# privileged sibling container (its own network namespaces; nothing on the runner
# host is touched) with iproute2, and HX_TURN_REQUIRE_NETNS=1 turns a skip into a
# failure. Passes only when the test printed its "ok - pktinfo" proof line.
# Usage: crates/horcrux-turn/tests/pktinfo_netns.sh <pktinfo_netns test binary> [image]
set -euo pipefail
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
. "$HERE/../../../horcrux-api/tests/sibling-apt.sh"
BIN=${1:?usage: $0 <pktinfo_netns test binary> [image]}
IMAGE=${2:-catthehacker/ubuntu:act-26.04}
NAME="horcrux-turn-netns-${HX_RUN_TAG:-$$}"
LOG=$(mktemp)
cleanup() { docker rm -f "$NAME" >/dev/null 2>&1 || true; rm -f "$LOG"; }
trap cleanup EXIT
docker run -d --name "$NAME" --privileged --memory 512m --memory-swap 512m "$IMAGE" sleep 900 >/dev/null
hx_sibling_apt_prep "$NAME"
# Never let this container change host-global sysctls (see ci/sysctl-guard.sh).
bash "$HERE/../../../ci/sysctl-guard.sh" harden "$NAME"
docker cp "$BIN" "$NAME":/usr/local/bin/pktinfo_netns
docker exec "$NAME" sh -c 'command -v ip >/dev/null || { apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq iproute2 >/dev/null; }'
docker exec -e HX_TURN_REQUIRE_NETNS=1 "$NAME" /usr/local/bin/pktinfo_netns --nocapture 2>&1 | tee "$LOG"
grep -q "^ok - pktinfo: replies from" "$LOG"
