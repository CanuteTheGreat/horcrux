#!/usr/bin/env bash
# Install the Rust toolchain pinned in rust-toolchain.toml (the ONE place the version lives).
# Replaces `dtolnay/rust-toolchain@stable`, which floats and broke every branch when 1.101.0 shipped (2026-12-24).
# Usage: bash ci/install-rust.sh [extra-target ...]   (extra targets may also come from $RUST_TARGETS, comma separated)
# Components come from the toml; targets are per job so a job only downloads the std it needs.
# Bump = edit `channel` in rust-toolchain.toml (the daily rust-bump job does it after fixing the lints).
set -euo pipefail
cd "$(dirname "$0")/.."
f=rust-toolchain.toml
channel=$(sed -n 's/^channel *= *"\([^"]*\)".*/\1/p' "$f" | head -n1)
components=$(sed -n 's/^components *= *\[\(.*\)\].*/\1/p' "$f" | tr -d '" ')
[ -n "$channel" ] || { echo "install-rust: no channel in $f" >&2; exit 1; }
export PATH="$HOME/.cargo/bin:$PATH"
if ! command -v rustup >/dev/null 2>&1; then
  curl --proto "=https" --tlsv1.2 -sSf --retry 3 https://sh.rustup.rs | sh -s -- -y --default-toolchain none --profile minimal
fi
args=(--profile minimal --no-self-update)
for c in ${components//,/ }; do args+=(-c "$c"); done
for t in "$@" $(echo "${RUST_TARGETS:-}" | tr , " "); do args+=(-t "$t"); done
rustup toolchain install "$channel" "${args[@]}"
rustup default "$channel"
if [ -n "${GITHUB_PATH:-}" ]; then echo "$HOME/.cargo/bin" >> "$GITHUB_PATH"; fi
if [ -n "${GITHUB_ENV:-}" ]; then   # what the dtolnay action did: set only when the workflow has not chosen (never override its env:)
  [ -z "${CARGO_INCREMENTAL+set}" ] && echo CARGO_INCREMENTAL=0 >> "$GITHUB_ENV"
  [ -z "${CARGO_TERM_COLOR+set}" ] && echo CARGO_TERM_COLOR=always >> "$GITHUB_ENV"
  # horcrux-api and horcrux-ui never compile at the same time (6 GiB job container on arm64; see ci/rustc-big-lock.sh)
  [ -z "${RUSTC_WRAPPER+set}" ] && echo "RUSTC_WRAPPER=$PWD/ci/rustc-big-lock.sh" >> "$GITHUB_ENV"
fi
rustc --version; cargo --version
