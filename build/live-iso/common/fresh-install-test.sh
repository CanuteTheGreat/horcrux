#!/usr/bin/env bash
# fresh-install-test.sh <product> <image-id> [workdir]    e.g. horcrux server-openrc-x86_64
# The cheap DAILY test of what a user gets (Ron 2026-12-26: images are rebuilt weekly, packages daily): take the EXISTING published image (the public
# GitHub `daily` release asset, signature + sha256 checked), install it in QEMU with a network, let the installation fetch today's packages (or, for an
# image whose installer predates the update stage, one binary-only emerge in the guest), then run the short boot + login tests (qemu-test.py:
# answer-file install, reboot, key login, no password root SSH, web UI, services after a restart) and prove nothing is pending and nothing was compiled.
# No build, no publish, no marker: a red result is printed and the exit code says so. Needs /dev/kvm (x86_64), qemu, curl, gpg, python3.
set -u
PRODUCT=${1:?product}; ID=${2:?image id}; W=${3:-$(mktemp -d)}
HERE=$(cd "$(dirname "$0")" && pwd)
ARCH=${ID##*-}; INIT=$(printf '%s' "$ID" | sed -E 's/.*-(openrc|systemd)-[a-z0-9_]+$/\1/')
ED=${ID%-$INIT-$ARCH}
NAME=$PRODUCT-$ED-$INIT-daily-$ARCH.iso
BASE=https://github.com/CanuteTheGreat/$PRODUCT/releases/download/daily
mkdir -p "$W"; cd "$W" || exit 2
echo "::group::fetch the existing image $NAME"
for f in "$NAME" "$NAME.sha256" "$NAME.asc"; do
  curl -fsSL --retry 3 --max-time 3600 -o "$f" "$BASE/$f" || { echo "[FAIL] download $f"; exit 1; }
done
KEY=$HERE/../../../keys/release-signing.asc; [ -f "$KEY" ] || KEY=$(ls "$HERE"/../../../keys/release-signing.asc 2>/dev/null | head -1)
GH=$(mktemp -d); chmod 700 "$GH"
if [ -f "$KEY" ]; then
  gpg --homedir "$GH" --batch --quiet --import "$KEY" 2>/dev/null
  gpg --homedir "$GH" --batch --verify "$NAME.asc" "$NAME" 2>&1 | tail -2 || true
  gpg --homedir "$GH" --batch --verify "$NAME.asc" "$NAME" >/dev/null 2>&1 || { echo "[FAIL] signature of $NAME does not verify against keys/release-signing.asc"; exit 1; }
else
  echo "[FAIL] keys/release-signing.asc not found: refusing an unverified image"; exit 1
fi
sum=$(cut -d' ' -f1 "$NAME.sha256"); [ "$(sha256sum "$NAME" | cut -d' ' -f1)" = "$sum" ] || { echo "[FAIL] sha256 mismatch"; exit 1; }
echo "image $NAME verified (signature + sha256)"; echo "::endgroup::"
built=$(curl -fsSIL --max-time 60 "$BASE/$NAME" 2>/dev/null | tr -d '\r' | awk 'tolower($1)=="last-modified:"{sub(/^[^:]*: /,""); l=$0} END{print l}')
echo "image date (published file): ${built:-unknown}"
# the harness: answer-file install with a network, restart once, key login, web probe, packages today's
mkdir -p out
python3 -u "$HERE/qemu-test.py" --iso "$NAME" --project "$PRODUCT" --arch "${ARCH}" --init "$INIT" \
  --mode bios --media cdrom --flow auto --fs ext4 --packages online --restarts 1 --out out 2>&1 | tee fresh-install.log | tail -60
rc=${PIPESTATUS[0]}
echo "fresh-install-test $PRODUCT $ID: exit $rc ($(grep -acE '^\[PASS\]' fresh-install.log) PASS, $(grep -acE '^\[FAIL\]' fresh-install.log) FAIL)"
exit "$rc"
