#!/usr/bin/env bash
# ci-run.sh daily|stable   -- run by .forgejo/workflows/live-iso-<variant>.yml, once per architecture (ARCH env; default = the host's):
#   x86_64 on the kvm-x86_64 runner (KVM), aarch64 on the arm64 runner (native build, QEMU TCG: Graviton has no /dev/kvm).
# build ISO -> QEMU boot/install/reboot/web tests (x86: UEFI+USB, BIOS+CD; arm64/riscv64: UEFI) -> publish only if ALL passed.
# The outcome goes to the `daily-status-*` marker release and the job summary (~/.hermes iso-status-watch reads the
# marker), and a failed build/test/publish step FAILS THE RUN (exit 1, after the marker is written): a green run
# must mean an image was built, tested and published (run 8637 was green while `dracut: Failed to find module zfs`).
set -uo pipefail
mode=${1:?daily|stable}
# PHASE (2026-12-07, iso-speed): all (default: build+test+publish in this one process; v* tags, local runs) | build (unit tests + ISO build, writes
# $HANDOFF/handoff.tar) | test (SHARD=i/N: one parallel slice of the QEMU test plan, writes $PHASE_OUT) | publish (merges the phase results, checks that
# EVERY planned test ran and passed, SBOM, sign, publish, status marker). The nightly workflow runs build -> N test shards in parallel -> publish.
PHASE=${PHASE:-all}; SHARD=${SHARD:-}
case $PHASE in all|build|test|publish) ;; *) echo "::error::PHASE must be all|build|test|publish"; exit 1 ;; esac
in_phase() { [ "$PHASE" = all ] && return 0; case ",$1," in *",$PHASE,"*) return 0 ;; esac; return 1; }   # PHASE=all runs every phase (the old `[ all ] || case ...; return 1` returned 1 for all: the Patronus nightly then built nothing and "published" no ISO)
WS=${GITHUB_WORKSPACE:-$PWD}
HANDOFF=${HANDOFF:-$WS/handoff}; PHASE_OUT=${PHASE_OUT:-$WS/phase-out}; PARTS=${PARTS:-$WS/parts}
HERE=$(cd "$(dirname "$0")" && pwd); cd "$HERE"
. "$HERE/../project/project.env"
case $(uname -m) in x86_64|amd64) HOST_ARCH=x86_64;; aarch64|arm64) HOST_ARCH=aarch64;; riscv64) HOST_ARCH=riscv64;; *) HOST_ARCH=$(uname -m);; esac
ARCH=${ARCH:-$HOST_ARCH}; export ARCH
# Optional image variant (VARIANT=gnome-light; `desktop` = old alias): same pipeline, its own ISO/asset names
# (<p>-<DE|server>-<init>-<channel>-<arch>.iso, common/image-name.sh), status marker (daily-status-$IMG-<arch>) and a
# smaller QEMU matrix + the encrypted-ZFS desktop test (GDM greeter on VGA, boot-environment rollback, hibernate/resume).
VARIANT=${VARIANT:-}; export VARIANT
. "$HERE/image-name.sh"; export INIT=$IMG_INIT; VPFX="$IMG-"
. "$HERE/arch/$ARCH.env" || { echo "::error::unsupported ARCH=$ARCH"; exit 1; }
# per-job output dir: the openrc/systemd aarch64 (and x86_64) live-iso jobs can share one runner workspace path; a shared iso-out made one job rm -rf the other's evidence and qemu fail "Failed to get write lock" on target.qcow2
OUT=${OUT:-$PWD/../../../iso-out-$IMG-$ARCH}; mkdir -p "$OUT"; OUT=$(cd "$OUT" && pwd)
EVI=$OUT/evidence; rm -rf "$EVI"; mkdir -p "$EVI"
T0=$(date +%s); sha=${GITHUB_SHA:-$(git rev-parse HEAD)}
result=pass; failed_step=""; summary=""
fail() { result=fail; failed_step=$1; summary="$1: $2"; echo "::error::$summary"; }
PLANNING=0; PLAN=$OUT/plan.txt; MYTESTS=""; RAN=""
# want NAME: should this process run test NAME? (PLANNING=1: record "<est. minutes> NAME" in $PLAN and say no; PHASE=test: only the shard's own tests)
cost() {  # measured minutes per test on KVM (run 42276, loaded host), x6 under TCG (run 41936: 40-90 min installs, ~180 min zfs-enc): only used to balance the shards
  local base f=1; { [ "$ARCH" = "$HOST_ARCH" ] && [ -e /dev/kvm ]; } || f=6
  case $1 in
    server-headless-zfs-enc) base=37 ;; zfs-enc-*|luks-*) base=31 ;; boot-modes-uefi) base=27 ;; boot-modes-bios) base=20 ;; grub-autoboot) base=18 ;;
    answer-stick-one-port) base=22 ;; machine-profile) base=11 ;; secureboot) base=3 ;; gnome-vm-gate) base=15 ;; *zfs*|*secureboot*) base=13 ;; *gui*) base=14 ;; *packages-online*) base=15 ;; *fallback*) base=2 ;; *) base=7 ;;
  esac
  echo $(( base * f ))
}
want() {
  if [ "$PLANNING" = 1 ]; then echo "$(cost "$1") $1" >> "$PLAN"; return 1; fi
  if [ "$PHASE" = test ]; then case " $MYTESTS " in *" $1 "*) ;; *) return 1 ;; esac; fi
  # Stop at the first fatal failure (owner 2026-12-23: 60 h/day went to nightly image runs that fail; one shard kept running 3 more hours
  # after its first red test). Once a test of this process failed the run is red whatever the rest does, and publish fails because a
  # planned test did not run, so the remaining tests are not started. On by default in CI test shards and CI nightly/dispatch runs
  # (never for a v* tag release, never locally); ISO_STOP_AT_FIRST_FAIL=0 runs the whole plan to collect every failure.
  if [ "${ISO_STOP_AT_FIRST_FAIL:-auto}" = auto ]; then
    if [ -n "${GITHUB_ACTIONS:-}" ] && [ "${GITHUB_REF_TYPE:-}" != tag ] && { [ "$PHASE" = test ] || [ "$PHASE" = all ]; }; then ISO_STOP_AT_FIRST_FAIL=1; else ISO_STOP_AT_FIRST_FAIL=0; fi
  fi
  if [ "$ISO_STOP_AT_FIRST_FAIL" = 1 ] && [ "$result" = fail ]; then
    echo "::notice::not running $1: stopped at the first failure ($failed_step); ISO_STOP_AT_FIRST_FAIL=0 runs the whole plan"; return 1
  fi
  RAN="$RAN $1"; return 0
}
# write this phase's result + its (small) evidence for the publish job, then end the process
phase_done() {   # phase_done NAME
  mkdir -p "$PHASE_OUT"
  ( cd "$EVI" && tar czf "$PHASE_OUT/evidence-$1.tgz" --exclude='target*.qcow2' --exclude='*.fd' --exclude='*.qmp' --exclude='*.raw' --exclude=test_key . )
  python3 -c 'import json,sys;json.dump({"phase":sys.argv[1],"result":sys.argv[2],"failed_step":sys.argv[3],"summary":sys.argv[4],"ran":sys.argv[5].split(),"failed":sys.argv[6].split(),"build_s":int(sys.argv[7]),"test_s":int(sys.argv[8]),"started":int(sys.argv[9]),"stopped":int(sys.argv[10])},open(sys.argv[11],"w"))' \
    "$1" "$result" "$failed_step" "$summary" "$RAN" "${failed_list:-}" "$BUILD_S" "$TEST_S" "$T0" "$(date +%s)" "$PHASE_OUT/phase-$1.json"
  echo "phase $1: $result ${failed_step:+($failed_step)} -> $PHASE_OUT"
  [ "$result" = pass ]; exit $?
}
# Always-run cleanup (normal end, `fail`, a crash, SIGTERM): the 20-40 GB QEMU evidence disks, OVMF NVRAM and answer
# images go first (the evidence tgz below only keeps logs/screenshots/result.json), then, in CI, the whole output
# dir (ISO ~1.5 GB, build logs: everything needed was already published or tarred). A local run that sets OUT keeps
# its ISO + evidence tgz unless KEEP_OUT is unset and it runs under Actions.
cleanup() {
  find "$EVI" \( -name 'target*.qcow2' -o -name 'answers.img' -o -name 'OVMF_VARS.fd' -o -name '*.qmp' -o -name '*.raw' -o -name 'base.qcow2' -o -name '*-disk.qcow2' -o -name 'persist-*.raw' \) -delete 2>/dev/null
  if [ -n "${GITHUB_ACTIONS:-}" ] && [ -z "${KEEP_OUT:-}" ]; then rm -rf "$OUT"; fi
}
trap cleanup EXIT
trap 'exit 143' TERM INT

