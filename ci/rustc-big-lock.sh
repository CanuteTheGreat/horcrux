#!/usr/bin/env bash
# RUSTC_WRAPPER for CI: the two big crates (horcrux-api, horcrux-ui) never compile at the same time.
#
# Why: rustc needs 3-6 GiB for each of them (type checking and borrow checking of ~100k lines, the view! macros of the UI).
# `cargo build` / `cargo clippy` / `cargo test` over the workspace compiles both at once, and with the other rustcs of the job
# that is more than the 7 GiB job container: "could not compile horcrux-api (lib) ... signal: 9, SIGKILL" (2026-12-24, run 59706).
# One lock per job container serialises just those compiles; every other crate still builds in parallel, in ONE cargo call
# (separate cargo calls would resolve features differently and rebuild shared dependencies).
#
# cargo runs `$RUSTC_WRAPPER [$RUSTC_WORKSPACE_WRAPPER] rustc <args>`; this script takes the lock when <args> compile one of
# RW_BIG_CRATES (default: horcrux_api horcrux_ui; lib, bin and test targets all carry --crate-name) and then just execs.
# Installed for every job by ci/install-rust.sh (GITHUB_ENV). Set RW_BIG_LOCK=0 to turn it off.
big="${RW_BIG_CRATES:-horcrux_api horcrux_ui}"
if [ "${RW_BIG_LOCK:-1}" != 0 ] && command -v flock >/dev/null 2>&1; then
    prev=""
    for a in "$@"; do
        if [ "$prev" = "--crate-name" ]; then
            for c in $big; do
                if [ "$a" = "$c" ]; then
                    exec flock -x "${TMPDIR:-/tmp}/rw-big-crates.lock" "$@"
                fi
            done
            break
        fi
        prev="$a"
    done
fi
exec "$@"
