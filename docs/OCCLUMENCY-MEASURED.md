# Occlumency M7: measured boot, TPM-sealed unlock, attestation

Package `sys-apps/horcrux-measured` (in the set `horcrux-occlumency`) + `horcrux secure measured ...` (crate `crates/horcrux-measured`, part of the normal
`horcrux` package, so an ordinary update delivers it). **Nothing changes until the owner runs `horcrux secure measured seal enable`.**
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
* Kernel postinst hook `/etc/kernel/postinst.d/90-horcrux-measured`: after a kernel update checks the boot files on the EFI partition (see below) and that the key still unseals, and says so; it never changes the sealed policy.
* `prepare-reboot`, `boot-files`, `pcr-events`: prepare the vault for a rewritten boot loader; list the boot files and the SBAT levels they carry; show the firmware event log of a PCR in words (`--diff` between two logs names the event that moved).
* `attest quote|verify|status|accept`, API `/api/occlumency/measured`, `/attestation`, `/attestation/bundle?nonce=`, `/attestation/verify`, UI `/system/measured-boot`.

## Why PCR 7 and not 0/2/4

PCR 0/2 (firmware) and 4 (boot loader) change with a firmware or loader update; sealing to them would lock the owner out after a normal update.
PCR 7 holds the Secure Boot configuration (keys, db/dbx, enabled or not) **and whatever the boot loader chain measures after it**: a kernel or initramfs update never moves it, but a boot loader or shim that is rewritten can (next section). PCRs 0/2/4 are refused by the CLI. The attestation reads PCR 0-9, 11, 14 and
reports a change in the boot chain as "boot chain changed" (information, disk unlock unaffected) separately from "unlock policy changed" (vault will stay locked).

## A boot loader or shim rewritten on the EFI partition moves PCR 7 (measured 2026-12-28)

On a PUBLISHED old install in a nested VM with a software TPM (OVMF, no enrolled keys), `grub-install --removable` replaced the 1,036,008-byte shim at
`EFI/BOOT/BOOTX64.EFI` by a 167,936-byte plain GRUB. After the reboot the sealed vault stayed **locked**. The firmware event logs of the two boots
(`tpm2_eventlog`, kept as evidence in the run) differ in exactly one PCR 7 event, and replaying them gives the live values:

| | events in PCR 7 |
|---|---|
| before (shim) | `SecureBoot`, `PK`, `KEK`, `db`, `dbx`, separator, **event 37: `EV_EFI_VARIABLE_AUTHORITY` `SbatLevel` (shim's vendor GUID 605dab50-e046-4300-abb6-3dd810dd8b23), data `sbat,1,2021030218\n`, sha256 `922e939a...`** |
| after (plain GRUB) | the same six, nothing after the separator |

PCR 7 was `127c18eb...` before and `b5710bf5...` after; the log of the first boot, replayed **without event 37**, gives exactly `b5710bf5...`. (PCRs 4, 8, 9 moved too and PCR 14 went to zero
because shim's own measurements were gone; the policy does not use them.) The running system still unseals until the reboot, because the PCRs have not changed yet:
the old "still unseals" message could not see this.

What the product does now (`crates/horcrux-measured/src/{chain,predict,eventlog}.rs`, `seal::prepare_reboot`):

1. Every boot, the unlock service records a fingerprint of the files under `EFI/` of the EFI partition.
2. **Before the reboot** (the unlock service's stop action at shutdown, which also catches a manual `grub-install`; the kernel hook and the package's `pkg_postinst`
   at once after an update; `horcrux secure measured prepare-reboot` by hand) the files are compared with the fingerprint. If they changed, the program reads this boot's event log,
   checks that replaying it gives the live PCR 7, keeps the firmware configuration events as they are, and works out the values PCR 7 can have at the next boot:
   no shim (configuration only), and a shim carrying each SBAT level found in the new files. Each value gets a **short-lived second sealed copy** of the key.
3. At the next boot the normal copy is tried first, then the prepared ones. The first good unlock seals the key to the new boot (a new generation) and **removes the prepared copies**.
4. **A changed Secure Boot key still locks the vault.** The prepared copies contain the firmware configuration events of this boot; with other keys PCR 7 is another value and no copy opens.
   The protection is the same as before: PCR 7 accepts any boot chain the Secure Boot keys allow.
5. When it cannot predict (no event log, a log that is not this boot's, the key no longer unseals, no copy could be made) it says so in plain words, before the reboot, and says where the recovery key is:
   it was shown once at enrolment; `horcrux secure measured recovery-key` prints it again while the system runs (not after a reboot that locks the vault).

Not covered, said plainly: the firmware's own authority events when Secure Boot is ON and the new loader is signed by a different certificate than the old one (the nested VM has no
enrolled keys, so these events do not exist there; the program keeps the ones of this boot), a shim whose SBAT level is not written in its own file, and
firmware that adds events of its own at the next boot. In those cases the vault may stay locked after the reboot and the recovery key opens it. Real hardware has not been tried.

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
