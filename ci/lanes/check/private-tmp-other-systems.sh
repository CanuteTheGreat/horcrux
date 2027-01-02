#!/usr/bin/env bash
# lane: private-tmp-other-systems
# why: the console clients compile horcrux-private-tmp for Windows, macOS, iOS and Android in workflows that run on main only; twice on 2027-01-02 a change was green here and red there (76257: no getrandom on macOS, 76757: a lint on Windows)
set -euo pipefail
# pure Rust and a check only: no linker and no C compiler for the other system is needed
targets="x86_64-pc-windows-gnu aarch64-apple-darwin aarch64-apple-ios aarch64-linux-android"
# shellcheck disable=SC2086
rustup target add $targets
for t in $targets; do
  echo "== $t"
  cargo clippy --locked -p horcrux-private-tmp --target "$t" -- -D warnings
done
