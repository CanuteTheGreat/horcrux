//! Verification of a TPM 2.0 quote, in pure Rust: TPMS_ATTEST parsing, the ECDSA P-256 signature of the attestation key, the nonce (freshness) and the
//! PCR digest. Input is untrusted (it may come from a remote machine): every length is bounds-checked and nothing panics.
use crate::{err, Result};
use ring::digest::{digest, SHA256};
use ring::signature::{UnparsedPublicKey, ECDSA_P256_SHA256_FIXED};
use std::collections::BTreeMap;

const MAGIC: u32 = 0xff54_4347;
const TYPE_QUOTE: u16 = 0x8018;
const ALG_SHA256: u16 = 0x000b;
const ALG_ECDSA: u16 = 0x0018;

#[derive(Debug, Clone, PartialEq)]
pub struct Attest {
    pub extra_data: Vec<u8>,
    pub reset_count: u32,
    pub restart_count: u32,
    pub firmware: u64,
    pub pcr_select: Vec<u8>,
    pub pcr_digest: Vec<u8>,
}

struct Rd<'a>(&'a [u8], usize);

impl<'a> Rd<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.1.checked_add(n).filter(|e| *e <= self.0.len());
        match end {
            Some(e) => {
                let s = &self.0[self.1..e];
                self.1 = e;
                Ok(s)
            }
            None => err("quote: truncated"),
        }
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_be_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn sized(&mut self) -> Result<&'a [u8]> {
        let n = self.u16()? as usize;
        self.take(n)
    }
}

pub fn parse_attest(m: &[u8]) -> Result<Attest> {
    let mut r = Rd(m, 0);
    if r.u32()? != MAGIC {
        return err("quote: not a TPM attestation structure (bad magic)");
    }
    if r.u16()? != TYPE_QUOTE {
        return err("quote: the structure is not a quote");
    }
    let _signer = r.sized()?;
    let extra_data = r.sized()?.to_vec();
    let _clock = r.u64()?;
    let reset_count = r.u32()?;
    let restart_count = r.u32()?;
    let _safe = r.u8()?;
    let firmware = r.u64()?;
    let count = r.u32()?;
    if count != 1 {
        return err("quote: more than one PCR bank selected");
    }
    if r.u16()? != ALG_SHA256 {
        return err("quote: not the sha256 bank");
    }
    let sz = r.u8()? as usize;
    let bitmap = r.take(sz)?;
    let pcr_select: Vec<u8> = (0..sz * 8)
        .filter(|i| bitmap[i / 8] & (1 << (i % 8)) != 0)
        .map(|i| i as u8)
        .collect();
    let pcr_digest = r.sized()?.to_vec();
    if r.1 != m.len() {
        return err("quote: trailing bytes after the attestation structure");
    }
    Ok(Attest {
        extra_data,
        reset_count,
        restart_count,
        firmware,
        pcr_select,
        pcr_digest,
    })
}

/// TPMT_SIGNATURE (ecdsa, sha256) -> r||s, 64 bytes
pub fn sig_fixed(sig: &[u8]) -> Result<Vec<u8>> {
    let mut r = Rd(sig, 0);
    if r.u16()? != ALG_ECDSA {
        return err("quote signature: not ECDSA");
    }
    if r.u16()? != ALG_SHA256 {
        return err("quote signature: not SHA-256");
    }
    let (a, b) = (r.sized()?, r.sized()?);
    if r.1 != sig.len() || a.len() > 32 || b.len() > 32 {
        return err("quote signature: malformed");
    }
    let mut out = vec![0u8; 64];
    out[32 - a.len()..32].copy_from_slice(a);
    out[64 - b.len()..].copy_from_slice(b);
    Ok(out)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Verified {
    pub attest: Attest,
    pub pcrs: BTreeMap<u8, String>,
}

/// Verify (message, signature) with the pinned AK point, the expected nonce and the claimed PCR values. Returns the values only when everything holds.
pub fn verify(
    ak_point: &[u8],
    message: &[u8],
    signature: &[u8],
    nonce: &[u8],
    pcrs: &BTreeMap<u8, String>,
) -> Result<Verified> {
    if ak_point.len() != 65 || ak_point[0] != 4 {
        return err("the attestation key is not an uncompressed P-256 point");
    }
    let sig = sig_fixed(signature)?;
    UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, ak_point)
        .verify(message, &sig)
        .map_err(|_| {
            crate::Error::Msg(
                "the quote signature is not valid for the pinned attestation key".into(),
            )
        })?;
    let a = parse_attest(message)?;
    if a.extra_data != nonce {
        return err("the quote does not contain the nonce that was asked for (a replayed quote?)");
    }
    let mut cat = Vec::new();
    for n in &a.pcr_select {
        match pcrs.get(n) {
            Some(h) => cat.extend(
                hex::decode(h).map_err(|_| crate::Error::Msg(format!("PCR {n} is not hex")))?,
            ),
            None => {
                return err(format!(
                    "the quote covers PCR {n} but its value was not supplied"
                ))
            }
        }
    }
    if pcrs.len() != a.pcr_select.len() {
        return err("PCR values were supplied that the quote does not cover");
    }
    if digest(&SHA256, &cat).as_ref() != a.pcr_digest.as_slice() {
        return err("the PCR values do not match the digest the TPM signed");
    }
    Ok(Verified {
        attest: a,
        pcrs: pcrs.clone(),
    })
}

