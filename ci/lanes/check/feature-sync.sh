#!/usr/bin/env bash
# lane: feature-sync
# why: keep API privileges, web actions and CLI arguments in sync on every branch
set -euo pipefail
python3 ci/import-schema.py
python3 ci/test-core-pin.py
python3 ci/test-feature-sync.py
tree=$(mktemp)
trap 'rm -f "$tree"' EXIT
HORCRUX_FEATURE_TREE="$tree" cargo test -p horcrux-cli --bin horcrux commands::contract::tests::feature_tree
cargo build -p horcrux-auth --example route_privileges
python3 ci/feature-sync.py "$tree" "${CARGO_TARGET_DIR:-target}/debug/examples/route_privileges" "$@"
