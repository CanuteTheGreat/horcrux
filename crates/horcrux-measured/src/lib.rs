//! Occlumency measured boot (design section 2, milestone M7, docs/OCCLUMENCY-MEASURED.md).
//!
//! Two things, both opt-in (a normal update only installs these files, it never seals, creates a dataset or changes a boot):
//!
//! * **Sealed unlock** ([`seal`]): an encrypted ZFS dataset (the *vault*, where the owner puts domain storage) whose key is sealed to the TPM 2.0 under a PCR policy.
//!   The policy is PCR 7 only (the Secure Boot state and keys, plus PCR 11 when a UKI is used). A kernel or initramfs update does not move PCR 7. A boot loader or shim
//!   that is REWRITTEN on the EFI partition can (shim extends PCR 7 with its SBAT level): [`predict`] works the next boot's value out before the reboot and
//!   [`seal::prepare_reboot`] seals short-lived second copies of the key to it, so a normal update keeps the unlock; PCRs 0, 2 and 4 are refused because firmware and boot-loader updates move them. A failed unseal leaves the vault
//!   LOCKED and says so (recovery key at the console); it never falls back to an unlocked boot.
//! * **Attestation** ([`attest`], [`quote`]): a TPM quote over the boot PCRs signed by a key the TPM derives from its owner seed, verified on the host
//!   (signature, nonce, PCR digest) and compared with the values recorded at enrolment. The same bundle can be handed to a remote verifier.
//!
//! Everything that touches a program (tpm2-tools, zfs, init) goes through [`runner::Runner`], so the logic is tested with scripted fakes and the real thing
//! is tested against swtpm (tools/measured) and in nested KVM (tools/vmtest/scenarios/occlumency_measured.py).

pub mod attest;
pub mod chain;
pub mod cli;
pub mod eventlog;
pub mod harden;
pub mod pcr;
pub mod predict;
pub mod quote;
pub mod runner;
pub mod seal;
pub mod state;
pub mod tpm;

/// Error type used across the crate: a plain-words message for the owner.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Msg(String),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

pub fn err<T>(m: impl Into<String>) -> Result<T> {
    Err(Error::Msg(m.into()))
}
