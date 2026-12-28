#!/bin/bash
# Runs tests/occ_review_nft.rs for real: a throwaway privileged sibling container (its own network namespace; nothing on the
# runner host is touched) with nftables. HX_POLICY_REQUIRE_NETNS=1 turns a skip into a failure.
# Usage: crates/horcrux-policy/tests/occ_review_nft.sh <occ_review_nft test binary> [image]
set -euo pipefail
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
. "$HERE/../../../horcrux-api/tests/sibling-apt.sh"
BIN=${1:?usage: $0 <occ_review_nft test binary> [image]}
IMAGE=${2:-catthehacker/ubuntu:act-26.04}
NAME="horcrux-occ-review-nft-${HX_RUN_TAG:-$$}"
LOG=$(mktemp)
cleanup() { docker rm -f "$NAME" >/dev/null 2>&1 || true; rm -f "$LOG"; }
trap cleanup EXIT
docker run -d --name "$NAME" --privileged --memory 1g --memory-swap 1g "$IMAGE" sleep 900 >/dev/null
hx_sibling_apt_prep "$NAME"
bash "$HERE/../../../ci/sysctl-guard.sh" harden "$NAME"
docker cp "$BIN" "$NAME":/usr/local/bin/occ_review_nft
docker exec "$NAME" sh -c 'command -v nft >/dev/null || { apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq nftables >/dev/null; }'
docker exec -e HX_POLICY_REQUIRE_NETNS=1 "$NAME" /usr/local/bin/occ_review_nft --nocapture 2>&1 | tee "$LOG"
grep -q "test one_edited_rule_in_the_real_kernel_is_found_and_put_right ... ok" "$LOG"
