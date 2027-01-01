//! Client-side encryption of offsite copies.
//!
//! The key never goes to the target. What goes up is sealed here first, so
//! nobody who can read the bucket (the provider, a thief with the access
//! key) sees anything but random bytes and object sizes.
//!
//! * One 256-bit master key per target. Two subkeys come from it with
//!   HMAC-SHA256: one encrypts (AES-256-GCM), one names dedup chunks.
//! * Every object, or every upload part of a large archive, is one sealed
//!   blob: `nonce(12) || ciphertext || tag(16)`. The object's own key (and
//!   the part number) is the AAD, so a blob cannot be moved to another name
//!   and still open.
//! * A dedup chunk is named by HMAC(name key, SHA-256 of its plaintext):
//!   identical chunks still deduplicate, but the name reveals nothing that
//!   can be checked against a known file.
//! * The customer gets the key once, as a recovery key
//!   (`HXRK-` + 64 hex in groups + checksum); see `recovery_key`. A node
//!   that knows only the target and that key can read everything.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use hmac::{Hmac, Mac};
use horcrux_common::{Error, Result};
use rand::RngCore;
use sha2::{Digest, Sha256};

/// Bytes a sealed blob is larger than its plaintext.
pub const OVERHEAD: usize = 12 + 16;

#[derive(Clone)]
pub struct Seal {
    enc: [u8; 32],
    name: [u8; 32],
    fingerprint: String,
}

fn hmac(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("any key length");
    m.update(data);
    m.finalize().into_bytes().into()
}

impl Seal {
    pub fn from_master(master: &[u8; 32]) -> Self {
        Self {
            enc: hmac(master, b"horcrux-offsite-enc-v1"),
            name: hmac(master, b"horcrux-offsite-name-v1"),
            // public: identifies the key (so a wrong recovery key is caught
            // before anything is decrypted); reveals nothing usable
            fingerprint: hex::encode(&hmac(master, b"horcrux-offsite-fp-v1")[..8]),
        }
    }

    pub fn generate() -> ([u8; 32], Self) {
        let mut k = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut k);
        let s = Self::from_master(&k);
        (k, s)
    }

    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// Seal `plain` for the object `aad` (key, plus part number for parts).
    pub fn seal(&self, aad: &str, plain: &[u8]) -> Result<Vec<u8>> {
        let cipher = Aes256Gcm::new_from_slice(&self.enc).expect("32 bytes");
        let mut nonce = [0u8; 12];
        rand::thread_rng().fill_bytes(&mut nonce);
        let ct = cipher
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: plain,
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| Error::System("encryption failed".into()))?;
        let mut out = Vec::with_capacity(12 + ct.len());
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ct);
        Ok(out)
    }

    pub fn open(&self, aad: &str, blob: &[u8]) -> Result<Vec<u8>> {
        if blob.len() < OVERHEAD {
            return Err(Error::System("encrypted object is too short".into()));
        }
        let cipher = Aes256Gcm::new_from_slice(&self.enc).expect("32 bytes");
        cipher
            .decrypt(
                Nonce::from_slice(&blob[..12]),
                Payload {
                    msg: &blob[12..],
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| {
                Error::System(
                    "cannot decrypt: wrong key, or the object was changed or moved at the target"
                        .into(),
                )
            })
    }

    /// Object name for a chunk whose plaintext hash is `hash`.
    pub fn chunk_name(&self, hash: &str) -> String {
        hex::encode(hmac(&self.name, hash.as_bytes()))
    }
}

/// `HXRK-xxxxxxxx-…-cccc`: 64 hex digits in 8 groups plus a 4-digit checksum,
/// for writing down or printing.
pub fn recovery_key(master: &[u8; 32]) -> String {
    let h = hex::encode(master);
    let groups: Vec<&str> = (0..8).map(|i| &h[i * 8..i * 8 + 8]).collect();
    let sum = hex::encode(&Sha256::digest(master)[..2]);
    format!("HXRK-{}-{}", groups.join("-"), sum)
}

pub fn parse_recovery_key(s: &str) -> Result<[u8; 32]> {
    let t: String = s.trim().chars().filter(|c| !c.is_whitespace()).collect();
    let body = t
        .strip_prefix("HXRK-")
        .ok_or_else(|| Error::Validation("a recovery key starts with HXRK-".into()))?;
    let parts: Vec<&str> = body.split('-').collect();
    if parts.len() != 9 {
        return Err(Error::Validation("the recovery key is incomplete".into()));
    }
    let raw = hex::decode(parts[..8].concat().to_lowercase()).map_err(|_| {
        Error::Validation("the recovery key has characters that are not hex".into())
    })?;
    let key: [u8; 32] = raw
        .try_into()
        .map_err(|_| Error::Validation("the recovery key has the wrong length".into()))?;
    if hex::encode(&Sha256::digest(key)[..2]) != parts[8].to_lowercase() {
        return Err(Error::Validation(
            "the recovery key checksum does not match: a digit was mistyped".into(),
        ));
    }
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_roundtrip_and_binding() {
        let (_, s) = Seal::generate();
        let blob = s.seal("p/backups/1/meta.json", b"hello").unwrap();
        assert_eq!(blob.len(), 5 + OVERHEAD);
        assert!(!blob.windows(5).any(|w| w == b"hello"));
        assert_eq!(s.open("p/backups/1/meta.json", &blob).unwrap(), b"hello");
        // moved to another name: refused
        assert!(s.open("p/backups/2/meta.json", &blob).is_err());
        // flipped bit: refused
        let mut bad = blob.clone();
        bad[20] ^= 1;
        assert!(s.open("p/backups/1/meta.json", &bad).is_err());
        // other key: refused
        let (_, other) = Seal::generate();
        assert!(other.open("p/backups/1/meta.json", &blob).is_err());
        // same plaintext seals differently each time
        assert_ne!(s.seal("a", b"x").unwrap(), s.seal("a", b"x").unwrap());
    }

    #[test]
    fn chunk_names_are_stable_and_hide_the_hash() {
        let (k, s) = Seal::generate();
        let h = hex::encode(Sha256::digest(b"chunk"));
        assert_eq!(s.chunk_name(&h), Seal::from_master(&k).chunk_name(&h));
        assert_ne!(s.chunk_name(&h), h);
        let (_, other) = Seal::generate();
        assert_ne!(s.chunk_name(&h), other.chunk_name(&h));
    }

    #[test]
    fn recovery_key_roundtrip_and_typos() {
        let (k, _) = Seal::generate();
        let r = recovery_key(&k);
        assert!(r.starts_with("HXRK-"));
        assert_eq!(parse_recovery_key(&r).unwrap(), k);
        assert_eq!(
            parse_recovery_key(&format!("  {}\n", r.to_uppercase())).unwrap(),
            k
        );
        let mut typo = r.clone().into_bytes();
        typo[8] = if typo[8] == b'0' { b'1' } else { b'0' };
        assert!(parse_recovery_key(&String::from_utf8(typo).unwrap()).is_err());
        assert!(parse_recovery_key("nonsense").is_err());
    }
}
