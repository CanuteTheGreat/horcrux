#!/usr/bin/env bash
# lane: route-privilege-map
# why: every route registered in horcrux-api/src must be mapped to a privilege (the test only reads source files); a branch that adds a route learns it in minutes, not at the landing train. Still runs in the landing Test job.
set -euo pipefail
cargo test -p horcrux-auth --lib every_registered_route_is_mapped