/// A software attestation key that signs quotes like a TPM does (tests of this crate and of the API that serves the page).
#[cfg(any(test, feature = "test-util"))]
pub mod testutil {
    use super::*;
    use ring::rand::SystemRandom;
    use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};

    pub struct Ak(pub EcdsaKeyPair);
    impl Ak {
        #[allow(clippy::new_without_default)]
        pub fn new() -> Ak {
            let rng = SystemRandom::new();
            let pk = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
            Ak(
                EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pk.as_ref(), &rng)
                    .unwrap(),
            )
        }
        pub fn point(&self) -> Vec<u8> {
            self.0.public_key().as_ref().to_vec()
        }
        /// build a TPMS_ATTEST quote + TPMT_SIGNATURE for these PCR values, like a TPM would
        pub fn quote(&self, nonce: &[u8], pcrs: &BTreeMap<u8, String>) -> (Vec<u8>, Vec<u8>) {
            let mut m = Vec::new();
            m.extend(MAGIC.to_be_bytes());
            m.extend(TYPE_QUOTE.to_be_bytes());
            m.extend(34u16.to_be_bytes());
            m.extend([0u8; 34]);
            m.extend((nonce.len() as u16).to_be_bytes());
            m.extend(nonce);
            m.extend(1234u64.to_be_bytes());
            m.extend(3u32.to_be_bytes());
            m.extend(4u32.to_be_bytes());
            m.push(1);
            m.extend(0x1020_3040u64.to_be_bytes());
            m.extend(1u32.to_be_bytes());
            m.extend(ALG_SHA256.to_be_bytes());
            let mut bm = [0u8; 3];
            let mut cat = Vec::new();
            for (n, h) in pcrs {
                bm[(*n / 8) as usize] |= 1 << (n % 8);
                cat.extend(hex::decode(h).unwrap());
            }
            m.push(3);
            m.extend(bm);
            m.extend(32u16.to_be_bytes());
            m.extend(digest(&SHA256, &cat).as_ref());
            let s = self.0.sign(&SystemRandom::new(), &m).unwrap();
            let s = s.as_ref();
            let mut sig = Vec::new();
            sig.extend(ALG_ECDSA.to_be_bytes());
            sig.extend(ALG_SHA256.to_be_bytes());
            sig.extend(32u16.to_be_bytes());
            sig.extend(&s[..32]);
            sig.extend(32u16.to_be_bytes());
            sig.extend(&s[32..]);
            (m, sig)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testutil::Ak;
    use super::*;

    fn pcrs() -> BTreeMap<u8, String> {
        [
            (0u8, "11".repeat(32)),
            (7, "22".repeat(32)),
            (9, "33".repeat(32)),
        ]
        .into_iter()
        .collect()
    }

    #[test]
    fn good_quote_verifies() {
        let ak = Ak::new();
        let (m, s) = ak.quote(b"nonce-123", &pcrs());
        let v = verify(&ak.point(), &m, &s, b"nonce-123", &pcrs()).unwrap();
        assert_eq!(v.attest.pcr_select, vec![0, 7, 9]);
        assert_eq!(v.attest.reset_count, 3);
    }

    #[test]
    fn every_tamper_is_refused() {
        let ak = Ak::new();
        let (m, s) = ak.quote(b"n1", &pcrs());
        let e = |r: Result<Verified>| r.unwrap_err().to_string();
        assert!(
            e(verify(&ak.point(), &m, &s, b"n2", &pcrs())).contains("nonce"),
            "replay with another nonce"
        );
        let mut p2 = pcrs();
        p2.insert(7, "99".repeat(32));
        assert!(
            e(verify(&ak.point(), &m, &s, b"n1", &p2)).contains("do not match the digest"),
            "changed PCR 7"
        );
        let mut p3 = pcrs();
        p3.remove(&9);
        assert!(e(verify(&ak.point(), &m, &s, b"n1", &p3)).contains("value was not supplied"));
        let mut p4 = pcrs();
        p4.insert(11, "00".repeat(32));
        assert!(e(verify(&ak.point(), &m, &s, b"n1", &p4)).contains("does not cover"));
        let other = Ak::new();
        assert!(
            e(verify(&other.point(), &m, &s, b"n1", &pcrs())).contains("signature"),
            "another key"
        );
        let mut m2 = m.clone();
        m2[20] ^= 1;
        assert!(
            e(verify(&ak.point(), &m2, &s, b"n1", &pcrs())).contains("signature"),
            "message flipped"
        );
        let mut s2 = s.clone();
        let l = s2.len();
        s2[l - 1] ^= 1;
        assert!(
            e(verify(&ak.point(), &m, &s2, b"n1", &pcrs())).contains("signature"),
            "signature flipped"
        );
        assert!(verify(&[4u8; 10], &m, &s, b"n1", &pcrs()).is_err());
    }

    #[test]
    fn garbage_never_panics() {
        let ak = Ak::new();
        let (m, s) = ak.quote(b"n", &pcrs());
        for cut in 0..m.len() {
            assert!(parse_attest(&m[..cut]).is_err(), "cut {cut}");
        }
        for cut in 0..s.len() {
            assert!(sig_fixed(&s[..cut]).is_err(), "sig cut {cut}");
        }
        let mut x = m.clone();
        x.push(0);
        assert!(parse_attest(&x).is_err());
        for i in 0..m.len() {
            let mut y = m.clone();
            y[i] = y[i].wrapping_add(1);
            let _ = parse_attest(&y); // may or may not parse, must not panic
        }
    }

    #[test]
    fn parses_a_real_swtpm_quote() {
        // captured from tpm2_quote 5.7 on swtpm (nonce 0011223344556677, PCRs 0 and 7, both all zero)
        let m = hex::decode(concat!(
            "ff54434780180022000b1225a779aa290eee1c2b4eb84f4283bf878e06baa67bad80b7d0af17319dbad1",
            "00080011223344556677",
            "000000000000040c",
            "5e968979",
            "24a9e397",
            "01",
            "8ae058ec667395ff",
            "00000001000b03810000",
            "0020f5a5fd42d16a20302798ef6ed309979b43003d2320d9f0e8ea9831a92759fb4b"
        ))
        .unwrap();
        let a = parse_attest(&m).unwrap();
        assert_eq!(a.extra_data, hex::decode("0011223344556677").unwrap());
        assert_eq!(a.pcr_select, vec![0, 7]);
        assert_eq!(a.firmware, 0x8ae058ec667395ff);
        assert_eq!(
            digest(&SHA256, &[0u8; 64]).as_ref(),
            a.pcr_digest.as_slice(),
            "digest of two all-zero PCRs"
        );
        // and a real TPMT_SIGNATURE (ecdsa, sha256, r and s of 32 bytes)
        let sig = hex::decode("0018000b0020635767 49a1cf2e548588d7b6c00771c1e09175158c9da45d09797152cd7934320020cfe4354dcf12722479eb4c26c58ee5fe79e4747163ef9caf90b55870 8aed3437".replace(' ', "")).unwrap();
        assert_eq!(sig_fixed(&sig).unwrap().len(), 64);
    }
}
