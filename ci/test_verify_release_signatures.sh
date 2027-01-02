#!/usr/bin/env bash
# Tests ci/verify-release-signatures.py with throw-away keys (own GNUPGHOME) and throw-away git repos. Never touches the real release key.
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
V="python3 -I $HERE/verify-release-signatures.py"
T=$(mktemp -d "${TMPDIR:-/tmp}/verifytest.XXXXXX"); export GNUPGHOME=$T/gh; mkdir -m 700 "$GNUPGHOME"
cleanup() { gpgconf --homedir "$GNUPGHOME" --kill all >/dev/null 2>&1 || true; rm -rf "$T"; }
trap cleanup EXIT
pass=0; failn=0
ok()   { pass=$((pass+1)); echo "ok   $*"; }
bad()  { failn=$((failn+1)); echo "FAIL $*"; }
# A key that is expired today but was valid when it signed: gpg runs with its clock a year back (key, tag and file signatures), no race with the real time
# (a 3 s key was expired before it signed on a loaded host, iso-guard 75070).
PAST=$T/gpg-past; printf '#!/bin/sh\nexec gpg --faked-system-time %s! "$@"\n' "$(date -u -d '1 year ago' +%Y%m%dT%H%M%S)" > "$PAST"; chmod 700 "$PAST"
gen()  { "${GPG:-gpg}" --batch --quiet --pinentry-mode loopback --passphrase '' --quick-generate-key "$1 <$1@test.invalid>" ed25519 sign "${2:-1y}" 2>/dev/null
         gpg --batch --with-colons --list-keys "$1@test.invalid" 2>/dev/null | awk -F: '/^fpr/{print $10; exit}'; }
