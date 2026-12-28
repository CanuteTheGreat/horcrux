#!/bin/bash
# run on the KVM host: run-build-template.sh <workdir> server|desktop <version> <out-name>
# Builds inside a throw-away container (own name); the base image is cached in <workdir>/cache.
set -euo pipefail
W=${1:?workdir}; KIND=$2; VER=$3; OUT=$4
mkdir -p "$W/cache" "$W/tpl"
NAME=hxtpl-$KIND-$VER-$$
trap 'docker rm -f "$NAME" >/dev/null 2>&1 || true' EXIT
docker run --rm --name "$NAME" --device /dev/kvm --memory 4g -v "$W/cache:/var/cache/hx-guest" -v "$W/tpl:/out" -v "$(cd "$(dirname "$0")" && pwd)/build-template.sh:/b.sh:ro" \
  catthehacker/ubuntu:act-26.04 bash -c 'apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq qemu-system-x86 qemu-utils xorriso openssl curl >/dev/null && bash /b.sh '"$KIND $VER /out/$OUT"
