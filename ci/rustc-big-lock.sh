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
# RW_BIG_CRATES (default: horcrux_api horcrux_api_handlers horcrux_ui horcrux_ui_base horcrux_ui_pages horcrux_ui_v2; lib, bin and test targets all carry --crate-name) and then just execs.
# Installed for every job by ci/install-rust.sh (GITHUB_ENV). Set RW_BIG_LOCK=0 to turn it off.
# The compile runs through ci/rustc-peak.py, which prints the peak memory of the big crate and warns within 0.5 GiB of the job's memory limit (RW_PEAK=0 = off).
#
# The shared build cache step (rw-build-cache) exports its own RUSTC_WRAPPER (sccache) through GITHUB_ENV AFTER install-rust.sh
# set this one, so on a job with a working cache the lock was never in the chain (Check: two clippy-drivers at once, "signal: 9",
# 2026-12-24 run 59960). `rustc-big-lock.sh --install` (last line of every cache step) puts the lock first again and keeps the
# cache's wrapper as RW_INNER_WRAPPER, which the lock execs in front of rustc.
if [ "${1:-}" = "--install" ]; then
    self="${GITHUB_WORKSPACE:-$PWD}/ci/rustc-big-lock.sh"
    if [ -n "${GITHUB_ENV:-}" ]; then
        # what the NEXT steps will see: the last RUSTC_WRAPPER line of $GITHUB_ENV (the cache step may have written one just now,
        # this step's own environment does not show it), else this step's environment
        cur="$(grep -E '^RUSTC_WRAPPER=' "$GITHUB_ENV" 2>/dev/null | tail -n1 | cut -d= -f2-)"
        [ -z "$cur" ] && cur="${RUSTC_WRAPPER:-}"
        if [ "$cur" != "$self" ]; then
            [ -n "$cur" ] && echo "RW_INNER_WRAPPER=$cur" >> "$GITHUB_ENV"
            echo "RUSTC_WRAPPER=$self" >> "$GITHUB_ENV"
            echo "big-crate lock first in the rustc wrapper chain (inner: ${cur:-none})"
        fi
    fi
    exit 0
fi
big="${RW_BIG_CRATES:-horcrux_api horcrux_api_handlers horcrux_ui horcrux_ui_base horcrux_ui_pages horcrux_ui_v2}"
if [ "${RW_BIG_LOCK:-1}" != 0 ] && command -v flock >/dev/null 2>&1; then
    prev=""
    for a in "$@"; do
        if [ "$prev" = "--crate-name" ]; then
            for c in $big; do
                if [ "$a" = "$c" ]; then
                    # rustc-peak.py runs the compile inside the lock and prints its peak memory against the job limit (warns within 0.5 GiB)
                    peak="$(dirname "$0")/rustc-peak.py"
                    if [ "${RW_PEAK:-1}" != 0 ] && [ -f "$peak" ] && command -v python3 >/dev/null 2>&1; then
                        exec flock -x "${TMPDIR:-/tmp}/rw-big-crates.lock" python3 "$peak" ${RW_INNER_WRAPPER:+"$RW_INNER_WRAPPER"} "$@"
                    fi
                    exec flock -x "${TMPDIR:-/tmp}/rw-big-crates.lock" ${RW_INNER_WRAPPER:+"$RW_INNER_WRAPPER"} "$@"
                fi
            done
            break
        fi
        prev="$a"
    done
fi
exec ${RW_INNER_WRAPPER:+"$RW_INNER_WRAPPER"} "$@"
