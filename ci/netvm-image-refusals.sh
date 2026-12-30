#!/usr/bin/env bash
# netvm-image-refusals.sh IMAGE_DIR PUBKEY.asc OTHER_PUBKEY.asc HORCRUX_BIN
# The host-side check, run on the REAL signed image the build just made: `horcrux netvm image verify` (the same code the supervisor uses) must
# accept the good image and refuse each of these with the REAL reason, never with an I/O or parse accident:
#   older (a correctly signed image created before the newest one the host accepted), changed (one byte of initrd.img), wrong key (the manifest
#   signed by a key that is not pinned), missing signature (no manifest.json.asc).
# Then the good image is accepted AGAIN (the refusals left nothing behind). Exit 0 only when every case gave exactly its reason.
set -u
dir=$1; key=$2; other=$3; hx=$4
w=$(mktemp -d); trap 'rm -rf "$w"' EXIT
fail=0
want() { # name expected-substring cmd...
  local name=$1 re=$2; shift 2
  local out rc; out=$("$@" 2>&1); rc=$?
  if [ $rc -ne 0 ] && printf '%s' "$out" | grep -Eq "$re"; then echo "PASS $name: refused: $(printf '%s' "$out" | tail -1 | cut -c1-160)"
  else echo "FAIL $name: rc=$rc, wanted a refusal matching /$re/, got: $(printf '%s' "$out" | tail -2 | cut -c1-200)"; fail=1; fi
}
good() { local out rc; out=$("$@" 2>&1); rc=$?; if [ $rc -eq 0 ] && printf '%s' "$out" | grep -Eq '^ok [0-9]+ [0-9A-F]+$'; then echo "PASS $2: accepted: $out"; else echo "FAIL $2: not accepted (rc=$rc): $out"; fail=1; fi; }
created=$(python3 -c "import json,sys;print(json.load(open(sys.argv[1]))['created'])" "$dir/manifest.json")
good "$hx" netvm image verify "$dir" --key "$key" >/dev/null || true
echo "--- good image, first time"; good "$hx" netvm image verify "$dir" --key "$key"
echo "--- older"; want older 'older: created .* replay or downgrade' "$hx" netvm image verify "$dir" --key "$key" --newest $((created + 1))
cp -r "$dir" "$w/changed"; python3 - "$w/changed/initrd.img" <<'P'
import sys
p = sys.argv[1]; b = bytearray(open(p, "rb").read()); b[len(b) // 2] ^= 1; open(p, "wb").write(b)
P
echo "--- changed"; want changed 'changed: file initrd.img: sha256 .* is not the signed' "$hx" netvm image verify "$w/changed" --key "$key"
if [ -f "$dir/vmlinuz" ]; then   # the image's own kernel is covered by the signed manifest like the initramfs
  cp -r "$dir" "$w/changedk"; python3 - "$w/changedk/vmlinuz" <<'P'
import sys
p = sys.argv[1]; b = bytearray(open(p, "rb").read()); b[len(b) // 2] ^= 1; open(p, "wb").write(b)
P
  echo "--- changed kernel"; want changedkernel 'changed: file vmlinuz: sha256 .* is not the signed' "$hx" netvm image verify "$w/changedk" --key "$key"
fi
echo "--- wrong key"; want wrongkey '^Error: signature: ' "$hx" netvm image verify "$dir" --key "$other"
cp -r "$dir" "$w/nosig"; rm -f "$w/nosig/manifest.json.asc"
echo "--- missing signature"; want missingsig 'missing signature: manifest.json.asc does not exist' "$hx" netvm image verify "$w/nosig" --key "$key"
echo "--- good image again"; good "$hx" netvm image verify "$dir" --key "$key"
exit $fail
