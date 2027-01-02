# The release key: verifying, rotating, revoking

Everything Horcrux publishes is signed with one OpenPGP key, the release key:

    Errant Solutions Release Signing <security@errant.solutions>
    ed25519, fingerprint 5439 3549 39B9 C055 2A68  E9BB E323 A6A3 AC0A 6506

The public half is `keys/release-signing.asc` in this repository (also
https://horcrux.errant.solutions/signing-key.asc and, on an installed system,
`/usr/share/openpgp-keys/errantsolutions.asc` (package `sec-keys/openpgp-keys-errantsolutions`)). The fingerprint above is the one to compare; do not trust a key
file you cannot match to it (or, after a rotation, to the announced new one).

What is signed:

| Thing | Signature |
| --- | --- |
| git tag `vX.Y.Z` (annotated) | inside the tag object |
| every ISO, release tarball (CLI + API server, web UI), third-party license list, checksum file (`.sha256`), SBOM (`.cdx.json`), evidence bundle | detached `FILE.asc` next to it |
| netinstall / net-VM / USB-VM / audio-VM image packages | signed manifest, checked on install with the same key |

Daily/nightly images are signed the same way for files, but carry no signed tag.

## How the key is held

* The secret key is the Forgejo Actions secret `RELEASE_SIGNING_KEY`, used by
  `build/live-iso/common/sign-artifacts.sh`: it refuses a secret that is not the key committed here, keeps it in a
  0700 temporary `GNUPGHOME` and deletes that afterwards. It is never committed, printed or used in a test (the tests
  use throw-away keys).
* Release tags are signed on the machine that cuts the release (`ci/release.sh` runs `git tag -s` and then checks the tag
  against the published key; `RELEASE_SIGN=0` makes an unsigned tag for a rehearsal only and CI refuses to publish it). That machine
  needs the release key in its gpg (`git config user.signingkey`); the weekly cut (`ci/release-weekly.py`) uses the same script.
  The Forgejo secret carries the same key for the file signatures.
* The key expires on 2029-11-16. An expired key fails every check below, by design: extend or rotate well before that date.
* This repository holds no revocation certificate. **Requirement:** keep one for the release key, offline and apart from the
  secret key (`gpg --gen-revoke`, or the file gpg writes to `openpgp-revocs.d/` when a key is created). Without it
  the revocation procedure below cannot be started.

## Verify a download

Import the key once and compare the fingerprint with the one above:

    gpg --import signing-key.asc
    gpg --fingerprint security@errant.solutions

An ISO or tarball (`FILE.asc` is the signature, download both):

    gpg --verify horcrux-server-systemd-v0.2.0-x86_64.iso.asc horcrux-server-systemd-v0.2.0-x86_64.iso

A checksum file, then the file it lists:

    gpg --verify horcrux-server-systemd-v0.2.0-x86_64.iso.sha256.asc horcrux-server-systemd-v0.2.0-x86_64.iso.sha256
    sha256sum -c horcrux-server-systemd-v0.2.0-x86_64.iso.sha256

A git tag (in a clone, with the key imported):

    git tag -v v0.2.0

