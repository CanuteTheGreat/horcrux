#!/bin/bash
# Fetch a published image and check its pinned sha256 (when there is one). Used as the first part of the stage-A build command of
# tools/vmtest/vmtest/imgstore.py, so a job that finds the prepared image in the store never downloads the ISO.
# usage: ci/vmt-fetch-iso.sh URL SHA256-or-empty OUT.iso
set -euo pipefail
URL=${1:?url}; SHA=${2:-}; OUT=${3:?out}
curl -fsSL --retry 3 -o "$OUT" "$URL"
ls -l "$OUT"
if [ -n "$SHA" ]; then echo "$SHA  $OUT" | sha256sum -c - || { echo "::error::image sha256 mismatch"; exit 1; }; fi
