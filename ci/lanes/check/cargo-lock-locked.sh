#!/usr/bin/env bash
# lane: cargo-lock-locked
# why: Cargo.lock must be exactly what cargo resolves (two branches that each add packages merge as text in a landing train; CI builds are not --locked, so a stale lock was silently rewritten in the job and landed stale)
set -euo pipefail
cargo metadata --locked --format-version 1 >/dev/null
git diff --exit-code -- Cargo.lock
