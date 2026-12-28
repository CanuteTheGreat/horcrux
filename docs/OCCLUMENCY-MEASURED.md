# Occlumency M7: measured boot, TPM-sealed unlock, attestation

Package `sys-apps/horcrux-measured` (in the set `horcrux-occlumency`) + `horcrux measured ...` (crate `crates/horcrux-measured`, part of the normal
`horcrux` package, so an ordinary update delivers it). **Nothing changes until the owner runs `horcrux measured seal enable`.**
State: `/var/lib/horcrux/m7/measured/state.json` (`schema_version` 2; version 1 is read and upgraded; a newer one is refused, not guessed at) and
`blobs/<generation>/key.{pub,priv}`, mode 0600 / dir 0700. Deliberately not under `/var/lib/horcrux/migrate`: `role migrate start` creates a ZFS dataset
there, which fails on a non-empty directory.

## What it does

* `status`, `preflight` (read-only, plain words: TPM present? Secure Boot active? ZFS? tools?).
* `seal enable`: creates a NEW encrypted ZFS vault dataset (aes-256-gcm, hex key), seals its key in the TPM to **PCR 7**, prints a 64-hex **recovery key
  once**. An existing dataset is never taken over. It stops half-way safely (pending state) and can be re-run.
* `unlock` (run at boot by `horcrux-measured-unlock`): unseal, load key, mount. If the TPM refuses, the vault stays **locked**; the recovery key opens it
  (`unlock --recovery-key`). It never falls back to an open vault.
* `reseal`: new sealed generation after a deliberate Secure Boot key change; proven before the flip; generation N-1 is kept (a boot-environment rollback
  still finds a key that unseals or the recovery key opens). It needs the recovery key and refuses while the vault is open (the key cannot be checked then).
* Kernel postinst hook `/etc/kernel/postinst.d/90-horcrux-measured`: after a kernel update checks the key still unseals and says so; it never changes the seal.
* `attest quote|verify|status|accept`, API `/api/occlumency/measured`, `/attestation`, `/attestation/bundle?nonce=`, `/attestation/verify`, UI `/system/measured-boot`.

## Why PCR 7 and not 0/2/4

PCR 0/2 (firmware) and 4 (boot loader) change with a firmware or loader update; sealing to them would lock the owner out after a normal update.
PCR 7 changes only with the Secure Boot configuration (keys, db/dbx, enabled or not). PCRs 0/2/4 are refused by the CLI. The attestation reads PCR 0-9, 11, 14 and
reports a change in the boot chain as "boot chain changed" (information, disk unlock unaffected) separately from "unlock policy changed" (vault will stay locked).

## Limits (read these)

* **Secure Boot must be active.** Without it PCR 7 proves nothing; `seal enable` refuses unless `--accept-no-secureboot` ("weak mode", then it only binds the
  vault to this TPM, not to a trusted boot chain).
* **Root-on-ZFS passphrase unlock is NOT implemented.** Only the vault dataset made by `seal enable` is sealed. The root pool's passphrase prompt is unchanged.
* **The attestation key is trust-on-first-use.** It is a deterministic owner-hierarchy key, pinned at first use, not certified by the TPM maker's EK
  certificate. A verifier that was not present at enrolment cannot tell a genuine TPM from software. Quote checks (nonce, signature, PCR digest) are done
  in Rust and tested against a real swtpm quote and tamper cases.
* **Dictionary-attack lockout.** Each unclean restart of a TPM, including a power cut, counts as a failed attempt on real hardware; after enough of them the TPM answers
  "lockout" (0x921) and unlock fails until the lockout clears (`tpm2_dictionarylockout --clear-lockout`, needs the lockout auth) or time passes. The program
  says this in plain words. The recovery key still opens the vault.
* An attacker with the recovery key, or who boots the same signed chain, gets the vault: this is not protection against the running, logged-in machine.

## What is tested, and where

| claim | test |
|---|---|
| seal/unseal/recovery/reseal logic, state migration, refusals | `cargo test -p horcrux-measured` (simulated TPM + ZFS) |
| quote parsing, signature, nonce, tamper | same, incl. a real quote from tpm2-tools 5.7 |
| real tpm2-tools + swtpm: enable, unlock, normal update still unseals, changed PCR 7 refuses and stays locked, recovery, reseal, quote tampering | `tools/measured/test-swtpm.sh` (workflow `occlumency-measured.yml`, job `swtpm`) |
| a PUBLISHED old install, nested KVM with UEFI + swtpm: real `emerge @world` update + reboot keeps the unlock; changed boot loader keeps it; `role migrate` start/back keeps it; added Secure Boot key keeps the vault locked until the recovery key + reseal | `tools/vmtest/scenarios/occlumency_measured.py` (job `nested`) |

Not tested: real hardware, a real signed Secure Boot chain (the nested VM's Secure Boot state is edited with `virt-fw-vars`), TPM firmware quirks, the packaged files as
published by the binhost (the scenario puts the package files from the branch on the old image as an update would).
The first run on a real machine: [design/occlumency-measured-hardware-test.md](design/occlumency-measured-hardware-test.md) (written, **never run**).
