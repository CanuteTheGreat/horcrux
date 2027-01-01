#!/bin/bash
# One script for the whole end-to-end proof of the privilege helper (every group's landing), on systemd AND OpenRC:
#
#   ci/helper-e2e-all.sh [--modes systemd,openrc] [--bin DIR] [--build] [--only REGEX] [--zfs auto|require|skip] [--require-all] [--list]
#
# What it runs, each in its OWN disposable init container (Gentoo stage3, privileged, real init system, real helper daemon; the suites
# assert that /etc/horcrux does not exist yet), for every mode:
#   1. every horcrux-api/tests/helper_*_init_e2e.sh except the storage one: new install AND upgraded install (an older policy file),
#      switch on (API as its own account through the daemon) AND off (root API, same operations in process). A group that lands a new
#      helper_<name>_init_e2e.sh and a new crates/horcrux-helper/examples/<x>_lab.rs is picked up with no change here.
#   2. the ZFS loop-file pool (helper_storage_init_e2e.sh, real zpool on files, ubuntu container): only on a host whose kernel has ZFS
#      (`--zfs auto` skips with a line when there is none, `require` fails, `skip` never runs it). Needs horcrux-api built.
# A suite may print a last line `SKIP reason` and exit 0 (no container engine, no ZFS): shown as SKIP; `--require-all` makes it a failure.
# An engine-dependent suite (docker/podman/incus) does that itself when its engine is missing in the container.
#
# Run it ON a host with docker (rw-man-05 / 07 arm64, rw-man-00b for KVM-less labs): the binaries come from a cargo target directory:
#   ci/helper-e2e-all.sh --build                      # builds horcrux-helper (bins + examples) and horcrux-api, then runs everything
#   ci/helper-e2e-all.sh --bin /cargo-target/debug    # binaries built already (a directory with horcrux-helperd, horcrux-api, examples/)
# Exit 0 only when no suite failed (and, with --require-all, none was skipped). One line per suite and mode at the end.
set -uo pipefail
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
MODES=systemd,openrc
BIN=${CARGO_TARGET_DIR:-$ROOT/target}/debug
BUILD=0 ONLY= ZFS=auto REQ=0 LIST=0
while [[ $# -gt 0 ]]; do
    case $1 in
    --modes) MODES=$2; shift 2 ;;
    --bin) BIN=$2; shift 2 ;;
    --build) BUILD=1; shift ;;
    --only) ONLY=$2; shift 2 ;;
    --zfs) ZFS=$2; shift 2 ;;
    --require-all) REQ=1; shift ;;
    --list) LIST=1; shift ;;
    -h | --help) sed -n 2,24p "$0"; exit 0 ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
    esac
done
cd "$ROOT"
mapfile -t SUITES < <(ls horcrux-api/tests/helper_*_init_e2e.sh | grep -v helper_storage_init_e2e.sh | sort)
if [[ -n $ONLY ]]; then mapfile -t SUITES < <(printf '%s\n' "${SUITES[@]}" | grep -E -- "$ONLY" || true); fi
if ((LIST)); then printf '%s\n' "${SUITES[@]}" helper_storage_init_e2e.sh\(zfs\); exit 0; fi
if ((BUILD)); then
    cargo build -p horcrux-helper --bins --examples || exit 1
    [[ $ZFS == skip ]] || cargo build -p horcrux-api --all-features || exit 1
fi
test -x "$BIN/horcrux-helperd" || { echo "no $BIN/horcrux-helperd (use --build or --bin DIR)" >&2; exit 2; }
arch=amd64; [[ $(uname -m) == aarch64 ]] && arch=arm64
IMG_systemd=${HX_IMAGE_SYSTEMD:-gentoo/stage3:$arch-systemd}
IMG_openrc=${HX_IMAGE_OPENRC:-gentoo/stage3:$arch-openrc}
TAG=hxe2e-$$
RESULTS=()
FAILED=0
cleanup() { docker ps -aq --filter "name=$TAG-" | xargs -r docker rm -f >/dev/null 2>&1; }
trap cleanup EXIT

# one suite in one fresh container
run_suite() { # suite mode
    local suite=$1 mode=$2 n name log
    name=$(basename "$suite" _init_e2e.sh); name=${name#helper_}
    n=$TAG-$name-$mode
    log=$(mktemp)
    if [[ $mode == systemd ]]; then
        docker run -d --name "$n" --cpus 4 --memory 4g --privileged --cgroupns=private --tmpfs /run --tmpfs /tmp \
            -e container=docker "$IMG_systemd" /usr/lib/systemd/systemd >/dev/null || return 1
    else
        docker run -d --name "$n" --cpus 4 --memory 4g --privileged --init "$IMG_openrc" sleep 3000 >/dev/null || return 1
    fi
    sleep 5
    # binaries: the daemon and every lab client into /usr/bin
    local stage; stage=$(mktemp -d)
    cp "$BIN/horcrux-helperd" "$stage/"
    local f
    for f in "$BIN"/examples/*_lab; do [[ -x $f ]] && cp "$f" "$stage/"; done
    (cd "$stage" && tar -cf - *) | docker exec -i "$n" tar -C /usr/bin -xf -
    tar -cf - deploy "$suite" | docker exec -i "$n" tar -C / -xf -
    rm -rf "$stage"
    docker exec "$n" bash "/$suite" "$mode" 2>&1 | tee "$log"
    local rc=${PIPESTATUS[0]}
    docker rm -f "$n" >/dev/null 2>&1
    if ((rc != 0)); then RESULTS+=("FAIL  $name $mode"); FAILED=1
    elif tail -n1 "$log" | grep -q '^SKIP '; then RESULTS+=("SKIP  $name $mode: $(tail -n1 "$log" | cut -c6-)"); ((REQ)) && FAILED=1
    else RESULTS+=("OK    $name $mode"); fi
    rm -f "$log"
}

zfs_here() { docker run --rm --privileged -v /dev:/dev "${IMG_openrc}" test -c /dev/zfs 2>/dev/null; }

for mode in ${MODES//,/ }; do
    for s in "${SUITES[@]}"; do run_suite "$s" "$mode"; done
    if [[ $ZFS != skip && -z $ONLY || $ONLY == *storage* ]]; then
        if zfs_here; then
            if [[ -x $BIN/horcrux-api ]]; then
                if bash horcrux-api/tests/helper_storage_init_e2e.sh "$mode" "$BIN/horcrux-api" "$BIN/horcrux-helperd"; then
                    RESULTS+=("OK    storage-zfs $mode")
                else RESULTS+=("FAIL  storage-zfs $mode"); FAILED=1; fi
            else RESULTS+=("FAIL  storage-zfs $mode: no $BIN/horcrux-api"); FAILED=1; fi
        elif [[ $ZFS == require ]]; then RESULTS+=("FAIL  storage-zfs $mode: no ZFS in this kernel"); FAILED=1
        else RESULTS+=("SKIP  storage-zfs $mode: no ZFS in this kernel (/dev/zfs)"); ((REQ)) && FAILED=1; fi
    fi
done
echo
echo "== helper e2e =="
printf '%s\n' "${RESULTS[@]}"
exit $FAILED
