#!/bin/bash
# ci-build.sh OUTDIR        (any docker host or the CI job container: no bind mounts, files move as tar streams)
#   1. toolbox image (Dockerfile; pinned stage3 + Portage snapshot)
#   2. iPXE built TWICE from the pinned commit in two fresh containers: every binary must be byte-identical (reproducible)
#   3. sign + assemble (mk-stub-image.sh): SECUREBOOT_SIGNING_KEY from the environment (CI secret) or, with STUB_TEST_KEY=1 and no
#      key, a throw-away key made here (test-only: OUTDIR/TEST-SIGNED marker, never published)
#   4. checks: sbverify of both signed iPXE binaries against the certificate used; with the signature removed (sbattach) each is
#      byte-identical to the reproducible unsigned build; the unsigned stub image is identical across two assemblies; the stub
#      image's FAT volume is HXNETSTUB, holds exactly the expected files and is < 50 MB
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd); REPO=$(cd "$HERE/../.." && pwd)
OUT=${1:?usage: ci-build.sh OUTDIR}; mkdir -p "$OUT"; OUT=$(cd "$OUT" && pwd)
IMG=${STUB_TOOLS_IMAGE:-hx-netinstall-stub-tools:ci}
log() { echo "== ci-build: $*"; }
log "toolbox image $IMG"
(cd "$REPO" && tar cf - tools/netinstall-stub build/live-iso/common/arch/x86_64.binrepos.conf build/live-iso/common/portage/make.conf \
    build/live-iso/common/boot/secureboot/signing.crt) | docker build -q -f tools/netinstall-stub/Dockerfile -t "$IMG" - >/dev/null 2>"$OUT/toolbox-build.err" \
  || { echo "ci-build: toolbox image build FAILED:" >&2; tail -c 6000 "$OUT/toolbox-build.err" >&2; exit 1; }
for r in a b; do
  log "iPXE build $r"
  docker run --rm -e TEST_APPS=1 "$IMG" bash -c 'bash /opt/hx-stub/tools/netinstall-stub/build-ipxe.sh /o >&2 && tar -C /o --exclude=.src -cf - .' > "$OUT/bin-$r.tar"
  rm -rf "$OUT/bin-$r"; mkdir -p "$OUT/bin-$r"; tar -C "$OUT/bin-$r" -xf "$OUT/bin-$r.tar"; rm -f "$OUT/bin-$r.tar"
done
for b in ipxe.efi snponly.efi undionly.kpxe ipxe.lkrn; do
  cmp -s "$OUT/bin-a/$b" "$OUT/bin-b/$b" || { echo "ci-build: NOT REPRODUCIBLE: $b differs between two builds of the same pin" >&2; exit 1; }
done
log "iPXE reproducible: $(cd "$OUT/bin-a" && sha256sum ipxe.efi snponly.efi undionly.kpxe ipxe.lkrn | awk '{printf "%s=%s ", $2, substr($1,1,16)}')"
KEYENV=()
if [ -n "${SECUREBOOT_SIGNING_KEY:-}" ]; then
  KEYENV=(-e SECUREBOOT_SIGNING_KEY)
  log "signing with the project Secure Boot key"
elif [ "${STUB_TEST_KEY:-0}" = 1 ]; then
  T=$(mktemp -d); chmod 700 "$T"
  openssl req -new -x509 -newkey rsa:2048 -nodes -days 7 -subj "/CN=Horcrux netinstall stub TEST key (CI throw-away)/" -keyout "$T/key.pem" -out "$OUT/test-cert.pem" 2>/dev/null
  export SECUREBOOT_SIGNING_KEY; SECUREBOOT_SIGNING_KEY=$(cat "$T/key.pem"); rm -rf "$T"
  export SECUREBOOT_CERT; SECUREBOOT_CERT=$(cat "$OUT/test-cert.pem")
  KEYENV=(-e SECUREBOOT_SIGNING_KEY -e SECUREBOOT_CERT)
  touch "$OUT/TEST-SIGNED"
  log "no project key: signing with a THROW-AWAY test key (artifacts are test-only)"
else
  log "no key: unsigned stub"
fi
for r in 1 2; do
  log "assemble $r"
  tar -C "$OUT/bin-a" -cf - . | docker run --rm -i "${KEYENV[@]}" "$IMG" bash -c '
    set -e; mkdir -p /b && tar -C /b -xf -
    if [ -n "${SECUREBOOT_CERT:-}" ]; then printf "%s\n" "$SECUREBOOT_CERT" > /tmp/cert.pem; export SECUREBOOT_CERT_FILE=/tmp/cert.pem; fi
    bash /opt/hx-stub/tools/netinstall-stub/mk-stub-image.sh /b /o >&2
    C=${SECUREBOOT_CERT_FILE:-/opt/hx-stub/build/live-iso/common/boot/secureboot/signing.crt}
    mkdir -p /o/chk && tar -C /o/chk -xf /o/horcrux-netinstall-boot-x86_64.tar
    if grep -q "^signed=yes" /o/BUILDINFO; then
      for f in grubx64.efi ipxe.efi; do sbverify --cert "$C" /o/chk/$f >&2; done
      sbattach --remove /o/chk/grubx64.efi >&2; sbattach --remove /o/chk/ipxe.efi >&2
      python3 /opt/hx-stub/tools/netinstall-stub/tests/pe_same.py /o/chk/grubx64.efi /b/snponly.efi && python3 /opt/hx-stub/tools/netinstall-stub/tests/pe_same.py /o/chk/ipxe.efi /b/ipxe.efi
    fi
    mdir -i /o/horcrux-netinstall-stub.img@@1M -/ -a -b :: | sort > /o/stub-files.txt
    rm -rf /o/chk; tar -C /o -cf - .' > "$OUT/asm-$r.tar"
  rm -rf "$OUT/asm-$r"; mkdir -p "$OUT/asm-$r"; tar -C "$OUT/asm-$r" -xf "$OUT/asm-$r.tar"; rm -f "$OUT/asm-$r.tar"
done
cmp -s "$OUT/asm-1/unsigned-stub.img" "$OUT/asm-2/unsigned-stub.img" || { echo "ci-build: NOT REPRODUCIBLE: the unsigned stub image differs between two assemblies" >&2; exit 1; }
log "unsigned stub image reproducible: $(sha256sum "$OUT/asm-1/unsigned-stub.img" | cut -c1-16)"
tar -C "$OUT/bin-a/test" -cf - . | docker run --rm -i "$IMG" bash -c 'set -e; mkdir -p /b && tar -C /b -xf - && bash /opt/hx-stub/tools/netinstall-stub/tests/mk-test-disks.sh /b /t >&2 && tar -C /t -cf - .' > "$OUT/td.tar"
rm -rf "$OUT/testdisks"; mkdir -p "$OUT/testdisks"; tar -C "$OUT/testdisks" -xf "$OUT/td.tar"; rm -f "$OUT/td.tar"
mv "$OUT/asm-1" "$OUT/dist"; rm -rf "$OUT/asm-2" "$OUT/bin-b"; mv "$OUT/bin-a" "$OUT/bin"
python3 "$HERE/tests/check_image.py" "$OUT/dist/horcrux-netinstall-stub.img" "$OUT/dist/stub-files.txt"
log "done: $(ls "$OUT/dist" | tr '\n' ' ')"