Good output says `Good signature from "Errant Solutions Release Signing ..."` and the fingerprint above on the
`Primary key fingerprint` line. Do **not** use the file when gpg says `BAD signature`, `No public key`, `expired` or
`REVOKED`, or when the primary fingerprint differs. (`gpg` also prints "This key is not certified with a trusted
signature": that only means you have not marked the key trusted; the fingerprint comparison replaces it.)

To check exactly like CI does, with a throw-away keyring (nothing in `~/.gnupg` is touched):

    python3 ci/verify-release-signatures.py --tag v0.2.0 --pubkey keys/release-signing.asc --artifacts DIR_WITH_DOWNLOADS

It exits 0 only when the tag (if `--tag` is given and the command runs in a clone), every ISO, tarball and checksum file
in `DIR_WITH_DOWNLOADS` are good; use `--no-tag` outside a clone.

## The CI rule: no unsigned stable release

`ci/verify-release-signatures.py` runs in the publish path of a stable release (a pushed `v*` tag), and a failure stops
the publish:

* `release.yml`, job *Verify release tag* (`ci/verify-release-tag.sh`): the tag must be an annotated tag named exactly like the release,
  signed by the published key. The key is read from `main` (not from the tagged commit, so a tag cannot vouch for its own key). The build jobs
  need that job. Then, in each job before *Attach to the release* (`ci/sign-and-verify-release.sh`): the tarball or license file gets a
  `.sha256`, both are signed with the release key, and every signature is verified against the key on `main`; only then are the file, its
  checksum and both `.asc` attached.
* `live-iso-*.yml` and the matching jobs of `live-iso-nightly.yml` (stable ISO, a pushed `v*` tag): `ci/stable-release-gate.sh` runs the same tag check before the build starts, so no
  stable ISO is built for an unsigned tag; `sign-artifacts.sh` then verifies every ISO, checksum, SBOM and evidence signature against the
  committed key before the first upload (unchanged).
* A missing, bad, foreign (another key), expired or revoked signature or key, a checksum that does not match its file, or a
  release with no files at all fails the step. The daily (weekly collected) images do not run this check and are unchanged.
* A dry run: start `release.yml` by hand (`workflow_dispatch`) with `tag=vX.Y.Z` and `dry_run=true`: it only verifies the tag; the build, sign and attach jobs are skipped.
* `ci/test_verify_release_signatures.sh` tests the rule with throw-away keys (run by the ISO guard).

## Rotation (planned: the old key is still good)

1. Create the new key offline (ed25519, signing, expiry at most 3 years) and its revocation certificate; keep the certificate offline.
2. **Cross-sign**: sign the new key with the old key and the old key with the new key (`gpg --sign-key`), export both so
   each carries the other's certification. Publish both public keys.
3. **Announce** at least 30 days before the switch: a commit that adds `keys/release-signing-next.asc` (the new key), a
   notice in `SECURITY.md`, the download page and the release notes, giving the new fingerprint, the date of the switch and that the
   announcement is signed by the old key (`gpg --clearsign`, file `keys/rotation-YYYY-MM-DD.txt.asc`).
4. **Switch** on the date: one commit replaces `keys/release-signing.asc` with the new key (the old key file moves to
   `keys/retired/<fingerprint>.asc`), updates the fingerprint in `SECURITY.md`, this page and the
   `sec-keys/openpgp-keys-errantsolutions` package, and the `RELEASE_SIGNING_KEY` secret is replaced by the new secret key
   (`sign-artifacts.sh` refuses to run until secret and committed key agree). The release signed next is the first with the new key.
5. Keep the old key file published (`keys/retired/`) so that older downloads stay verifiable by hand; CI only accepts the current key.
6. The installer, `horcrux-netinstall` and the netvm/svcvm image packages carry the key they check with (`gentoo/sys-apps/horcrux-netinstall/files/keys/release-signing.asc`, `crates/horcrux-netvm` fixture): ship a package that holds both keys **before** the switch, so an installed system never meets a signature it cannot check.

What a user does: read the announcement, check it verifies with the old key you already have, import the new key, compare the new
fingerprint on two channels (repository and download page), then verify new downloads with the new key. Horcrux systems get the
new key through the package update (`sec-keys/openpgp-keys-errantsolutions`); nothing to do. A download signed by the old key after the announced date is not ours: do not use it.

## Revocation (compromise or loss: the key is no longer good)

1. Stop publishing. Remove the `RELEASE_SIGNING_KEY` secret from Forgejo and GitHub (`GH_RELEASE_TOKEN` users: the GitHub mirror release job signs with the same secret).
2. Import the revocation certificate into a keyring with the public key and export the public key: that file now carries
   the revocation (`gpg --import revoke.asc && gpg --armor --export security@errant.solutions`). Commit it as
   `keys/release-signing.asc` and publish it on the download page and in `SECURITY.md`, with the date and reason.
3. From that commit CI fails every release step (the verifier reports `REVOKED` for the key, the tag and the files) until a new key is in place.
4. Generate a new key and follow the rotation steps from 3 on, without the 30 days of notice and without the old key's
   cross-signature (it cannot be trusted): the new fingerprint is announced on the repository, the download page and by mail to
   known users. Mark the releases signed after the suspected compromise date as untrusted in their release notes and re-sign or re-issue them.

What a user does: `gpg --import` the updated key file (or `gpg --refresh-keys`); from then on gpg prints `REVOKED` for anything
signed with the old key made after it, and **you stop using files whose signature is from the revoked key** unless you got
them before the compromise date and re-checked their checksum against the re-issued release. Then import the new key as above.
An installed system checks image packages with the key it has: one that has not received the updated `openpgp-keys-errantsolutions` package keeps trusting the old key (limitation: a revocation cannot reach a machine that is offline); update it from a downloaded image verified as above.

## Checked

`ci/test_verify_release_signatures.sh` generates throw-away keys and repositories and shows: a good signed tag with signed
ISO, tarball and checksum file passes; an unsigned tag, a lightweight tag, a tag signed by another key, a renamed signed tag,
a tampered ISO, a missing signature, a checksum that does not match, an expired key and a revoked key each fail.