if [ "$mode" = stable ]; then tag=${GITHUB_REF_NAME:?}; suffix=$tag; else suffix=daily; fi

echo "::group::host deps"
export DEBIAN_FRONTEND=noninteractive
# The runner image carries Launchpad PPAs (git-core) we never install from; a PPA that has not published the image's
# series/arch (404 on .../dists/<series>/main/binary-arm64/Packages) makes `apt-get update` exit non-zero (job 145970).
# Drop them before updating (APT_DROP_PPAS=0 keeps them) and retry the update+install once for transient mirror errors.
if [ "${APT_DROP_PPAS:-1}" = 1 ]; then
  rm -f /etc/apt/sources.list.d/*ppa* /etc/apt/sources.list.d/*launchpad* 2>/dev/null || true
  grep -lE 'ppa\.launchpad(content)?\.net' /etc/apt/sources.list /etc/apt/sources.list.d/* 2>/dev/null | while read -r f; do
    case $f in *.sources) rm -f "$f" ;; *) sed -i -E '/ppa\.launchpad(content)?\.net/d' "$f" ;; esac
  done
fi
host_deps() { apt-get update -qq && apt-get install -y -qq --no-install-recommends $QEMU_PKGS swtpm qemu-utils python3 curl ca-certificates openssh-client sshpass e2fsprogs openssl gnupg gpgv xorriso squashfs-tools gdisk dosfstools mtools binutils rsync fakeroot fdisk >/dev/null; }
# An archive outage (archive.ubuntu.com answered 521 for ~20 min, run 32726) must not fail a 2 h daily: retry with backoff
# (20/60/120/240 s), and skip apt entirely when the runner image already carries every tool.
deps_present() { for c in qemu-img swtpm xorriso mksquashfs sgdisk mkfs.vfat mcopy sshpass rsync openssl gpgv curl python3 ssh fakeroot sfdisk debugfs; do command -v "$c" >/dev/null 2>&1 || return 1; done; command -v ${QEMU_BIN:-qemu-system-x86_64} >/dev/null 2>&1; }
if [ "${HOST_DEPS_SKIP_IF_PRESENT:-1}" = 1 ] && deps_present; then
  echo "host deps already present, skipping apt"
else
  host_deps_ok=0
  for wait in 0 20 60 120 240; do
    [ "$wait" -gt 0 ] && { echo "host deps failed, retrying in $wait s" >&2; sleep "$wait"; }
    if host_deps; then host_deps_ok=1; break; fi
  done
  [ "$host_deps_ok" = 1 ] || fail deps "apt install failed"
fi
echo "::endgroup::"

# stable gate: the repo's own CI must not be red on the tagged commit
if [ "$result" = pass ] && [ "$mode" = stable ] && in_phase build; then
  st=$(curl -fsS -H "Authorization: token ${FORGEJO_TOKEN:-}" "$GITHUB_SERVER_URL/api/v1/repos/$GITHUB_REPOSITORY/commits/$sha/status" 2>/dev/null | python3 -c 'import json,sys;print(json.load(sys.stdin).get("state",""))' 2>/dev/null)
  echo "repo CI state on $sha: ${st:-unknown}"
  case "$st" in failure|error) fail stable-gate "repo CI is $st on the tagged commit; no stable ISO" ;; esac
fi

if [ "$result" = pass ] && in_phase build; then
  echo "::group::installer unit tests"
  bash "$HERE/../sync-common.sh" "${SYNC_MODE:---check}" || fail common-sync "shared live-installer copy is out of sync (see sync-common.sh)"
  python3 -m unittest discover -s "$HERE/tests" > "$EVI/unit-tests.log" 2>&1; ut_rc=$?
  tail -15 "$EVI/unit-tests.log"
  [ "$ut_rc" = 0 ] || { grep -E '^(FAIL|ERROR):|Error|assert' "$EVI/unit-tests.log" | head -12; fail unit-tests "guided-installer unit tests failed (rc=$ut_rc): $(grep -E '^(FAIL|ERROR):' "$EVI/unit-tests.log" | head -3 | tr '\n' ' ')"; }
  # /boot space handling on a REAL 512 MB ext4 loop mount (30 snapshots, <= 80% used); needs root + loop devices, skipped otherwise
  # `losetup -f` alone only names a free /dev/loopN and succeeds on hosts where the node is absent or the loop pool is
  # exhausted (run 15819: mount failed to set up a loop device and failed the whole publish): attach a real file first.
  loop_ok=0
  if [ "$(id -u)" = 0 ] && command -v mkfs.ext4 >/dev/null; then
    lp_img=$(mktemp); truncate -s 1M "$lp_img"
    if lp_dev=$(losetup -f --show "$lp_img" 2>/dev/null); then loop_ok=1; losetup -d "$lp_dev" 2>/dev/null; fi
    rm -f "$lp_img"
    [ "$loop_ok" = 1 ] || echo "::warning::be-boot-space skipped: this runner cannot attach a loop device"
  fi
  if [ "$loop_ok" = 1 ]; then
    python3 -W ignore "$HERE/be-boot-space-test.py" > "$EVI/be-boot-space.log" 2>&1; bs_rc=$?
    grep -E '^(RESULT|ok)' "$EVI/be-boot-space.log"
    if [ "$bs_rc" != 0 ]; then tail -n 30 "$EVI/be-boot-space.log"; fail be-boot-space "boot-environment /boot space test failed (rc=$bs_rc): $(tail -n 1 "$EVI/be-boot-space.log" | cut -c1-200)"; fi
  fi
  echo "::endgroup::"
fi

BUILD_S=0
if [ "$result" = pass ] && in_phase build; then
  echo "::group::build ISO"
  t=$(date +%s)
  # Secure Boot: with the repo secret present the build MUST sign (SECUREBOOT=on fails the build otherwise); riscv64 has no signed shim
  # (x86_64: required. aarch64: signed when its kernel is an EFI image, else built unsigned with a warning, until proven in CI there)
  if [ -n "${SECUREBOOT_SIGNING_KEY:-}" ] && [ "$ARCH" = x86_64 ]; then export SECUREBOOT=on; fi
  # the changes this image contains (image inputs changed since the last passing image of this variant): shipped IN the image (/usr/share/live-installer/
  # IMAGE-CHANGES.txt) and read by the status table) and in the status marker (ci/iso-plan.py, ci/iso-inputs.json)
  CHG="$HERE/overlay/usr/share/live-installer/IMAGE-CHANGES.txt"; mkdir -p "$(dirname "$CHG")"
  git fetch -q --unshallow 2>/dev/null || true
  python3 "$HERE/../../../ci/iso-plan.py" changes --id "$IMG_ID" --out "$CHG" ${ISO_URGENT:+--urgent "$ISO_URGENT"} 2>/dev/null || echo "(the change list could not be computed for this build)" > "$CHG"
  ARCH=$ARCH VARIANT=$VARIANT JOBS=${JOBS:-4} bash ../build.sh -o "$OUT" -n "$suffix" 2>&1 | tee "$EVI/build.log" | tail -60
  build_rc=${PIPESTATUS[0]}
  BUILD_S=$(( $(date +%s)-t ))
  # the console only keeps the last 60 lines of build.sh: show the whole uncompressed size breakdown (the 2 GiB gate has no other measurement)
  sed -n '/== size breakdown/,/== memtest/p' "$EVI/build.log" | head -100
  ISO=$(ls "$OUT"/*-"$suffix"-$ARCH.iso 2>/dev/null | head -1)
  if [ "$build_rc" != 0 ]; then fail build "build.sh exited $build_rc: $(grep -E 'ERROR|Failed|failed' "$EVI/build.log" | tail -1 | cut -c1-200)"
  elif [ -z "$ISO" ] || [ ! -s "$ISO" ]; then fail build "no ISO produced (see build.log)"; fi
  echo "::endgroup::"
fi

TEST_S=0
if [ "$result" = pass ] && in_phase build; then
  size=$(stat -c %s "$ISO")
  [ "$size" -lt 2147483648 ] || fail size "ISO is $size bytes, over GitHub's 2 GiB per-release-asset limit (the ISO is delivered from the GitHub release)"
  ( cd "$OUT" && sha256sum -c "$(basename "$ISO").sha256" ) || fail checksum "sha256 mismatch"
fi
# the ISO must carry the signed Secure Boot chain whenever the signing key is configured (was checked after the QEMU matrix; the ISO is enough)
if [ "$result" = pass ] && in_phase build && [ "$ARCH" = x86_64 ] && [ -n "${SECUREBOOT_SIGNING_KEY:-}" ] \
   && ! xorriso -osirrox on -indev "$ISO" -ls / 2>/dev/null | grep -q ENROLL_THIS_KEY_IN_MOKMANAGER.cer; then
  fail secureboot "SECUREBOOT_SIGNING_KEY is set but the ISO carries no signed boot chain"
fi
if [ "$PHASE" = build ]; then
  if [ "$result" = pass ]; then   # everything publish/test need next to the ISO (.sha256, mgr/...), minus the evidence dir
    mkdir -p "$HANDOFF"; ( cd "$OUT" && tar cf "$HANDOFF/handoff.tar" --exclude=./evidence --exclude=./plan.txt . )
    ls -l "$HANDOFF/handoff.tar"
  fi
  phase_done build
fi
# test / publish: unpack the ISO the build job built. Only those phases start empty: PHASE=all (single-variant workflows, dispatches)
# keeps the ISO the build step just made; resetting it here skipped the whole QEMU matrix AND the SBOM (`--from-iso ""`: 2026-12-21 run 15116).
case $PHASE in test|publish) ISO="" ;; esac
if [ "$PHASE" = test ] || [ "$PHASE" = publish ]; then
  if [ -f "$HANDOFF/handoff.tar" ]; then
    tar xf "$HANDOFF/handoff.tar" -C "$OUT" && rm -f "$HANDOFF/handoff.tar"
    ISO=$(ls "$OUT"/*-"$suffix"-$ARCH.iso 2>/dev/null | head -1)
    [ -n "$ISO" ] || [ "$PHASE" = publish ] || fail handoff "handoff.tar has no ISO"
  elif [ "$PHASE" = test ]; then fail handoff "no $HANDOFF/handoff.tar: the build job's artifact did not arrive"; fi
fi
run_tests() {   # one pass over the whole test plan; PLANNING=1 only lists it (want), PHASE=test runs this shard's tests
  failed_list=""
  t=$(date +%s)
  # Every run boots the guest with a conservative x86-64-v2 CPU model (qemu-test.py --cpu, default
  # qemu64,+ssse3,+sse4.1,+sse4.2,+popcnt,+cx16), NEVER -cpu host: a binary built with target-cpu=native passed
  # under -cpu host and then crashed with "invalid opcode" on a different real CPU. --restarts 2 = install, then
  # restart the installed system twice from inside the guest and assert services started, ip_forward=1 (Patronus)
  # and no database errors in the logs after the first boot and after each restart.
  # The matrix covers both firmware types, both media types, the unattended answer-file install, the
  # guided installer driven over the serial line AND on the VGA console (screenshots), the SSH
  # opt-in branch, and (Horcrux) xfs and a 2-disk ZFS mirror.
  if [ "$ARCH" = x86_64 ]; then
  if [ "$PROJECT" = horcrux ]; then
    MATRIX=(
      "bios-cdrom-auto-ext4-dhcp-openconsole|--mode bios --media cdrom --flow auto --fs ext4 --console-open --restarts 2 --net-faults no-lan-address,rename"
      "bios-cdrom-tui-serial-xfs-static|--mode bios --media cdrom --flow tui --fs xfs --static-ip 10.0.2.77"
      "uefi-usb-tui-vga-zfs-mirror-static|--mode uefi --media usb --flow tui-vga --fs zfs --zfs-raid mirror --static-ip 10.0.2.88"
      "bios-cdrom-fallback-no-answer-file|--mode bios --media cdrom --flow fallback"
      "uefi-usb-auto-zfs-mirror-sshpw-kernel-newest|--mode uefi --media usb --flow auto --fs zfs --zfs-raid mirror --static-ip 10.0.2.99 --ssh-password-opt-in --kernel-line newest"
      "uefi-usb-gui-ext4|--mode uefi --media usb --flow gui --fs ext4"
      "bios-cdrom-gui-xfs-static|--mode bios --media cdrom --flow gui --fs xfs --static-ip 10.0.2.66"
      "bios-cdrom-auto-ext4-packages-online|--mode bios --media cdrom --flow auto --fs ext4 --packages online --require-installer-update --restarts 1"
    )
  else
    MATRIX=(
      "bios-cdrom-auto-sshpw|--mode bios --media cdrom --flow auto --ssh-password-opt-in --restarts 2 --net-faults no-lan-address,rename,swap"
      "bios-cdrom-tui-serial|--mode bios --media cdrom --flow tui"
      "uefi-usb-tui-vga|--mode uefi --media usb --flow tui-vga"
      "uefi-usb-auto-openconsole|--mode uefi --media usb --flow auto --console-open --restarts 2"
      "bios-cdrom-fallback-no-answer-file|--mode bios --media cdrom --flow fallback"
      "uefi-usb-gui|--mode uefi --media usb --flow gui"
      "bios-cdrom-gui|--mode bios --media cdrom --flow gui"
      "bios-cdrom-auto-packages-online|--mode bios --media cdrom --flow auto --packages online --require-installer-update --restarts 1"
    )
  fi
  else
  # arm64 / riscv64: UEFI only, QEMU TCG (a run takes ~15 min on a Graviton core). USB stick + optical drive,
  # answer file / serial TUI / VGA TUI / no-answer-file fallback, and (Horcrux) the ZFS mirror.
  if [ "$PROJECT" = horcrux ]; then
    MATRIX=(
      "uefi-usb-auto-ext4-dhcp-openconsole|--mode uefi --media usb --flow auto --fs ext4 --console-open"
      "uefi-cdrom-tui-serial-xfs-static|--mode uefi --media cdrom --flow tui --fs xfs --static-ip 10.0.2.77"
      "uefi-usb-tui-vga-ext4|--mode uefi --media usb --flow tui-vga --fs ext4"
      "uefi-cdrom-fallback-no-answer-file|--mode uefi --media cdrom --flow fallback"
      "uefi-usb-auto-zfs-mirror-sshpw-kernel-newest|--mode uefi --media usb --flow auto --fs zfs --zfs-raid mirror --static-ip 10.0.2.99 --ssh-password-opt-in --kernel-line newest"
    )
  else
    MATRIX=(
      "uefi-usb-auto-sshpw|--mode uefi --media usb --flow auto --ssh-password-opt-in"
      "uefi-cdrom-tui-serial|--mode uefi --media cdrom --flow tui"
      "uefi-usb-tui-vga|--mode uefi --media usb --flow tui-vga"
      "uefi-cdrom-auto-openconsole|--mode uefi --media cdrom --flow auto --console-open"
      "uefi-cdrom-fallback-no-answer-file|--mode uefi --media cdrom --flow fallback"
    )
  fi
  fi
  # product-specific matrix (Patronus: ZFS default + TPM-unlock path, XFS fallback, no-TPM path): <project>/ci-matrix.sh may append to MATRIX
  # and may set GATES_ONLY_X86 entries; sourced after the shared defaults so both products keep one runner.
  [ -f "$HERE/../project/ci-matrix.sh" ] && . "$HERE/../project/ci-matrix.sh"
  if [ -n "$VARIANT" ]; then
    # the variant adds a desktop on top of the same installer: the server matrix is run in its short form (BIOS+CD ext4, UEFI+USB ZFS mirror)
    # and the variant's own test below does the rest
    MATRIX=(
      "bios-cdrom-auto-ext4-dhcp-openconsole|--mode bios --media cdrom --flow auto --fs ext4 --console-open --restarts 1"
      "uefi-usb-auto-zfs-mirror-sshpw|--mode uefi --media usb --flow auto --fs zfs --zfs-raid mirror --static-ip 10.0.2.99 --ssh-password-opt-in"
    )
    # XFCE edition: it targets small portables (4 GB tablets): the installer's own default there is XFS+LUKS, so that is the second matrix entry
    if [ "$IMG_DE" = xfce ]; then
      MATRIX=(
        "bios-cdrom-auto-ext4-dhcp-openconsole|--mode bios --media cdrom --flow auto --fs ext4 --console-open --restarts 1"
        "uefi-usb-auto-xfs-luks|--mode uefi --media usb --flow auto --fs xfs-luks --mem 3800"
      )
    fi
  fi
  # UEFI SECURE BOOT (common/boot/secureboot-sign.sh): a signed ISO is installed and its installed system booted with Secure Boot ON
  # (Microsoft keys in the firmware, the ISO's own certificate in MokList), asserting SB is on inside the guest and the signed
  # out-of-tree modules load. secureboot-test.py (below) covers the no-key refusal, the MokManager enrollment walk and SB off.
  SB_SIGNED=0
  if xorriso -osirrox on -indev "$ISO" -ls / 2>/dev/null | grep -q ENROLL_THIS_KEY_IN_MOKMANAGER.cer; then SB_SIGNED=1; fi
  if [ "$SB_SIGNED" = 1 ]; then
    if [ "$PROJECT" = horcrux ]; then sbfs="--fs zfs --zfs-raid mirror"; else sbfs="--fs zfs --zfs-raid single"; fi
    MATRIX+=("uefi-usb-auto-secureboot-mok|--mode uefi --media usb --flow auto $sbfs --secure-boot mok")
  fi
  # NO total-time limit on a test (Ron's rule: no fixed time limits on work; stop only on evidence of no progress). Every harness script runs under
  # common/stallguard.py: it stops the test only when the guest's serial log, the QEMU disk writes AND the QEMU CPU all show nothing new for a
  # whole stall window (env QEMU_STALL_SECS; default 1200 s with KVM, 2700 s under TCG), dumps the serial tail + QEMU stderr, prints
  # `[FAIL] stalled: ...` and exits 124. A slow aarch64 TCG install that keeps writing/printing/computing is never cut off.
  STALL_TCG=""
  if [ "$ARCH" = "$HOST_ARCH" ] && [ -e /dev/kvm ]; then :; else STALL_TCG="--tcg"; fi
  # TCG guests get 4 vCPUs (MTTCG spreads them over the host cores; the unsquashfs/ZFS/xz work of an install is parallel): 2 was the KVM-era default
  if [ -n "$STALL_TCG" ] && [ -z "${QEMU_SMP:-}" ]; then export QEMU_SMP=4; fi
  with_stall_guard() { python3 -u "$HERE/stallguard.py" $STALL_TCG --watch "$EVI" -- "$@"; }
  # zfs-enc-test.py under the stall guard. A run that dies by SIGKILL (rc 137: exit status of a process killed from OUTSIDE the harness, which prints
  # [FAIL] stalled / terminated and exits 124 on a stall or SIGTERM and prints a [FAIL]/FAILED STEPS line on every assertion) says nothing about the image:
  # gnome-light run 2726 (a CI build host, elastic kvm lane) lost the whole 60-min test ~27 min in, during the boot2 passphrase wait, with no [FAIL] at all, while
  # the identical hibernate/resume flow had passed 5 h earlier on the same image code. Such a kill is infrastructure (a runner/host action on the job's
  # processes): print what the job container's cgroup saw, then run the test ONCE more on a fresh disk. Assertion failures and stall kills are never retried.
  # the opt-in remote (ssh) unlock gate (zfs-enc-test.py --ssh-unlock): OpenRC images only (the module is a dracut hook module for the scripted initramfs),
  # and on x86_64 only for the headless server run (aarch64 runs under TCG)
  SSHU=""; [ "$INIT" = openrc ] && SSHU=--ssh-unlock
  SSHU_X86=""; [ "$INIT" = openrc ] && [ "$ARCH" = x86_64 ] && SSHU_X86=--ssh-unlock
  zfs_enc_run() {
    local n=$1; shift
    local attempt
    for attempt in 1 2; do
      with_stall_guard python3 -u "$HERE/zfs-enc-test.py" --iso "$ISO" --out "$EVI/$n" "$@" 2>&1 | tee "$EVI/test-$n.log" | tail -60
      rc=${PIPESTATUS[0]}
      # `| tail -60` above keeps only the end of the log, which on a hibernate/resume death is the post-mortem boot's kernel messages and
      # hides the [DIAG] lines saying HOW QEMU ended (exit status, stderr, `-d cpu_reset` dump, serial tail, guest clock after the resume;
      # runs 3963/3964 failed with those cut off). Print every [DIAG] block and [FAIL] line from the full log, uncut, in its own group.
      if [ "$rc" != 0 ] && grep -aqE '^\[(DIAG|FAIL)\]' "$EVI/test-$n.log" 2>/dev/null; then
        echo "::group::full [DIAG]/[FAIL] output of $n (rc $rc)"
        grep -a -A30 -E '^\[(DIAG|FAIL)\]' "$EVI/test-$n.log" | grep -av '^--$' | cut -c1-6000 | head -400 || true
        echo "::endgroup::"
      fi
      [ "$rc" = 137 ] || return 0
      echo "::warning::qemu-$n attempt $attempt was SIGKILLed from outside the harness (rc 137, no [FAIL] line): $(uptime | sed 's/.*load/load/'); memory.events: $(tr '\n' ' ' < /sys/fs/cgroup/memory.events 2>/dev/null) memory.peak: $(cat /sys/fs/cgroup/memory.peak 2>/dev/null)"
      rm -rf "$EVI/$n"; pkill -x qemu-system-x86_64 2>/dev/null; sleep 5
    done
    return 0
  }
  failed_list=""
  for entry in "${MATRIX[@]}"; do
    name=${entry%%|*}; args=${entry#*|}
    want "$name" || continue
    echo "::group::QEMU test $name"
    # a ZFS install under TCG needs hours (unsquashfs onto ZFS in an emulated aarch64 guest was at 41% after 85 min: patronus runs 726/747): no budget
    # to tune, the stall guard only ends a run that shows no serial/disk/CPU progress
    with_stall_guard python3 -u "$HERE/qemu-test.py" --iso "$ISO" --project "$PROJECT" --arch "$ARCH" --init "$INIT" $args --out "$EVI/$name" 2>&1 | tee "$EVI/test-$name.log" | tail -40
    rc=${PIPESTATUS[0]}
    echo "::endgroup::"
    # ONE re-run when the ONLY failed assertion is the guest's final power-off ("still running N s after confirming"): patronus run 6213
    # (uefi-usb-auto-zfs-tpm-needs-sb) stalled in the OpenRC shutdown for 300 s on the shared KVM host, while the identical power-off
    # passed in the other 9 installs of the same job and the same image. A real shutdown regression hangs every time, so the second
    # run fails the same way and the job stays red; any other failure, and a second power-off miss, is never retried or hidden.
    if [ "$rc" != 0 ] && [ "$(grep -acE '^\[FAIL\]' "$EVI/test-$name.log")" = 1 ] && grep -aqE '^\[FAIL\] console-menu-poweroff .*still running' "$EVI/test-$name.log"; then
      echo "::warning::qemu-$name: console-menu-poweroff missed once ($(grep -aE '^\[FAIL\] console-menu-poweroff' "$EVI/test-$name.log" | head -1 | cut -c1-200)); running the case once more on a fresh disk: $(uptime | sed 's/.*load/load/')"
      cp "$EVI/test-$name.log" "$EVI/test-$name.attempt1.log"
      rm -rf "$EVI/$name"
      echo "::group::QEMU test $name (second attempt)"
      with_stall_guard python3 -u "$HERE/qemu-test.py" --iso "$ISO" --project "$PROJECT" --arch "$ARCH" --init "$INIT" $args --out "$EVI/$name" 2>&1 | tee "$EVI/test-$name.log" | tail -40
      rc=${PIPESTATUS[0]}
      echo "::endgroup::"
    fi
    rm -f "$EVI/$name"/target*.qcow2 "$EVI/$name"/answers.img
    if [ "$rc" != 0 ]; then failed_list="$failed_list $name"; [ -z "$failed_step" ] && fail "qemu-$name" "$(grep -E '^\[FAIL\]' "$EVI/test-$name.log" | head -1)"; fi
  done
  if [ "$SB_SIGNED" = 1 ] && want secureboot; then
    name=secureboot
    echo "::group::QEMU test $name (Secure Boot: no key refused, MokManager enrollment, SB off)"
    with_stall_guard python3 -u "$HERE/secureboot-test.py" --iso "$ISO" --arch "$ARCH" --out "$EVI/$name" 2>&1 | tee "$EVI/test-$name.log" | tail -40
    rc=${PIPESTATUS[0]}
    if [ "$rc" != 0 ]; then
      # every [PASS]/[FAIL] line of the stage and the end of each serial log: `tail -40` above shows only the end, and a killed stage showed nothing
      grep -a -E '^\[(PASS|FAIL)\]' "$EVI/test-$name.log" | cut -c1-400 || true
      for f in "$EVI/$name"/*-serial.log; do [ -f "$f" ] && { echo "---- $(basename "$f") (last 40 lines) ----"; tail -n 40 "$f" | tr -d '\000' | cut -c1-300; }; done
    fi
    echo "::endgroup::"
    if [ "$rc" != 0 ]; then failed_list="$failed_list $name"; [ -z "$failed_step" ] && fail "qemu-$name" "$(grep -E '^\[FAIL\]' "$EVI/test-$name.log" | head -1)"; fi
  fi
  if [ "$PROJECT" = horcrux ] && [ "$IMG_DE" != server ] && [ "$ARCH" = x86_64 ] && [ "$ARCH" = "$HOST_ARCH" ] && [ -e /dev/kvm ] && want answer-stick-one-port; then
    # One-machine USB stick: install with no NIC, reboot into the encrypted
    # internal disk, remove the stick, then unlock over a hot-plugged USB NIC.
    # A second VM boots with different SMBIOS and checks answer consumption.
    name=answer-stick-one-port
    asm=""; [ "$INIT" = systemd ] && asm="--no-unlock"
    echo "::group::QEMU test $name"
    with_stall_guard python3 -u "$HERE/answer-stick-test.py" --iso "$ISO" --out "$EVI/$name" $asm 2>&1 | tee "$EVI/test-$name.log" | tail -40
    rc=${PIPESTATUS[0]}
    echo "::endgroup::"
    if [ "$rc" != 0 ]; then grep -a -E '^\[(PASS|FAIL)\]' "$EVI/test-$name.log" | cut -c1-400 || true; failed_list="$failed_list $name"; [ -z "$failed_step" ] && fail "qemu-$name" "$(grep -E '^\[FAIL\]' "$EVI/test-$name.log" | head -1)"; fi
  fi
  if { [ "$PROJECT" = horcrux ] || { [ "$PROJECT" = patronus ] && [ "$ARCH" = x86_64 ]; }; } && want grub-autoboot; then
    # (both products boot an installed system with GRUB: Horcrux ships the menu scripts in sys-apps/horcrux-core, Patronus in net-firewall/patronus;
    # Patronus aarch64 runs under TCG with no time left in the job)
    # UNATTENDED BOOT: the installed system's boot-environment menu (horcrux-be grubcfg) booted by the image's OWN GRUB + kernel under UEFI with
    # no key ever pressed: normal, no grubenv, one-shot next_entry, read-only env block, broken default (fallback), broken trial kernel, every
    # kernel broken (retry then restart), plus a control that must hang without `fallback`. A menu waiting for a key fails the run.
    # Same for installs WITHOUT boot environments (mk-* cases): the image's own grub-mkconfig + /etc/grub.d (sys-apps/horcrux-core's
    # 11_horcrux_unattended) on a staged /boot: broken newest kernel -> previous, saved/next_entry defaults, all broken -> restart,
    # submenu menus, and a stock-scripts control that must hang. --mode all (default) runs both menus.
    name=grub-autoboot
    echo "::group::QEMU test $name"
    with_stall_guard python3 -u "$HERE/grub-autoboot-test.py" --iso "$ISO" --arch "$ARCH" --mode all --out "$EVI/$name" 2>&1 | tee "$EVI/test-$name.log" | tail -40
    rc=${PIPESTATUS[0]}
    echo "::endgroup::"
    if [ "$rc" != 0 ]; then failed_list="$failed_list $name"; [ -z "$failed_step" ] && fail "qemu-$name" "$(grep -E '^\[FAIL\]' "$EVI/test-$name.log" | head -1)"; fi
  fi
  if [ "$IMG_DE" != server ] && [ "$ARCH" = x86_64 ] && want zfs-enc-desktop-hibernate; then
    # encrypted ZFS desktop: passphrase on a USB keyboard at the VGA prompt, GDM greeter ASSERTED on the VGA console, boot-environment
    # rollback, then the portable hibernate flow (one passphrase, hibernate, power off, boot, resume: marker + process survive, scrub clean)
    name=zfs-enc-desktop-hibernate
    echo "::group::QEMU test $name"
    zfs_enc_run "$name" --desktop --hibernate --public $SSHU
    echo "::endgroup::"
    rm -f "$EVI/$name"/target*.qcow2 "$EVI/$name"/answers.img
    if [ "$rc" != 0 ]; then failed_list="$failed_list $name"; [ -z "$failed_step" ] && fail "qemu-$name" "$(grep -E '^\[FAIL\]' "$EVI/test-$name.log" | head -1)"; fi
  fi
  if [ "$IMG_DE" = xfce ] && [ "$ARCH" = x86_64 ] && want luks-desktop-xfce; then
    if true; then
      # the portable XFS-on-LUKS2 desktop (what a 4 GB tablet gets): passphrase at boot #1 (serial) and #2 (USB keyboard), LightDM greeter on VGA with no session,
      # encrypted swap, root LOCKED (no root password in the answer file), no account password == the disk passphrase, no autologin, emerge @world resolves.
      # --mem 3800: the RAM of the Surface Pro 1 (3.8 GB); the guest must install and run the desktop there.
      name=luks-desktop-xfce
      echo "::group::QEMU test $name"
      zfs_enc_run "$name" --desktop --fs xfs-luks --public --mem 3800 $SSHU
      echo "::endgroup::"
      rm -f "$EVI/$name"/target*.qcow2 "$EVI/$name"/answers.img
      if [ "$rc" != 0 ]; then failed_list="$failed_list $name"; [ -z "$failed_step" ] && fail "qemu-$name" "$(grep -E '^\[FAIL\]' "$EVI/test-$name.log" | head -1)"; fi
    fi
  fi
  if [ "$IMG_DE" != server ] && [ "$IMG_DE" != xfce ] && [ "$IMG_DE" != kde ] && [ "$ARCH" = x86_64 ] && [ "$ARCH" = "$HOST_ARCH" ] && [ -e /dev/kvm ] && want gnome-vm-gate; then
    # GNOME desktop VM gate (GNOME images only: it logs in through GDM's greeter; the xfce ISO has LightDM, luks-desktop-xfce; the KDE ISO has SDDM, zfs-enc-desktop-hibernate): ONE unattended install of this ISO, then the attach-mode GNOME tests on the booted system through the real GDM greeter
    # (QMP keys) and the real NetworkManager: gnome-vm-gate.py --tests (session-lifecycle: gnome-session-lifecycle-test.py --cycles 1, incl. the
    # X11 UI-scale checks of gnome-session-openrc >= 50.0-r4). Runs on every GNOME desktop ISO, OpenRC and systemd (INIT from the image name).
    name=gnome-vm-gate
    echo "::group::QEMU test $name"
    with_stall_guard python3 -u "$HERE/gnome-vm-gate.py" --iso "$ISO" --project "$PROJECT" --init "$INIT" --tests "${GNOME_VM_TESTS:-session-lifecycle}" --out "$EVI/$name" 2>&1 | tee "$EVI/test-$name.log" | tail -200
    rc=${PIPESTATUS[0]}
    echo "::endgroup::"
    rm -f "$EVI/$name"/install/target*.qcow2 "$EVI/$name"/install/answers.img
    if [ "$rc" != 0 ]; then failed_list="$failed_list $name"; [ -z "$failed_step" ] && fail "qemu-$name" "$(grep -aE '^\[FAIL\]|^RESULT gnome-vm-gate' "$EVI/test-$name.log" | head -1)"; fi
  fi
  # ONE encrypted-ZFS headless gate per architecture per night under TCG (iso-speed 2026-12-07: ~2.4 h of emulation each): the openrc image runs it (it also carries the
  # ssh-unlock gate); the systemd aarch64 image skips it. Still covered: systemd + encrypted ZFS + serial reboot on x86_64 KVM (same dracut/zfs code, nightly),
  # and arm64 boot/initramfs/ZFS-unlock on the openrc aarch64 gate; the systemd aarch64 image keeps its auto-install, ZFS-mirror, Secure Boot, grub-autoboot and boot-modes runs.
  # Set ZFS_GATE_EVERY_IMAGE=1 to run it anyway.
  if [ "$IMG_DE" = server ] && [ "$PROJECT" = horcrux ] && { [ "$INIT" = openrc ] || [ -e /dev/kvm ] || [ -n "${ZFS_GATE_EVERY_IMAGE:-}" ]; } && want server-headless-zfs-enc; then
    # HEADLESS SERVER GATE (server-first, both architectures): encrypted-ZFS answer-file install, then a REBOOT into the installed system on the SERIAL console only
    # (no VGA, no USB keyboard) with the NIC link down at boot (late network), months-off RTC on every boot, and the same regression gates as the desktop:
    # chrony steps the clock, package-contents-complete, kernel module builds, zfs module dist-kernel rule, shadow reuse, no autologin, web UI reachable,
    # no display stack installed (qlist + emerge -pv @world), nothing personal (public-forbidden.txt), first boot waits for the network and does not show crashed.
    name=server-headless-zfs-enc
    # a branch run (dispatch on a branch that is not on main yet): the installed system syncs the PUBLISHED overlay (main), which lacks the branch's
    # core packages (e.g. a systemd image + main's OpenRC-only horcrux-firstboot = openrc/sysvinit blocker in emerge @world); --overlay-dir puts them back
    ovl=""
    if [ "${GITHUB_REF_TYPE:-}" = branch ] && [ -n "${GITHUB_REF_NAME:-}" ] && [ "${GITHUB_REF_NAME}" != main ]; then ovl="--overlay-dir $(cd "$HERE/../../.." && pwd)/gentoo"; fi
    echo "::group::QEMU test $name"
    zfs_enc_run "$name" --server --public --late-network ${SERVER_LATE_NET_S:-90} $ovl $SSHU_X86
    echo "::endgroup::"
    rm -f "$EVI/$name"/target*.qcow2 "$EVI/$name"/answers.img
    if [ "$rc" != 0 ]; then failed_list="$failed_list $name"; [ -z "$failed_step" ] && fail "qemu-$name" "$(grep -E '^\[FAIL\]' "$EVI/test-$name.log" | head -1)"; fi
  fi
  if [ "$PROJECT" = horcrux ] && [ "$ARCH" = x86_64 ] && [ -e /dev/kvm ] && want machine-profile; then
    # ONE ISO, ANY MACHINE: this stock ISO + a machine profile (tests/fixtures/profiles) = the machine, from binary packages, no image build.
    # Server ISO: the generic server profile. GNOME ISO: a laptop profile on a simulated Apple T2 Mac (hardware layer + firmware read from a
    # synthetic Mac EFI partition) with the REAL T2 kernel installed from the binhost lane amd64/t2 and booted (--real-t2-kernel: no TEST-ONLY t2_kernel = skip). Install wall time is a gate (< 30 min). Branch runs bundle the branch's overlay (not published yet).
    name=machine-profile; prof=generic-server; margs=""
    if [ "$IMG_DE" = xfce ]; then prof=generic-xfce; margs="--desktop"
    elif [ "$IMG_DE" = kde ]; then prof=generic-kde; margs="--desktop"
    elif [ "$IMG_DE" != server ]; then prof=generic-desktop; margs="--desktop --fake-t2 --real-t2-kernel"; fi
    movl=""
    if [ "${GITHUB_REF_TYPE:-}" = branch ] && [ -n "${GITHUB_REF_NAME:-}" ] && [ "${GITHUB_REF_NAME}" != main ]; then movl="--dev-overlay $(cd "$HERE/../../.." && pwd)/gentoo"; fi
    echo "::group::QEMU test $name ($prof)"
    with_stall_guard python3 -u "$HERE/machine-profile-test.py" --iso "$ISO" --out "$EVI/$name" --profile "$HERE/tests/fixtures/profiles/$prof" $margs $movl 2>&1 | tee "$EVI/test-$name.log" | tail -60
    rc=${PIPESTATUS[0]}
    echo "::endgroup::"
    rm -f "$EVI/$name"/target*.qcow2 "$EVI/$name"/answers.img "$EVI/$name"/mac-esp.img
    if [ "$rc" != 0 ]; then failed_list="$failed_list $name"; [ -z "$failed_step" ] && fail "qemu-$name" "$(grep -E '^\[FAIL\]' "$EVI/test-$name.log" | head -1)"; fi
  fi
  # boot menu + rescue / forensic / live / persistence modes (UEFI + BIOS): see boot-modes-test.py
  if [ "${BOOT_MODES_TESTS:-1}" = 1 ] && [ -z "$VARIANT" ]; then
    for fw in uefi bios; do
      [ $fw = bios ] && [ "${HAS_BIOS:-1}" = 0 ] && continue
      name=boot-modes-$fw; media=usb; [ $fw = bios ] && media=cdrom
      want "$name" || continue
      echo "::group::QEMU test $name"
      with_stall_guard python3 -u "$HERE/boot-modes-test.py" --iso "$ISO" --project "$PROJECT" --arch "$ARCH" --init "$INIT" --mode $fw --media $media ${NO_MEMTEST:+--no-memtest} --out "$EVI/$name" 2>&1 | tee "$EVI/test-$name.log" | tail -40
      rc=${PIPESTATUS[0]}
      echo "::endgroup::"
      rm -f "$EVI/$name"/*.raw "$EVI/$name"/*.qcow2 "$EVI/$name"/install/target*.qcow2 "$EVI/$name"/install/answers.img
      if [ "$rc" != 0 ]; then failed_list="$failed_list $name"; [ -z "$failed_step" ] && fail "qemu-$name" "$(grep -E '^\[FAIL\]' "$EVI/test-$name.log" | head -1)"; fi
    done
  fi
  # Product gates beyond the shared QEMU matrix (e.g. a vmtest scenario driving the installed system): <project>/ci-gates.sh is SOURCED here with
  # $ISO, $EVI, $HERE, $PROJECT, $ARCH, with_stall_guard, failed_list and fail() in scope; it appends a failing gate to failed_list and calls fail like
  # the matrix loop above. Horcrux has none.
  if [ -f "$HERE/../project/ci-gates.sh" ] && [ -z "$VARIANT" ] && want ci-gates; then . "$HERE/../project/ci-gates.sh"; fi
  TEST_S=$(( $(date +%s)-t ))
}
if [ "$result" = pass ] && [ -n "$ISO" ]; then
  case $PHASE in
    all) PLANNING=0; run_tests ;;
    test|publish)
      PLANNING=1; : > "$PLAN"; run_tests >/dev/null 2>&1; PLANNING=0; TEST_S=0
      if [ "$PHASE" = test ]; then
        si=${SHARD%/*}; sn=${SHARD#*/}
        case "$si$sn" in ''|*[!0-9]*) fail shard "SHARD=i/N required for PHASE=test (got '$SHARD')" ;; esac
        if [ "$result" = pass ]; then
          MYTESTS=$(LC_ALL=C sort -rn "$PLAN" | awk -v i="$si" -v n="$sn" '{ b=1; for (k=2;k<=n;k++) if (load[k]<load[b]) b=k; load[b]+=$1; if (b==i) printf "%s ", $2 }')
          echo "shard $SHARD of $(wc -l < "$PLAN") planned tests (est. min): ${MYTESTS:-none}"
          run_tests
        fi
      fi ;;
  esac
