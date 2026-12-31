#!/usr/bin/env bash
# image-refusals.sh netvm|usbvm|audiovm IMAGE_DIR PUBKEY.asc OTHER_PUBKEY.asc HORCRUX_BIN
# The host-side check, run on the REAL signed image the build just made: `horcrux netvm image verify` / `horcrux svcvm image verify usb|audio` (the same code the
# supervisor uses; one implementation for the three VMs) must
# accept the good image and refuse each of these with the REAL reason, never with an I/O or parse accident:
#   older (a correctly signed image created before the newest one the host accepted), changed (one byte of initrd.img), wrong key (the manifest
#   signed by a key that is not pinned), missing signature (no manifest.json.asc); for the USB VM and audio VM also: the other VM's signed image (wrong kind).
# Then the good image is accepted AGAIN (the refusals left nothing behind). Exit 0 only when every case gave exactly its reason.
set -u
img=$1; dir=$2; key=$3; other=$4; hx=$5
case "$img" in
  netvm) vcmd() { "$hx" netvm image verify "$@"; }; label="net VM";;
  usbvm) vcmd() { "$hx" svcvm image verify usb "$@"; }; label="USB VM";;
  audiovm) vcmd() { "$hx" svcvm image verify audio "$@"; }; label="audio VM";;
  *) echo "image must be netvm, usbvm or audiovm" >&2; exit 64;;
esac
w=$(mktemp -d); trap 'rm -rf "$w"' EXIT
fail=0
want() { # name expected-substring cmd...
  local name=$1 re=$2; shift 2
  local out rc; out=$("$@" 2>&1); rc=$?
  if [ $rc -ne 0 ] && printf '%s' "$out" | grep -Eq "$re"; then echo "PASS $name: refused: $(printf '%s' "$out" | tail -1 | cut -c1-160)"
  else echo "FAIL $name: rc=$rc, wanted a refusal matching /$re/, got: $(printf '%s' "$out" | tail -2 | cut -c1-200)"; fail=1; fi
}
good() { local out rc; out=$("$@" 2>&1); rc=$?; if [ $rc -eq 0 ] && printf '%s' "$out" | grep -Eq '^ok [0-9]+ [0-9A-F]+$'; then echo "PASS $img: accepted: $out"; else echo "FAIL $img: not accepted (rc=$rc): $out"; fail=1; fi; }
created=$(python3 -c "import json,sys;print(json.load(open(sys.argv[1]))['created'])" "$dir/manifest.json")
echo "--- good image, first time"; good vcmd "$dir" --key "$key"
echo "--- older"; want older 'older: created .* replay or downgrade' vcmd "$dir" --key "$key" --newest $((created + 1))
cp -r "$dir" "$w/changed"; python3 - "$w/changed/initrd.img" <<'P'
import sys
p = sys.argv[1]; b = bytearray(open(p, "rb").read()); b[len(b) // 2] ^= 1; open(p, "wb").write(b)
P
echo "--- changed"; want changed 'changed: file initrd.img: sha256 .* is not the signed' vcmd "$w/changed" --key "$key"
if [ -f "$dir/vmlinuz" ]; then   # the image's own kernel is covered by the signed manifest like the initramfs
  cp -r "$dir" "$w/changedk"; python3 - "$w/changedk/vmlinuz" <<'P'
import sys
p = sys.argv[1]; b = bytearray(open(p, "rb").read()); b[len(b) // 2] ^= 1; open(p, "wb").write(b)
P
  echo "--- changed kernel"; want changedkernel 'changed: file vmlinuz: sha256 .* is not the signed' vcmd "$w/changedk" --key "$key"
fi
echo "--- wrong key"; want wrongkey '^Error: signature: ' vcmd "$dir" --key "$other"
cp -r "$dir" "$w/nosig"; rm -f "$w/nosig/manifest.json.asc"
echo "--- missing signature"; want missingsig 'missing signature: manifest.json.asc does not exist' vcmd "$w/nosig" --key "$key"
if [ "$img" != netvm ]; then   # the other service VM's image is not this VM's image: the kind is part of the signed manifest. A throw-away key signs the changed kind here
  o=usbvm; [ "$img" = usbvm ] && o=audiovm
  export GNUPGHOME=$w/gh; mkdir -p "$GNUPGHOME"; chmod 700 "$GNUPGHOME"
  gpg --batch --passphrase '' --quick-gen-key 'kind test <kind@invalid>' ed25519 sign never >/dev/null 2>&1
  gpg --batch --export --armor > "$w/kind.asc"
  cp -r "$dir" "$w/kind"; rm -f "$w/kind/manifest.json.asc"
  python3 - "$w/kind/manifest.json" "$o" <<'P'
import json, sys
p = sys.argv[1]; m = json.load(open(p)); m["kind"] = sys.argv[2] + "-image"; open(p, "w").write(json.dumps(m, separators=(",", ":")))
P
  gpg --batch --detach-sign --armor -o "$w/kind/manifest.json.asc" "$w/kind/manifest.json"
  echo "--- the other service VM's image (correctly signed, but it is the $o image)"
  want wrongkind "^Error: manifest: .*kind \"$o-image\" is not the $label image" vcmd "$w/kind" --key "$w/kind.asc"
fi
echo "--- good image again"; good vcmd "$dir" --key "$key"
exit $fail
