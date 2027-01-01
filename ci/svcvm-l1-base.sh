#!/bin/bash
# svcvm-l1-base.sh INIT OUTDIR: the L1 base of the nested USB VM / audio VM lab (Debian + qemu + tools, tools/svcvm/make-l1-base.sh), installed ONCE per recipe and kept on the runner host in the
# image store (Docker volume hxc-vmt-img, tools/vmtest/vmtest/imgstore.py); every run gets a throw-away tree made from it. Prints L1_CACHE=<tar> to $GITHUB_ENV (and stdout).
# The weekly run (VMT_IMG_FRESH=1, schedule) walks the whole road again (debootstrap from the Debian mirror) and writes the result, so the road stays tested and the base is never older than a week.
# No image store on the host, or too little disk: the base is made in OUTDIR for this run only (as before). Needs python3, docker (for the store), debootstrap, sudo.
set -euo pipefail
INIT=${1:?openrc or systemd}; OUT=${2:?outdir}
HERE=$(cd "$(dirname "$0")" && pwd); REPO=$(cd "$HERE/.." && pwd)
mkdir -p "$OUT"
# NOTE: the store's one required slot is called `qcow2` (imgstore.py); here it holds the tar of the L1 base tree, nothing is qcow2 about it.
cd "$REPO/tools/vmtest"
python3 -B -u -m vmtest.imgstore ensure --stage A --lineage "svcvm-l1-$INIT" --input "init=$INIT" --id-sha "debian-trixie-minbase" \
	--recipe ../svcvm/make-l1-base.sh --out "$OUT" --files qcow2 -- bash "$REPO/tools/svcvm/make-l1-base.sh" @DISK@ "$INIT" | tee "$OUT/ensure.log"
P=$(sed -n 's/^IMGSTORE_PATHS //p' "$OUT/ensure.log" | python3 -I -c 'import json,sys; print(next(iter(json.loads(sys.stdin.read()).values())))')
[ -s "$P" ] || { echo "svcvm-l1-base: no base at $P" >&2; exit 1; }
echo "L1_CACHE=$P"; [ -z "${GITHUB_ENV:-}" ] || echo "L1_CACHE=$P" >> "$GITHUB_ENV"
