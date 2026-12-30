#!/usr/bin/env bash
# Build every package format of the workspace version for real and let the TARGET's own tool read it (2026-12-28: Cargo.toml says
# 0.2.0-dev, and every format has its own rules). Run on a Docker host (rw-man-03), one capped container per stage, own names only:
#   ci/proof-version-formats.sh STAGE...      STAGE = pkgs msi drivers update sbom apple   (default: all but drivers)
# The chain proved in each: the last published release 0.1.5 -> the dev line 0.2.0-dev -> the release 0.2.0 (every step must count as an
# update for that tool). Prints "ok - ..." / "FAIL - ..." lines; exit 1 on any FAIL. Output files go to $PROOF_OUT (default /tmp/vfall-out).
set -uo pipefail
cd "$(dirname "$0")/.."
SRC=$PWD; OUT=${PROOF_OUT:-/tmp/vfall-out}; mkdir -p "$OUT"; chmod 777 "$OUT"
CAP=(--memory=3g --memory-swap=3g --cpus=2)
CHAIN="0.1.5 0.2.0-dev 0.2.0"
fail=0
ctr() { local n=$1; shift; docker run --rm --name "vfall-$n-$$" "${CAP[@]}" "$@"; }
clean() { docker run --rm --name "vfall-clean-$$" -v "$OUT:/o" alpine rm -rf "/o/$1" && mkdir -p "$OUT/$1" && chmod 777 "$OUT/$1"; }   # the files of a container are root's
say() { echo "$*"; case "$1" in FAIL*) fail=1;; esac; }

