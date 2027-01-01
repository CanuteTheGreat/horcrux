#!/usr/bin/env bash
# Run from horcrux-api/horcrux-ui after Trunk. index.html opts out of SRI.
set -euo pipefail
shopt -s nullglob
files=(dist/*.wasm)
[[ ${#files[@]} == 1 ]] || { echo "Expected one Trunk wasm module" >&2; exit 1; }
wasm=${files[0]}
tmp=$(mktemp "$wasm.XXXXXX")
trap 'rm -f "$tmp"' EXIT
before=$(stat -c %s "$wasm")
SECONDS=0
timeout -k 2s 115s wasm-opt --all-features -Oz "$wasm" -o "$tmp" || {
    rc=$?
    if [[ $rc == 124 ]]; then
        echo "wasm-opt exceeded time budget, retaining Trunk output"
        exit 0
    fi
    exit "$rc"
}
after=$(stat -c %s "$tmp")
echo "wasm-opt -Oz took ${SECONDS}s, $before -> $after bytes"
if ((after > 0 && after < before)); then
    chmod --reference="$wasm" "$tmp"
    mv "$tmp" "$wasm"
fi
