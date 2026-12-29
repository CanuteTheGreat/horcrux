#!/bin/bash
# Run the real-host scenario (tools/vmtest/scenarios/domains_real_host.py) in a throwaway container on a KVM build host.
#   run-host.sh <ISO> <horcrux-api binary> <dir with server-v1.qcow2 server-v2.qcow2 [desktop-*]> <out dir> [extra --arg k=v ...]
# Needs: docker, /dev/kvm (nested KVM for the real guests inside the host), the image occ-vmtest:1 (Dockerfile.vmtest).
set -eu
ISO=$(readlink -f "${1:?iso}"); BIN=$(readlink -f "${2:?horcrux-api binary}"); TPL=$(readlink -f "${3:?templates dir}"); OUT=$(readlink -f "${4:?out dir}"); shift 4
HERE=$(cd "$(dirname "$0")" && pwd); REPO=$(cd "$HERE/../.." && pwd)
mkdir -p "$OUT"
NAME="occ-rw-host-${HX_RUN_TAG:-$$}"
docker image inspect occ-vmtest:1 >/dev/null 2>&1 || docker build -q -t occ-vmtest:1 -f "$HERE/Dockerfile.vmtest" "$HERE" >/dev/null
args=()
for a in "$@"; do args+=(--arg "$a"); done
exec docker run --rm ${HX_DOCKER_EXTRA:-} --name "$NAME" -e VMTEST_SLOW="${HX_SLOW:-}" --device /dev/kvm --memory "${HX_MEM:-9g}" \
  -v "$REPO/tools/vmtest:/repo/tools/vmtest:ro" -v "$REPO/horcrux-api/tests:/repo/horcrux-api/tests:ro" \
  -v "$ISO:/iso/image.iso:ro" -v "$BIN:/in/horcrux-api:ro" -v "$TPL:/tpl:ro" -v "$OUT:/out" -w /repo/tools/vmtest \
  occ-vmtest:1 python3 -B -u -m vmtest run scenarios/domains_real_host.py --arg iso=/iso/image.iso --arg bin=/in/horcrux-api --arg tpl=/tpl \
  "${args[@]}" --out /out