stage_pkgs() {
  clean pkgs
  # one real build of the package set per version of the chain (nfpm, the repo's own script; the agent binary is a stand-in file)
  ctr pkgs -v "$SRC:/src:ro" -v "$OUT/pkgs:/out" debian:trixie bash -ec '
    apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq python3 curl ca-certificates git zstd >/dev/null
    mkdir /w && cp -a /src/. /w/ && cd /w && git config --global --add safe.directory "*" && rm -rf .git && git init -q && git add -A
    printf "#!/bin/sh\necho usage: horcrux-guest-agent --port PORT\n" > /agent; chmod +x /agent
    for v in '"$CHAIN"'; do
      python3 -I ci/relkit.py set-version $v >/dev/null
      LINUX_AGENT=/agent HX_PKG_FORMATS="deb rpm apk archlinux" OUT_DIR=/out/$v bash ci/build-guest-tools-pkgs.sh >/dev/null
    done
    chmod -R a+rX /out' || { say "FAIL - pkgs: build"; return; }
  # deb: dpkg reads the version and orders the chain, and installs it in order
  ctr deb -v "$OUT/pkgs:/p:ro" debian:trixie bash -ec '
    for v in '"$CHAIN"'; do dpkg-deb -f /p/$v/linux/x86_64/horcrux-guest-tools.deb Version; done | tee /tmp/dv
    prev=""; for v in '"$CHAIN"'; do
      f=/p/$v/linux/x86_64/horcrux-guest-tools.deb; cur=$(dpkg-deb -f $f Version)
      [ -z "$prev" ] || dpkg --compare-versions "$cur" gt "$prev" || { echo "dpkg: $cur is not newer than $prev"; exit 1; }
      dpkg -i --force-depends $f >/dev/null 2>&1; [ "$(dpkg-query -W -f="\${Version}" horcrux-guest-tools)" = "$cur" ] || { echo "dpkg did not install $cur"; exit 1; }
      prev=$cur
    done
    dpkg --compare-versions 0.2.0~dev lt 0.2.0 && ! dpkg --compare-versions 0.2.0-dev lt 0.2.0 && echo "(0.2.0-dev as a deb version would sort above 0.2.0)"' \
    && say "ok - deb: dpkg orders and installs 0.1.5 < 0.2.0~dev < 0.2.0" || say "FAIL - deb"
  ctr rpm -v "$OUT/pkgs:/p:ro" fedora:latest bash -ec '
    dnf -y -q install python3-rpm >/dev/null 2>&1
    for v in '"$CHAIN"'; do rpm -qp --qf "%{VERSION}-%{RELEASE}\n" /p/$v/linux/x86_64/horcrux-guest-tools.rpm; done
    rpm -i --nodeps --nosignature /p/0.1.5/linux/x86_64/horcrux-guest-tools.rpm
    rpm -U --nodeps --nosignature /p/0.2.0-dev/linux/x86_64/horcrux-guest-tools.rpm; rpm -q --qf "installed %{VERSION}\n" horcrux-guest-tools
    rpm -U --nodeps --nosignature /p/0.2.0/linux/x86_64/horcrux-guest-tools.rpm; rpm -q --qf "installed %{VERSION}\n" horcrux-guest-tools
    [ "$(rpm -q --qf %{VERSION} horcrux-guest-tools)" = 0.2.0 ]
    ! rpm -U --nodeps --nosignature /p/0.2.0-dev/linux/x86_64/horcrux-guest-tools.rpm 2>/dev/null   # a downgrade is refused: the order is real' \
    && say "ok - rpm: rpm -U takes 0.1.5 -> 0.2.0~dev -> 0.2.0 and refuses the way back" || say "FAIL - rpm"
  ctr apk -v "$OUT/pkgs:/p:ro" alpine:latest sh -ec '
    for v in '"$CHAIN"'; do tar -xzOf /p/$v/linux/x86_64/horcrux-guest-tools.apk .PKGINFO 2>/dev/null | grep "^pkgver"; done
    a=$(tar -xzOf /p/0.1.5/linux/x86_64/horcrux-guest-tools.apk .PKGINFO 2>/dev/null | sed -n "s/^pkgver = //p")
    b=$(tar -xzOf /p/0.2.0-dev/linux/x86_64/horcrux-guest-tools.apk .PKGINFO 2>/dev/null | sed -n "s/^pkgver = //p")
    c=$(tar -xzOf /p/0.2.0/linux/x86_64/horcrux-guest-tools.apk .PKGINFO 2>/dev/null | sed -n "s/^pkgver = //p")
    [ "$(apk version -t $a $b)" = "<" ] && [ "$(apk version -t $b $c)" = "<" ] && echo "apk: $a < $b < $c"
    apk add -q --allow-untrusted --no-cache ffmpeg /p/0.2.0-dev/linux/x86_64/horcrux-guest-tools.apk && apk info -v horcrux-guest-tools' \
    && say "ok - apk: apk version -t orders 0.1.5 < 0.2.0_pre < 0.2.0 and the package installs" || say "FAIL - apk"
  ctr pacman -v "$OUT/pkgs:/p:ro" archlinux:latest bash -ec '
    for v in '"$CHAIN"'; do pacman -Qip /p/$v/linux/x86_64/horcrux-guest-tools.pkg.tar.zst | sed -n "s/^Version *: //p"; done
    a=$(pacman -Qip /p/0.1.5/linux/x86_64/horcrux-guest-tools.pkg.tar.zst | sed -n "s/^Version *: //p")
    b=$(pacman -Qip /p/0.2.0-dev/linux/x86_64/horcrux-guest-tools.pkg.tar.zst | sed -n "s/^Version *: //p")
    c=$(pacman -Qip /p/0.2.0/linux/x86_64/horcrux-guest-tools.pkg.tar.zst | sed -n "s/^Version *: //p")
    echo "vercmp $a $b = $(vercmp $a $b), $b $c = $(vercmp $b $c)"; vercmp 0.2.0.dev-1 0.2.0-1 | sed "s/^/(for the record: 0.2.0.dev vs 0.2.0 = /;s/$/: the dotted form would sort ABOVE the release)/"
    [ "$(vercmp $a $b)" = -1 ] && [ "$(vercmp $b $c)" = -1 ]' \
    && say "ok - pacman: vercmp orders 0.1.5 < 0.2.0dev < 0.2.0" || say "FAIL - pacman"
  # the repo's own install test (real Debian, Fedora, Alpine installs of the dev build)
  if PKG_DIR="$OUT/pkgs/0.2.0-dev/linux/x86_64" bash ci/test-guest-tools-pkgs.sh; then say "ok - ci/test-guest-tools-pkgs.sh installs the dev build in debian, fedora, alpine"; else say "FAIL - ci/test-guest-tools-pkgs.sh"; fi
}

stage_msi() {
  clean msi
  ctr msi -v "$SRC:/src:ro" -v "$OUT/msi:/out" debian:trixie bash -ec '
    apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq python3 msitools wixl git >/dev/null
    mkdir /w && cp -a /src/. /w/ && cd /w && git config --global --add safe.directory "*" && rm -rf .git && git init -q && git add -A
    for v in '"$CHAIN"'; do
      python3 -I ci/relkit.py set-version $v >/dev/null
      mkdir -p target/x86_64-pc-windows-gnu/release dr/hxidd dr/hxpad; echo MZ > target/x86_64-pc-windows-gnu/release/horcrux-guest-agent.exe
      for d in hxidd hxpad; do echo MZ > dr/$d/$d.dll; sed "s/@DRIVERVER@/$(python3 -I ci/relkit.py format driver)/" crates/horcrux-guest-tools/drivers/windows/$d/$d.inf > dr/$d/$d.inf; done
      SKIP_BUILD=1 STRIP=true DRIVERS_DIR=dr OUT_DIR=/out/$v bash ci/build-guest-tools-msi.sh
    done
    chmod -R a+rX /out' || { say "FAIL - msi: build"; return; }
  ctr msi2 -v "$OUT/msi:/m:ro" -v "$SRC/ci:/ci:ro" debian:trixie bash -ec '
    apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq python3 msitools wixl >/dev/null
    python3 -I /ci/proof-msi-upgrade.py /m 0.1.5 0.2.0-dev 0.2.0' \
    && say "ok - msi: msiinfo reads numeric ProductVersions, and the Upgrade table of each MSI finds the previous one" || say "FAIL - msi"
}

