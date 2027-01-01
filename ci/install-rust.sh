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
  work=$(mktemp -d)
  trap 'rm -rf "$work"' EXIT
  python3 ci/fetch-verified.py "rustup-$(uname -m)" "$work/rustup-init"
  chmod +x "$work/rustup-init"
  "$work/rustup-init" -y --default-toolchain none --profile minimal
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
  # Debuginfo level of CI builds (2026-12-29, run 67031): rustc for horcrux-api (lib, all features) holds 5.0 GiB of anonymous memory with the
  # default full DWARF and 4.3 GiB with line tables only (arm64, 2 CPUs, 3 builds each of the same tree; x86 is ~9 % more: the kvm runner's
  # job container was killed at anon-rss 5.85 GB). That container holds 6 GiB, so a workflow without this setting (every one except ci.yml,
  # which sets it in its env block) lost the crate to the OOM killer at random.
  # Backtraces keep file:line; only variable-level debugger info is gone. A workflow that sets the variable itself keeps its own value.
  [ -z "${CARGO_PROFILE_DEV_DEBUG+set}" ] && echo CARGO_PROFILE_DEV_DEBUG=line-tables-only >> "$GITHUB_ENV"
  # horcrux-api and horcrux-ui never compile at the same time (6 GiB job container on arm64; see ci/rustc-big-lock.sh)
  [ -z "${RUSTC_WRAPPER+set}" ] && echo "RUSTC_WRAPPER=$PWD/ci/rustc-big-lock.sh" >> "$GITHUB_ENV"
fi
rustc --version; cargo --version
