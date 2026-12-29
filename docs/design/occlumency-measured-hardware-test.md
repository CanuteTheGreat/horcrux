# hardware-test.md: measured boot on one spare machine (NEVER RUN)

Written 2026-12-27. Nobody has executed this. Use ONE spare machine with a TPM 2.0, UEFI, Secure Boot enabled with a trusted chain, and an installed Horcrux on ZFS
with nothing on it you need. Not a daily-use laptop. Stop at any step that does not match; report, do not improvise.

1. Read-only first: `horcrux measured preflight` and `horcrux measured status`. Expect: TPM found, Secure Boot active, no vault. Save the output.
   Also `tpm2_pcrread sha256:0,2,4,7` on the machine: note the values.
2. `horcrux measured attest quote` then `horcrux measured attest verify` (needs a nonce from the page). Expect ok / "no-baseline".
3. `horcrux measured seal enable`. Write down the recovery key on paper. Expect the vault dataset created and open.
4. Put a marker file in the vault. Reboot. Expect the vault open without a prompt (`horcrux measured status`: "unseals").
5. Normal update (`emerge -vuUND @world`) including a kernel; before rebooting run `horcrux measured prepare-reboot` and read what it says (it names changed boot files and says whether copies were prepared); reboot. Expect the vault still opens by itself. If not: stop, note `status` and `horcrux measured pcr-events`, and open with the recovery key.
6. Firmware settings: change one Secure Boot key (or turn Secure Boot off), boot. Expect the vault LOCKED and the plain-words reason; the recovery key opens it. Restore the setting; expect auto-unlock again.
7. Power cut during boot 3 times (unplug at the loader). Expect unlock still works; if the TPM says "lockout", record it and clear it as in OCCLUMENCY-MEASURED.md.
8. `horcrux measured seal disable`; confirm the vault data is intact and the key is removed from the TPM.
Report: per step pass/fail, the PCR 7 values before/after step 6, TPM vendor/firmware version.