stage_drivers() {
  clean drv
  ctr drv --memory=6g --memory-swap=6g -v "$SRC:/src:ro" -v "$OUT/drv:/out" -v vfall-wdk:/kit debian:trixie bash -ec '
    apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq python3 curl ca-certificates unzip clang lld git llvm >/dev/null
    mkdir /w && cp -a /src/. /w/ && cd /w && git config --global --add safe.directory "*" && rm -rf .git && git init -q && git add -A
    for v in '"$CHAIN"'; do
      python3 -I ci/relkit.py set-version $v >/dev/null
      KIT_DIR=/kit OUT_DIR=/out/$v bash ci/build-guest-drivers.sh 2>&1 | tail -3
    done
    chmod -R a+rX /out' || { say "FAIL - drivers: build"; return; }
  python3 -I ci/proof-driver-inf.py "$OUT/drv" 0.1.5 0.2.0-dev 0.2.0 && say "ok - drivers: real INFs carry DriverVer a.b.c.d (four 16-bit numbers) in increasing order (real clang+WDK build of the DLLs)" || say "FAIL - drivers"
  docker volume rm vfall-wdk >/dev/null 2>&1
}

stage_update() {
  # the version order every update check uses, against real Portage: relkit, horcrux-update-policy, horcrux-wait-binary and the Rust vercmp
  # of the API (extracted from the source file, not copied)
  mkdir -p "$OUT/rs"; { echo 'use std::cmp::Ordering;'; sed -n '/^fn split_rev/,/^\/\/\/ `major.minor`/p' crates/horcrux-api-handlers/src/handlers/system_admin/portage_tree.rs | sed '$d'
    echo 'fn main() { let mut a = std::env::args().skip(1); let (x, y) = (a.next().unwrap(), a.next().unwrap()); println!("{}", match vercmp(&x, &y) { Ordering::Less => -1, Ordering::Equal => 0, Ordering::Greater => 1 }); }'; } > "$OUT/rs/vc.rs"
  chmod 777 "$OUT/rs"; ctr rustc -v "$OUT/rs:/rs" rust:1-bookworm rustc -O --edition 2021 -o /rs/vc /rs/vc.rs || { say "FAIL - update order: the Rust vercmp does not compile"; return; }
  ctr update -v "$SRC:/src:ro" -v "$OUT/rs:/rs" gentoo/stage3:latest bash -ec '
    python3 -c "import portage;print(\"portage\", portage.VERSION)"
    cd /src && python3 -I ci/proof-update-order.py /rs/vc' \
    && say "ok - update order: every update check agrees with Portage on the build chain" || say "FAIL - update order"
}

stage_sbom() {
  ctr sbom -v "$SRC:/src:ro" python:3.12-slim bash -ec '
    pip install -q cyclonedx-python-lib[json-validation] packageurl-python >/dev/null 2>&1
    d=/t/root/var/db/pkg/app-emulation/horcrux-bin-0.2.0_pre202612281330; mkdir -p $d && echo horcrux-bin > $d/PN && echo 0.2.0_pre202612281330 > $d/PVR && echo 0 > $d/SLOT && echo horcrux > $d/repository && python3 /src/build/live-iso/common/sbom.py --root /t/root --cargo-lock /src/Cargo.lock --name proof --version 0000000 --project horcrux -o /t/b.json 2>&1 | tail -2
    python3 -I /src/ci/proof-sbom.py /t/b.json /src/Cargo.lock' \
    && say "ok - sbom: the CycloneDX 1.5 document with the 0.2.0-dev crates validates and every purl parses" || say "FAIL - sbom"
}

stage_apple() {
  python3 -I ci/proof-apple.py && say "ok - apple: plist version fields are plain numbers for the console client and the iOS marketing version" || say "FAIL - apple"
}

stages=("$@"); [ ${#stages[@]} -gt 0 ] || stages=(pkgs msi update sbom apple)
for s in "${stages[@]}"; do echo "=== $s"; "stage_$s"; done
[ $fail = 0 ] && echo "PROOF OK" || { echo "PROOF FAILED"; exit 1; }
