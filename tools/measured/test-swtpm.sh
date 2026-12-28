#!/bin/bash
# Real tpm2-tools against a software TPM (swtpm), a fake zfs, the real horcrux-measured binary. Run as root in a throw-away container:
#   docker run --rm -v BIN:/hm:ro -v tools/measured:/t:ro debian:trixie bash /t/test-swtpm.sh
# "boot" = restart swtpm (TPM2_Startup(CLEAR): every PCR back to 0, same seeds) and extend what a firmware + boot loader would.
# Proves with a real TPM: seal/unseal under PCR 7, a "normal update" (loader/kernel PCRs differ) still unseals, a changed PCR 7 refuses and the vault stays locked,
# the recovery key opens it, reseal flips generations, a real quote verifies and every tamper of it is refused.
set -u
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq >/dev/null; apt-get install -y -qq swtpm swtpm-tools tpm2-tools openssl python3-minimal >/dev/null 2>&1 || { echo "FAIL install"; exit 1; }
cp /t/fake-zfs.sh /usr/local/bin/zfs; chmod 755 /usr/local/bin/zfs
HM=/hm; fails=0
ok() { echo "ok - $1"; }
bad() { echo "FAIL - $1"; [ -n "${LAST:-}" ] && [ -f "$LAST" ] && sed "s/^/   | /" "$LAST" | head -15; fails=$((fails+1)); }
chk() { local n=$1; shift; if "$@"; then ok "$n"; else bad "$n"; fi; }
export HORCRUX_MEASURED_DIR=/tmp/m HORCRUX_MEASURED_EFIVARS=/tmp/efi FAKEZFS_DIR=/tmp/fz HORCRUX_MEASURED_TCTI="swtpm:host=127.0.0.1,port=2321"
mkdir -p /tmp/tpm /tmp/efi
swtpm_setup --tpm2 --tpmstate /tmp/tpm --createek >/dev/null 2>&1
efi() { printf "\x07\x00\x00\x00$(printf '\\x%02x' "$2")" > "/tmp/efi/$1-8be4df61-93ca-11d2-aa0d-00a0c9c1b2a3"; }
efi SecureBoot 1; efi SetupMode 0
PID=""
boot() {   # boot SB-variant LOADER-variant KERNEL-variant
  # an ORDERLY shutdown (TPM2_Shutdown, which the kernel sends at power-off): an unclean one counts as a failed attempt towards the TPM's lockout (see the DA test at the end)
  [ -n "$PID" ] && { tpm2_shutdown -c >/dev/null 2>&1; kill "$PID" 2>/dev/null; wait "$PID" 2>/dev/null; }
  swtpm socket --tpm2 --tpmstate dir=/tmp/tpm --server type=tcp,port=2321 --ctrl type=tcp,port=2322 --flags not-need-init,startup-clear >/dev/null 2>&1 &
  PID=$!; sleep 1
  local h; ext() { tpm2_pcrextend "$1:sha256=$(printf '%s' "$2" | sha256sum | cut -d' ' -f1)" >/dev/null 2>&1; }
  ext 0 firmware-1; ext 7 "secureboot-keys-$1"; ext 4 "loader-$2"; ext 8 "cmdline-$3"; ext 9 "kernel-initramfs-$3"
  # fake "reboot" of the vault: keys unloaded
  for d in /tmp/fz/*/; do [ -d "$d" ] && { echo 0 > "$d/loaded"; echo 0 > "$d/mounted"; }; done
}
lk() { echo "   (TPM $1: $(tpm2_getcap properties-variable 2>&1 | grep -E -i "lockoutCounter|inLockout" | tr -s " " | tr "\n" " "))"; tpm2_flushcontext -t -l -s >/dev/null 2>&1; }
vault_open() { [ "$(cat /tmp/fz/rpool_horcrux-vault/mounted 2>/dev/null)" = 1 ]; }
boot A 1 1; lk start

$HM preflight >/tmp/pf.txt 2>&1; chk "preflight ok on a working TPM" test $? = 0
efi SecureBoot 0
$HM seal enable --dataset rpool/horcrux-vault --no-service >/tmp/e0.txt 2>&1; chk "enable refused with Secure Boot off" grep -q "Secure Boot is OFF" /tmp/e0.txt
chk "nothing created by the refusal" test ! -e /tmp/fz/rpool_horcrux-vault
efi SecureBoot 1
$HM seal enable --dataset rpool/horcrux-vault --no-service >/tmp/e1.txt 2>&1; rc=$?; LAST=/tmp/e1.txt; chk "enable succeeds" test $rc = 0; LAST=
KEY=$(grep -Eo '[0-9a-f]{64}' /tmp/e1.txt | head -1); chk "recovery key shown" test ${#KEY} = 64
chk "vault open after enable" vault_open
chk "state file private" test "$(stat -c %a /tmp/m/state.json)" = 600
[ ${#KEY} = 64 ] || { echo "no recovery key: stopping"; exit 1; }
chk "the key is on no disk in the clear (state dir)" bash -c "! grep -rq $KEY /tmp/m/state.json"
$HM attest status >/tmp/a0.txt 2>&1; chk "attestation ok right after enrolment" test $? = 0
chk "quote verified headline" grep -q "quote verified; the boot chain is the one recorded" /tmp/a0.txt

# --- reboot, same measurements: unlocks by itself
# the boot service's own path: the wrapper, which makes the program cut its rights (no setpriv needed), then the real unlock
SVC() { HORCRUX_MEASURED_BIN=$HM sh /t/unlock-wrapper "$@"; }
HORCRUX_MEASURED_HARDEN=1 $HM harden-status >/tmp/hd.txt 2>&1; chk "service rights are cut to CAP_SYS_ADMIN alone (no_new_privs, nothing inheritable)" grep -q "bounding 200000 effective 200000 permitted 200000 inheritable 0 ambient 0 no_new_privs true" /tmp/hd.txt
echo secret > /tmp/rootonly; chmod 600 /tmp/rootonly; chown 12345:12345 /tmp/rootonly
cat /tmp/rootonly >/dev/null 2>&1; chk "  (control: before the cut, root reads another user's 0600 file)" test $? = 0
HORCRUX_MEASURED_PROBE=/tmp/rootonly HORCRUX_MEASURED_HARDEN=1 $HM harden-status >/tmp/hd2.txt 2>&1; chk "  and after the cut it cannot (no CAP_DAC_OVERRIDE)" grep -q "other user's file: denied" /tmp/hd2.txt
boot A 1 1; SVC unlock >/tmp/u1.txt 2>&1; chk "same boot unlocks by itself (through the wrapper, with the rights cut)" test $? = 0; chk "vault open" vault_open
# --- a normal update: new loader, new kernel+initramfs, same Secure Boot keys
lk before-update; boot A 2 2
$HM hook post-update >/tmp/h1.txt 2>&1; chk "post-update hook says the unlock still works" grep -q "still unseals" /tmp/h1.txt
$HM unlock >/tmp/u2.txt 2>&1; chk "UNLOCK SURVIVES A NORMAL UPDATE (loader, kernel, initramfs PCRs changed)" test $? = 0; chk "vault open after update" vault_open
$HM attest status >/tmp/a1.txt 2>&1; chk "attestation notices the changed boot chain (exit 2)" test $? = 2
chk "  and says the unlock is not affected" grep -q "disk unlock is not affected" /tmp/a1.txt
chk "  PCR 4 marked CHANGED" grep -Eq "PCR +4 .*CHANGED" /tmp/a1.txt
$HM attest accept >/dev/null 2>&1; $HM attest status >/tmp/a2.txt 2>&1; chk "after accept the baseline is ok again" test $? = 0
# --- Secure Boot keys changed / other OS: PCR 7 differs
lk before-pcr7-change; boot B 2 2
$HM unlock >/tmp/u3.txt 2>&1; rc=$?; chk "changed PCR 7: unlock refuses (exit 2)" test $rc = 2
chk "  vault stays LOCKED (never unlocked on failure)" bash -c '! [ "$(cat /tmp/fz/rpool_horcrux-vault/mounted)" = 1 ] && [ "$(cat /tmp/fz/rpool_horcrux-vault/loaded)" = 0 ]'
LAST=/tmp/u3.txt; chk "  says why in plain words" grep -q "not the ones the key was sealed to" /tmp/u3.txt
LAST=; $HM status >/tmp/s1.txt 2>&1; chk "status says the key does NOT unseal now" grep -q "does NOT unseal" /tmp/s1.txt
$HM attest status >/tmp/a3.txt 2>&1; chk "attestation flags the policy PCR" grep -q "the vault will not unlock by itself" /tmp/a3.txt
echo "$KEY" | sed 's/./0/1' > /tmp/wrong.key; $HM unlock --recovery-key-file /tmp/wrong.key >/dev/null 2>&1; chk "a wrong recovery key does not open it" test $? = 2
echo "$KEY" > /tmp/right.key; $HM unlock --recovery-key-file /tmp/right.key >/dev/null 2>&1; chk "the recovery key opens it" test $? = 0; chk "vault open" vault_open
# --- the owner deliberately moved to the new keys: reseal (vault locked first, as after a reboot)
boot B 2 2
$HM reseal >/tmp/r0.txt 2>&1; chk "reseal without a recovery key is refused" test $? = 1
$HM reseal --recovery-key-file /tmp/wrong.key >/tmp/r1.txt 2>&1; chk "reseal with a wrong key is refused" test $? = 1
$HM reseal --recovery-key-file /tmp/right.key >/tmp/r2.txt 2>&1; rc=$?; LAST=/tmp/r2.txt; chk "reseal with the recovery key" test $rc = 0; LAST=
chk "generation 2, generation 1 kept" bash -c 'test -d /tmp/m/blobs/2 && test -d /tmp/m/blobs/1'
boot B 3 3; $HM unlock >/dev/null 2>&1; chk "after reseal: unlocks by itself, also after another update" test $? = 0
boot A 3 3; $HM unlock >/dev/null 2>&1; chk "the OLD Secure Boot state no longer unlocks" test $? = 2

# --- quote bundle: verify, and every tamper is refused
boot B 3 3
N=00112233445566778899aabbccddeeff
$HM attest quote --nonce $N >/tmp/q.json 2>/tmp/q.err; chk "quote taken" test -s /tmp/q.json
$HM attest verify /tmp/q.json --nonce $N >/tmp/v0.json 2>&1; chk "verify: good bundle" test $? = 0
$HM attest verify /tmp/q.json --nonce ffeeddccbbaa99887766554433221100 >/tmp/v1.json 2>&1; chk "verify: other nonce refused (replay)" test $? = 2
python3 - <<'PY'
import json,base64
b=json.load(open('/tmp/q.json'))
t=dict(b); t['pcrs']=dict(b['pcrs']); t['pcrs']['7']='00'*32; json.dump(t,open('/tmp/q-pcr.json','w'))
m=bytearray(base64.b64decode(b['message'])); m[40]^=1; t=dict(b); t['message']=base64.b64encode(bytes(m)).decode(); json.dump(t,open('/tmp/q-msg.json','w'))
s=bytearray(base64.b64decode(b['signature'])); s[-1]^=1; t=dict(b); t['signature']=base64.b64encode(bytes(s)).decode(); json.dump(t,open('/tmp/q-sig.json','w'))
t=dict(b); t['ak_pub']='04'+'11'*64; json.dump(t,open('/tmp/q-ak.json','w'))
PY
for f in pcr msg sig ak; do $HM attest verify /tmp/q-$f.json --nonce $N >/dev/null 2>&1; chk "verify: tampered $f refused" test $? = 2; done
# --- unclean shutdowns (power cuts) count towards the TPM's dictionary-attack lockout: say so in plain words, and the recovery key still works
boot B 3 3
for i in 1 2 3 4 5; do kill -9 $PID; wait $PID 2>/dev/null; swtpm socket --tpm2 --tpmstate dir=/tmp/tpm --server type=tcp,port=2321 --ctrl type=tcp,port=2322 --flags not-need-init,startup-clear >/dev/null 2>&1 & PID=$!; sleep 1; done
for d in /tmp/fz/*/; do echo 0 > $d/loaded; echo 0 > $d/mounted; done
$HM unlock >/tmp/da.txt 2>&1; rc=$?; lk after-5-power-cuts
if grep -q "dictionary-attack lockout" /tmp/da.txt; then
  chk "TPM lockout after power cuts: refused in plain words, vault locked" test $rc = 2
  $HM unlock --recovery-key-file /tmp/right.key >/dev/null 2>&1; chk "  recovery key still opens it" test $? = 0
  tpm2_dictionarylockout --clear-lockout >/dev/null 2>&1; for d in /tmp/fz/*/; do echo 0 > $d/loaded; echo 0 > $d/mounted; done
  $HM unlock >/dev/null 2>&1; chk "  after the lockout is cleared the TPM unlocks again" test $? = 0
else
  echo "note: this swtpm did not enter lockout after 5 unclean restarts (maxTries is a TPM parameter); lockout wording is covered by a unit test"
fi
# a quote from ANOTHER TPM (different seeds) is refused against the pinned key
mkdir -p /tmp/tpm2; swtpm_setup --tpm2 --tpmstate /tmp/tpm2 --createek >/dev/null 2>&1
kill $PID; wait $PID 2>/dev/null
swtpm socket --tpm2 --tpmstate dir=/tmp/tpm2 --server type=tcp,port=2321 --ctrl type=tcp,port=2322 --flags not-need-init,startup-clear >/dev/null 2>&1 & PID=$!; sleep 1
$HM attest quote --nonce $N >/tmp/q-other.json 2>/dev/null
$HM attest verify /tmp/q-other.json --nonce $N >/tmp/v2.json 2>&1; chk "verify: quote of another TPM refused (pinned key)" test $? = 2
chk "  reason names the pinned key" grep -q "pinned at enrolment" /tmp/v2.json
kill $PID 2>/dev/null
echo "failures: $fails"; exit $((fails>0))