fi
[ "$PHASE" != test ] || phase_done "t${SHARD%/*}"
# SBOM (CycloneDX JSON) of the TESTED image: the Portage package database read back out of the ISO's own squashfs, plus every Rust
# package of Cargo.lock (licenses from `cargo metadata`, run in a throwaway rust container; best effort: without it the Rust
# components carry name/version/sha256 only). Published next to the ISO and signed (publish-github.sh); no SBOM = no publish.
# PHASE=publish: merge what the build job and every test shard reported. A green publish needs ALL phases present and green AND every test of the
# plan (re-derived here from the ISO) to have been run by some shard: a shard that never reported or a test that no shard picked up fails the run.
if [ "$PHASE" = publish ]; then
  echo "::group::merge phase results"
  mkdir -p "$OUT/phases"
  for d in "$PARTS"/*/; do
    [ -d "$d" ] || continue
    for t in "$d"evidence-*.tgz; do [ -f "$t" ] && tar xzf "$t" -C "$EVI"; done
    for j in "$d"phase-*.json; do [ -f "$j" ] && cp "$j" "$OUT/phases/"; done
  done
  agg=$(python3 - "$OUT/phases" "${EXPECT_SHARDS:-0}" "$PLAN" "${ISO:+plan}" <<'PY'
import glob, json, os, sys
d, n, plan, have_plan = sys.argv[1], int(sys.argv[2]), sys.argv[3], sys.argv[4]
ph = {}
for f in glob.glob(d + "/phase-*.json"):
    j = json.load(open(f)); ph[j["phase"]] = j
bad = []
if "build" not in ph: bad.append(("build", "the build job reported nothing (runner lost or job cancelled)"))
for k in range(1, n + 1):
    if "t%d" % k not in ph: bad.append(("qemu-shard-%d" % k, "test shard %d/%d reported nothing (runner lost or job cancelled)" % (k, n)))
for name in sorted(ph):
    j = ph[name]
    if j["result"] != "pass": bad.append((j["failed_step"] or name, j["summary"] or ("phase %s failed" % name)))
if have_plan and os.path.exists(plan) and not bad:
    planned = {l.split()[1] for l in open(plan) if l.strip()}
    ran = set(); [ran.update(j["ran"]) for j in ph.values()]
    miss = sorted(planned - ran)
    if miss: bad.append(("coverage", "planned tests no shard ran: " + " ".join(miss)))
b = ph.get("build", {}).get("build_s", 0)
t = max([j.get("test_s", 0) for j in ph.values()] or [0])
print("BUILD_S=%d TEST_S=%d" % (b, t))
for step, msg in bad: print("FAIL\t%s\t%s" % (step, msg.replace("\n", " ")))
PY
)
  echo "$agg" | cut -c1-300
  eval "$(echo "$agg" | grep -E '^BUILD_S=')"
  while IFS=$'\t' read -r _ step msg; do [ -n "$step" ] && { [ "$result" = pass ] && fail "$step" "$msg"; }; done < <(echo "$agg" | grep -P '^FAIL\t')
  echo "::endgroup::"
fi
SBOM_FILE=""
if [ "$result" = pass ] && in_phase publish; then
  echo "::group::SBOM"
  REPO_ROOT=$(cd "$HERE/../../.." && pwd)
  SBOM_FILE=$OUT/$(basename "$ISO" .iso).cdx.json
  meta=$OUT/cargo-metadata.json; lock=$REPO_ROOT/Cargo.lock; gen_lock=""; rm -f "$meta"
  # A workspace may gitignore Cargo.lock (Patronus does): the container then resolves one the same way the image build does and
  # hands it back with the metadata, as a tar stream (no bind mounts: the runner's docker may be a different filesystem).
  sbomx=$OUT/sbom-cargo; rm -rf "$sbomx"; mkdir -p "$sbomx"
  if command -v docker >/dev/null && ( cd "$REPO_ROOT" && git archive --format=tar HEAD ) | timeout 900 docker run --rm -i -v live-iso-sbom-cargo:/usr/local/cargo/registry \
       rust:1-bookworm sh -c 'mkdir -p /s && cd /s && tar xf - && { [ -f Cargo.lock ] || cargo generate-lockfile >&2; } && cargo metadata --format-version 1 --locked > /tmp/meta.json && tar cf - -C /tmp meta.json -C /s Cargo.lock' 2> "$EVI/cargo-metadata.log" | tar xf - -C "$sbomx" \
     && [ -s "$sbomx/meta.json" ]; then
    mv "$sbomx/meta.json" "$meta"; [ -f "$lock" ] || { lock=$sbomx/Cargo.lock; gen_lock=1; }
    echo "cargo metadata: $(stat -c %s "$meta") bytes${gen_lock:+ (Cargo.lock generated: not tracked in this repo)}"
  else echo "::warning::cargo metadata failed (Rust components listed without licenses): $(tail -n 2 "$EVI/cargo-metadata.log" 2>/dev/null | tr '\n' ' ')"; rm -f "$meta"; fi
  margs=(); [ -s "$meta" ] && margs=(--cargo-metadata "$meta")
  python3 "$HERE/sbom.py" --from-iso "$ISO" --cargo-lock "$lock" "${margs[@]}" \
      --name "$(basename "$ISO" .iso)" --version "$sha" --project "$PROJECT" -o "$SBOM_FILE" 2>&1 | tee "$EVI/sbom.log" | tail -3
  [ "${PIPESTATUS[0]}" = 0 ] && [ -s "$SBOM_FILE" ] || fail sbom "SBOM generation failed: $(tail -n 1 "$EVI/sbom.log" | cut -c1-200)"
  rm -rf "$meta" "$sbomx"
  echo "::endgroup::"
fi
ACCEL=KVM; [ -e /dev/kvm ] && [ "$ARCH" = "$HOST_ARCH" ] || ACCEL="TCG emulation, no KVM"
[ "$result" = pass ] && summary="PASS ($ARCH, QEMU $ACCEL): ${#MATRIX[@]} QEMU runs (boot, install, reboot; $([ "$ARCH" = x86_64 ] && echo 'UEFI+USB, BIOS+CD; answer-file, serial TUI, VGA TUI, graphical installer driven by keyboard + pointer + AT-SPI, no-answer-file fallback' || echo 'UEFI, USB + optical; answer-file, serial TUI, VGA TUI, graphical installer driven by keyboard + pointer + AT-SPI, no-answer-file fallback')) - installed system refuses password root SSH, accepts the key, serves the web UI on the chosen IP (build ${BUILD_S}s, test ${TEST_S}s)"

# evidence bundle (serial logs, screenshots, result.json - small)
( cd "$EVI" && tar czf "$OUT/$PROJECT-$VPFX$suffix-$ARCH-test-evidence.tgz" --exclude='target*.qcow2' --exclude='*.fd' --exclude='*.qmp' --exclude=test_key . )
CHG_F="$HERE/overlay/usr/share/live-installer/IMAGE-CHANGES.txt"
if [ ! -s "$CHG_F" ]; then      # test / publish jobs are other checkouts than the build job: compute the same list again
  git fetch -q --unshallow 2>/dev/null || true
  CHG_F="$OUT/IMAGE-CHANGES.txt"; python3 "$HERE/../../../ci/iso-plan.py" changes --id "$IMG_ID" --out "$CHG_F" ${ISO_URGENT:+--urgent "$ISO_URGENT"} 2>/dev/null || : > "$CHG_F"
fi
cat > "$OUT/status.json" <<JSON
{"project":"$PROJECT","arch":"$ARCH","mode":"$mode","variant":"$VARIANT","image":"$IMG","image_id":"$IMG_ID","result":"$result","failed_step":"$failed_step","summary":$(python3 -c 'import json,sys;print(json.dumps(sys.argv[1]))' "$summary"),"sha":"$sha","run_id":"${GITHUB_RUN_ID:-manual}","run_url":"${GITHUB_SERVER_URL:-}/${GITHUB_REPOSITORY:-}/actions/runs/${GITHUB_RUN_ID:-0}","time":"$(date -u +%FT%TZ)","build_seconds":$BUILD_S,"test_seconds":$TEST_S,"changes":$(python3 -c 'import json,sys
try: print(json.dumps(open(sys.argv[1]).read()[:6000]))
except OSError: print(json.dumps(""))' "$CHG_F")}
JSON
cat "$OUT/status.json"

# Delivery is the public GitHub release (the product site 302-redirects its stable download URLs there); the ISO is NEVER uploaded to
# Forgejo (owner rule: no downloads/assets on Forgejo). Forgejo only gets the machine-readable status marker (publish.sh status).
# A GitHub publish failure is a real failure of the daily (nothing was delivered), recorded as failed_step=publish.
gh_note=""
if [ -n "${FORGEJO_TOKEN:-}" ] && [ "$result" = pass ]; then
  if [ -z "${GH_RELEASE_TOKEN:-}" ]; then
    fail publish "GH_RELEASE_TOKEN is not set: the ISO cannot be delivered (the GitHub release is the only download location)"
  elif [ -z "${RELEASE_SIGNING_KEY:-}" ]; then
    fail publish "RELEASE_SIGNING_KEY is not set: unsigned images are never published (repo Actions secret)"
  elif [ "$ARCH" = x86_64 ] && [ "${SB_SIGNED:-0}" != 1 ]; then
    fail publish "the ISO has no Secure Boot chain (SECUREBOOT_SIGNING_KEY repo secret missing?): the download pages promise Secure Boot support"
  elif SBOM=$SBOM_FILE bash "$HERE/publish-github.sh" "$mode" "$PROJECT" "$ISO" "$OUT/$PROJECT-$VPFX$suffix-$ARCH-test-evidence.tgz" "$OUT/status.json"; then
    gh_note="GitHub release updated."
  else
    fail publish "GitHub release publish failed (see the job log)"
  fi
  if [ "$result" != pass ]; then
    python3 - "$OUT/status.json" "$failed_step" "$summary" <<'PY' || true
import json, sys
d = json.load(open(sys.argv[1])); d.update(result="fail", failed_step=sys.argv[2], summary=sys.argv[3]); json.dump(d, open(sys.argv[1], "w"))
PY
  fi
fi
if [ -n "${FORGEJO_TOKEN:-}" ] && [ "$mode" = daily ]; then
  bash "$HERE/publish.sh" status "$PROJECT" "" "" "$OUT/status.json" || true
fi
{ echo "### $PROJECT $mode ISO: $result"; echo "$summary"; [ -z "$gh_note" ] || echo "$gh_note"; } >> "${GITHUB_STEP_SUMMARY:-/dev/null}"
# docker hygiene on the shared host (build.sh already removed this build's containers/images; keep the BuildKit cache)
docker image prune -f >/dev/null 2>&1 || true
# honest run status: red when anything failed (the status marker above is already written)
if [ "$result" != pass ]; then echo "::error::Live ISO $mode ($IMG-$ARCH) FAILED at $failed_step: $summary"; exit 1; fi
exit 0