FPR=$(gen release); OTHER=$(gen other); EXPK=$(GPG=$PAST gen expiring 30d); REVK=$(gen revoked)
pubof() { gpg --batch --armor --export "$1"; }
pubof "$FPR" > "$T/release.asc"; pubof "$OTHER" > "$T/other.asc"
mkrepo() { # dir: a throw-away repo with one commit
  git init -q "$1"; git -C "$1" config user.email t@test.invalid; git -C "$1" config user.name t
  git -C "$1" config gpg.program gpg; git -C "$1" commit -q --allow-empty -m init
}
sigs() { # dir key: sign every file of dir/out
  for f in "$1"/out/*; do case $f in *.asc) ;; *) "${GPG:-gpg}" --batch --quiet --pinentry-mode loopback --passphrase '' -u "$2" --armor --detach-sign -o "$f.asc" "$f";; esac; done
}
mkart() { mkdir -p "$1/out"; head -c 200000 /dev/urandom > "$1/out/h-v1.0.0-x86_64.iso"; echo tar > "$1/out/h-v1.0.0.tar.gz"; echo "{\"bomFormat\":\"CycloneDX\"}" > "$1/out/h-v1.0.0-x86_64.cdx.json"
  (cd "$1/out" && sha256sum h-v1.0.0-x86_64.iso > h-v1.0.0-x86_64.iso.sha256); }
expect() { # name want(0|1) grep-pattern cmd...
  local n=$1 want=$2 pat=$3; shift 3; local out rc=0; out=$("$@" 2>&1) || rc=$?
  if [ "$want" = 0 ] && [ $rc = 0 ]; then ok "$n"
  elif [ "$want" = 1 ] && [ $rc = 1 ] && grep -q -- "$pat" <<<"$out"; then ok "$n (exit 1: $(grep -m1 FAIL <<<"$out"))"
  else bad "$n (rc=$rc want=$want)"; echo "$out" | sed 's/^/     /'; fi
}
# 1. good: signed tag + every artifact signed
R=$T/good; mkrepo $R; git -C $R -c user.signingkey=$FPR tag -s -m v1.0.0 v1.0.0; mkart $R; sigs $R $FPR
expect "good signed tag + signed ISO/tarball/checksum passes" 0 "" $V --repo $R --tag v1.0.0 --pubkey $T/release.asc --artifacts $R/out
expect "good tag alone (--tag-only) passes" 0 "" $V --repo $R --tag v1.0.0 --pubkey $T/release.asc --tag-only
cp $T/release.asc $R/keys.asc; git -C $R add keys.asc 2>/dev/null; mkdir -p $R/keys; cp $T/release.asc $R/keys/release-signing.asc; git -C $R add keys; git -C $R commit -q -m key
expect "--pubkey-ref reads the key from a git ref" 0 "" $V --repo $R --tag v1.0.0 --pubkey-ref HEAD --tag-only
expect "tag must point at the released commit" 1 "not at the commit" $V --repo $R --tag v1.0.0 --pubkey $T/release.asc --tag-only --commit "$(git -C $R rev-parse HEAD)"
# 2. unsigned tags
R=$T/unsigned; mkrepo $R; git -C $R tag -a -m v1.0.0 v1.0.0; git -C $R tag v1.0.1; mkart $R; sigs $R $FPR
expect "annotated but unsigned tag fails" 1 "not signed" $V --repo $R --tag v1.0.0 --pubkey $T/release.asc --tag-only
expect "lightweight tag fails" 1 "lightweight" $V --repo $R --tag v1.0.1 --pubkey $T/release.asc --tag-only
# 3. tag signed by another key
R=$T/wrong; mkrepo $R; git -C $R -c user.signingkey=$OTHER tag -s -m v1.0.0 v1.0.0
expect "tag signed by another key fails (key not in keyring)" 1 "FAIL" $V --repo $R --tag v1.0.0 --pubkey $T/release.asc --tag-only
cat $T/release.asc $T/other.asc > $T/both.asc
expect "key file holding two primary keys is refused" 1 "exactly one" $V --repo $R --tag v1.0.0 --pubkey $T/both.asc --tag-only
# 3b. renamed signed tag
R=$T/renamed; mkrepo $R; git -C $R -c user.signingkey=$FPR tag -s -m v1.0.0 v1.0.0
git -C $R update-ref refs/tags/v9.9.9 "$(git -C $R rev-parse refs/tags/v1.0.0)"
expect "a signed tag re-used under another name fails" 1 "renamed" $V --repo $R --tag v9.9.9 --pubkey $T/release.asc --tag-only
# 4. artifacts
R=$T/art; mkrepo $R; git -C $R -c user.signingkey=$FPR tag -s -m v1.0.0 v1.0.0; mkart $R; sigs $R $FPR
echo x >> $R/out/h-v1.0.0-x86_64.iso
expect "tampered ISO fails" 1 "BADSIG" $V --repo $R --tag v1.0.0 --pubkey $T/release.asc --artifacts $R/out
R=$T/art2; mkrepo $R; git -C $R -c user.signingkey=$FPR tag -s -m v1.0.0 v1.0.0; mkart $R; sigs $R $FPR; rm $R/out/h-v1.0.0.tar.gz.asc
expect "missing tarball signature fails" 1 "no detached signature" $V --repo $R --tag v1.0.0 --pubkey $T/release.asc --artifacts $R/out
R=$T/art2b; mkrepo $R; git -C $R -c user.signingkey=$FPR tag -s -m v1.0.0 v1.0.0; mkart $R; sigs $R $FPR; rm $R/out/*.cdx.json.asc
expect "missing SBOM signature fails" 1 "cdx.json has no detached" $V --repo $R --tag v1.0.0 --pubkey $T/release.asc --artifacts $R/out
R=$T/art3; mkrepo $R; git -C $R -c user.signingkey=$FPR tag -s -m v1.0.0 v1.0.0; mkart $R; sigs $R $FPR; rm $R/out/*.sha256.asc
expect "missing checksum-file signature fails" 1 "sha256 has no detached" $V --repo $R --tag v1.0.0 --pubkey $T/release.asc --artifacts $R/out
R=$T/art4; mkrepo $R; git -C $R -c user.signingkey=$FPR tag -s -m v1.0.0 v1.0.0; mkart $R; sigs $R $OTHER
expect "artifacts signed by another key fail" 1 "FAIL" $V --repo $R --tag v1.0.0 --pubkey $T/release.asc --artifacts $R/out
R=$T/art5; mkrepo $R; git -C $R -c user.signingkey=$FPR tag -s -m v1.0.0 v1.0.0; mkart $R; echo "0000000000000000000000000000000000000000000000000000000000000000  h-v1.0.0-x86_64.iso" > $R/out/h-v1.0.0-x86_64.iso.sha256; sigs $R $FPR
expect "signed checksum that does not match its ISO fails" 1 "does not match" $V --repo $R --tag v1.0.0 --pubkey $T/release.asc --artifacts $R/out
R=$T/art6; mkrepo $R; git -C $R -c user.signingkey=$FPR tag -s -m v1.0.0 v1.0.0; mkdir $R/out
expect "no artifacts at all fails" 1 "nothing in it" $V --repo $R --tag v1.0.0 --pubkey $T/release.asc --artifacts $R/out
# 5. expired key: signed while valid, checked after the key expired
R=$T/exp; mkrepo $R; git -C $R -c gpg.program="$PAST" -c user.signingkey=$EXPK tag -s -m v1.0.0 v1.0.0; mkart $R; GPG=$PAST sigs $R $EXPK; pubof $EXPK > $T/exp.asc
expect "expired key fails (tag)" 1 "EXPIRED" $V --repo $R --tag v1.0.0 --pubkey $T/exp.asc --tag-only
expect "expired key fails (artifacts)" 1 "EXPIRED" $V --no-tag --pubkey $T/exp.asc --artifacts $R/out
# 6. revoked key: signed while valid, then the revocation certificate is published inside the key file
R=$T/rev; mkrepo $R; git -C $R -c user.signingkey=$REVK tag -s -m v1.0.0 v1.0.0; mkart $R; sigs $R $REVK
pubof $REVK > $T/rev-before.asc
expect "before revocation the same key passes" 0 "" $V --repo $R --tag v1.0.0 --pubkey $T/rev-before.asc --artifacts $R/out
# gpg writes a revocation certificate at key creation (openpgp-revocs.d); a leading ':' guards it against accidental use
sed 's/^:-----BEGIN/-----BEGIN/' "$GNUPGHOME/openpgp-revocs.d/$REVK.rev" > $T/revcert.asc
gpg --batch --quiet --import $T/revcert.asc 2>/dev/null; pubof $REVK > $T/rev.asc
expect "revoked key fails (tag)" 1 "REVOKED" $V --repo $R --tag v1.0.0 --pubkey $T/rev.asc --tag-only
expect "revoked key fails (artifacts)" 1 "REVOKED" $V --no-tag --pubkey $T/rev.asc --artifacts $R/out
# 7. the gate script the live-ISO workflows call on a v* tag: origin holds main with the key, and the tag
O=$T/origin.git; git init -q --bare -b main $O
G=$T/gate; mkrepo $G; mkdir $G/keys $G/ci; cp $T/release.asc $G/keys/release-signing.asc
cp "$HERE/verify-release-signatures.py" "$HERE/stable-release-gate.sh" $G/ci/; git -C $G add -A; git -C $G commit -q -m key; git -C $G branch -M main
git -C $G remote add origin $O; git -C $G tag -a -m unsigned v2.0.0; git -C $G -c user.signingkey=$FPR tag -s -m signed v2.1.0
git -C $G -c user.signingkey=$OTHER tag -s -m foreign v2.2.0; git -C $G push -q origin main --tags
gate() { (cd $G && GITHUB_REF_NAME=$1 GITHUB_SHA=$(git rev-parse HEAD) bash ci/stable-release-gate.sh); }
expect "stable gate: signed tag passes" 0 "" gate v2.1.0
expect "stable gate: unsigned tag fails" 1 "not signed" gate v2.0.0
expect "stable gate: tag signed by another key fails" 1 "ERRSIG" gate v2.2.0
# 8. the two scripts release.yml runs (job Verify release tag; the sign-and-verify step before "Attach to the release"), as the workflow calls them
gate2() { (cd $G && git checkout -q main && TAG=$1 GITHUB_REF=refs/tags/$1 GITHUB_SHA=$(git rev-parse "$1^{commit}") bash ci/verify-release-tag.sh); }
cp "$HERE/verify-release-tag.sh" "$HERE/sign-and-verify-release.sh" $G/ci/; mkdir -p $G/build/live-iso/common; cp "$HERE/../build/live-iso/common/"{sign-artifacts,verify-artifacts}.sh $G/build/live-iso/common/
git -C $G add -A; git -C $G commit -q -m scripts; git -C $G push -q origin main
expect "release.yml verify step: signed tag passes" 0 "" gate2 v2.1.0
expect "release.yml verify step: unsigned tag fails" 1 "not signed" gate2 v2.0.0
expect "release.yml verify step: tag signed by another key fails" 1 "ERRSIG" gate2 v2.2.0
expect "release.yml verify step: dispatch on a branch (no tag) checks nothing" 0 "" bash -c "cd $G && TAG=main GITHUB_REF=refs/heads/x bash ci/verify-release-tag.sh"
expect "release.yml verify step: dispatch tag input, unsigned tag fails" 1 "not signed" bash -c "cd $G && TAG=v2.0.0 GITHUB_REF=refs/heads/x bash ci/verify-release-tag.sh"
# sign-and-verify: the secret key of the committed public key signs a checksum and every file; another secret key, none, or a missing file publish nothing
gpg --batch --armor --export-secret-keys "$FPR" > $T/release.sec; gpg --batch --armor --export-secret-keys "$OTHER" > $T/other.sec
mkdir -p $T/pub; echo tarball > $T/pub/horcrux-v2.1.0-x86_64.tar.gz; echo "licenses" > $T/pub/horcrux-v2.1.0-THIRD-PARTY-LICENSES.txt
sv() { (cd $G && RELEASE_SIGNING_KEY="$1" bash ci/sign-and-verify-release.sh $T/pub/horcrux-v2.1.0-x86_64.tar.gz $T/pub/horcrux-v2.1.0-THIRD-PARTY-LICENSES.txt); }
expect "sign step: another secret key is refused and leaves no .asc" 1 "not the committed release key" sv "$(cat $T/other.sec)"
[ -z "$(ls $T/pub/*.asc 2>/dev/null)" ] && ok "no signature left behind after the refusal" || bad "stale .asc left behind"
expect "sign step: no secret key at all fails" 1 "RELEASE_SIGNING_KEY is not set" sv ""
expect "sign step: the release key signs, verifies against origin/main's key" 0 "" sv "$(cat $T/release.sec)"
for f in horcrux-v2.1.0-x86_64.tar.gz horcrux-v2.1.0-THIRD-PARTY-LICENSES.txt; do for e in .asc .sha256 .sha256.asc; do [ -s $T/pub/$f$e ] || bad "missing $f$e"; done; done; ok "tarball, license file, their checksum files and all signatures exist"
expect "published set verifies with the published key" 0 "" $V --no-tag --pubkey $T/release.asc --artifacts $T/pub/horcrux-v2.1.0-x86_64.tar.gz $T/pub/horcrux-v2.1.0-x86_64.tar.gz.sha256 $T/pub/horcrux-v2.1.0-THIRD-PARTY-LICENSES.txt
echo tampered >> $T/pub/horcrux-v2.1.0-x86_64.tar.gz
expect "a tarball changed after signing fails" 1 "BADSIG" $V --no-tag --pubkey $T/release.asc --artifacts $T/pub/horcrux-v2.1.0-x86_64.tar.gz
echo "passed $pass, failed $failn"; [ $failn = 0 ]
