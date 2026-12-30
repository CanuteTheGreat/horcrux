#!/bin/bash
# A container that prints a disk image to stdout must run with --log-driver none: otherwise docker keeps a second, escaped copy of
# every byte in its json log on the disk of the build host (2026-12-29: 23 GB image, 94 GB log).
cd "$(dirname "$0")/.." || exit 2
bad=$(git grep -nE 'docker run [^|]*[[:space:]](cat|dd|zstdcat)[[:space:]][^|]*\.(iso|qcow2|img|raw|vmdk|vhdx)' -- '*.sh' '*.yml' '*.py' ':!ci/lint-docker-cat-no-log.sh' | grep -v -- '--log-driver none')
if [ -n "$bad" ]; then printf 'docker run prints an image without --log-driver none:\n%s\n' "$bad"; exit 1; fi
echo "docker image copies: all without a log"
