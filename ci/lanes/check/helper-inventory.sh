#!/usr/bin/env bash
# lane: helper-inventory
# why: every program the manager starts is listed with its memory rule; the test only reads source files (it turned landing trains 67041 and 67102 red, 60 to 90 min for up to 8 branches each), so a branch learns it in minutes. Still runs in the landing Test job.
set -euo pipefail
cargo test -p horcrux-common --test helper_inventory
