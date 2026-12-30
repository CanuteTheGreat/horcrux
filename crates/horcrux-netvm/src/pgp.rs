//! A deliberately tiny OpenPGP verifier: v4 EdDSA (Ed25519) detached signatures over a binary document, hashed with SHA-256, SHA-384 or SHA-512.
//!
//! Why not gpgv on the host: the signature arrives from the net VM, which is untrusted transport. The host's TCB should not parse
//! attacker-chosen OpenPGP packets with a general implementation. This parser accepts exactly one shape, reads each field with bounds checks,
//! and refuses everything else (other key types, hash algorithms, versions, signature types). The release key
//! (`keys/release-signing.asc`) is an Ed25519 primary key, so nothing more is needed.
//!
//! Packet layout used (RFC 4880 5.2.3, 5.5.2, 5.2.4 and 13.5 for EdDSA): the signed digest is
//! `HASH(document || v4 || type || pubalgo || hashalgo || hashed_len(2) || hashed_subpackets || 0x04 0xFF len(4))` and the
//! Ed25519 signature is made over that digest (HASH is the signature's own hash algorithm).

use ring::{digest, signature};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PgpError {
    #[error("not valid ASCII armor: {0}")]
    Armor(String),
    #[error("malformed OpenPGP data: {0}")]
    Malformed(&'static str),
    #[error("unsupported OpenPGP feature: {0}")]
    Unsupported(&'static str),
    #[error("no usable Ed25519 key in the pinned key file")]
    NoKey,
    #[error("signature does not verify against the pinned key")]
    BadSignature,
}

/// One pinned public key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PubKey {
    pub raw: [u8; 32],
    /// v4 fingerprint (SHA-1 of the key packet, as OpenPGP defines it; used only to NAME the key, never to trust a signature)
    pub fingerprint: String,
}

const OID_ED25519: [u8; 9] = [0x2B, 0x06, 0x01, 0x04, 0x01, 0xDA, 0x47, 0x0F, 0x01];

/// ASCII armor -> binary. Accepts binary input unchanged (first byte has the high bit set).
pub fn dearmor(data: &[u8]) -> Result<Vec<u8>, PgpError> {
    if data.first().map(|b| b & 0x80 != 0).unwrap_or(false) {
        return Ok(data.to_vec());
    }
    use base64::Engine;
    let dec = |b64: &str| {
        base64::engine::general_purpose::STANDARD
            .decode(b64.as_bytes())
            .map_err(|e| PgpError::Armor(e.to_string()))
    };
    let text = std::str::from_utf8(data).map_err(|_| PgpError::Armor("not UTF-8".into()))?;
    let mut in_body = false;
    let mut seen_begin = false;
    let mut b64 = String::new();
    // EVERY armored block of the file counts: a trust file of two keys (the old and the new one during a key change) may be two concatenated
    // `gpg --export --armor` outputs, and reading only the first would silently drop the other key
    let mut out = Vec::new();
    for line in text.lines() {
        let l = line.trim_end();
        if l.starts_with("-----BEGIN PGP") {
            seen_begin = true;
            in_body = false;
            b64.clear();
            continue;
        }
        if l.starts_with("-----END PGP") {
            if seen_begin && !b64.is_empty() {
                out.extend(dec(&b64)?);
            }
            seen_begin = false;
            in_body = false;
            b64.clear();
            continue;
        }
        if !seen_begin {
            continue;
        }
        if !in_body {
            // headers until the first blank line
            if l.is_empty() {
                in_body = true;
            }
            continue;
        }
        if l.starts_with('=') {
            continue; // CRC24 line: the SHA-256 digest and the signature already cover integrity
        }
        b64.push_str(l);
    }
    if seen_begin && !b64.is_empty() {
        out.extend(dec(&b64)?); // a block without its END line
    }
    if out.is_empty() {
        return Err(PgpError::Armor("no armored block".into()));
    }
    Ok(out)
}

struct Packet<'a> {
    tag: u8,
    body: &'a [u8],
}

fn packets(mut d: &[u8]) -> Result<Vec<Packet<'_>>, PgpError> {
    let mut out = Vec::new();
    while !d.is_empty() {
        let hdr = d[0];
        if hdr & 0x80 == 0 {
            return Err(PgpError::Malformed("packet header"));
        }
        let (tag, len, used): (u8, usize, usize) = if hdr & 0x40 != 0 {
            // new format
            let tag = hdr & 0x3F;
            let l1 = *d.get(1).ok_or(PgpError::Malformed("short packet"))? as usize;
            match l1 {
                0..=191 => (tag, l1, 2),
                192..=223 => {
                    let l2 = *d.get(2).ok_or(PgpError::Malformed("short packet"))? as usize;
                    (tag, ((l1 - 192) << 8) + l2 + 192, 3)
                }
                255 => {
                    let b = d.get(2..6).ok_or(PgpError::Malformed("short packet"))?;
                    (
                        tag,
                        u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize,
                        6,
                    )
                }
                _ => return Err(PgpError::Unsupported("partial body lengths")),
            }
        } else {
            let tag = (hdr >> 2) & 0x0F;
            match hdr & 3 {
                0 => (
                    tag,
                    *d.get(1).ok_or(PgpError::Malformed("short packet"))? as usize,
                    2,
                ),
                1 => {
                    let b = d.get(1..3).ok_or(PgpError::Malformed("short packet"))?;
                    (tag, u16::from_be_bytes([b[0], b[1]]) as usize, 3)
                }
                2 => {
                    let b = d.get(1..5).ok_or(PgpError::Malformed("short packet"))?;
                    (
                        tag,
                        u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize,
                        5,
                    )
                }
                _ => return Err(PgpError::Unsupported("indeterminate length")),
            }
        };
        let end = used.checked_add(len).ok_or(PgpError::Malformed("length"))?;
        let body = d
            .get(used..end)
            .ok_or(PgpError::Malformed("packet longer than data"))?;
        out.push(Packet { tag, body });
        d = &d[end..];
    }
    Ok(out)
}

fn mpi(d: &[u8]) -> Result<(&[u8], &[u8]), PgpError> {
    let h = d.get(..2).ok_or(PgpError::Malformed("mpi"))?;
    let bits = u16::from_be_bytes([h[0], h[1]]) as usize;
    let n = bits.div_ceil(8);
    let v = d.get(2..2 + n).ok_or(PgpError::Malformed("mpi body"))?;
    Ok((v, &d[2 + n..]))
}

fn left_pad32(v: &[u8]) -> Result<[u8; 32], PgpError> {
    if v.len() > 32 {
        return Err(PgpError::Malformed("mpi longer than 32 bytes"));
    }
    let mut o = [0u8; 32];
    o[32 - v.len()..].copy_from_slice(v);
    Ok(o)
}

/// All Ed25519 public keys (primary or subkey packets) in a key file (armored or binary).
pub fn parse_keys(file: &[u8]) -> Result<Vec<PubKey>, PgpError> {
    let bin = dearmor(file)?;
    let mut keys = Vec::new();
    for p in packets(&bin)? {
        if p.tag != 6 && p.tag != 14 {
            continue;
        }
        let b = p.body;
        if b.len() < 6 || b[0] != 4 || b[5] != 22 {
            continue; // not a v4 EdDSA key: skipped, not an error (a key file may carry other keys)
        }
        let oid_len = *b.get(6).ok_or(PgpError::Malformed("key oid"))? as usize;
        if b.get(7..7 + oid_len) != Some(&OID_ED25519[..]) {
            continue;
        }
        let (q, _rest) = mpi(&b[7 + oid_len..])?;
        if q.len() != 33 || q[0] != 0x40 {
            return Err(PgpError::Malformed("ed25519 point"));
        }
        let mut raw = [0u8; 32];
        raw.copy_from_slice(&q[1..]);
        let mut fp_in = vec![0x99u8, (b.len() >> 8) as u8, b.len() as u8];
        fp_in.extend_from_slice(b);
        let fp = digest::digest(&digest::SHA1_FOR_LEGACY_USE_ONLY, &fp_in);
        keys.push(PubKey {
            raw,
            fingerprint: hex::encode_upper(fp.as_ref()),
        });
    }
    if keys.is_empty() {
        return Err(PgpError::NoKey);
    }
    Ok(keys)
}

/// Verify a detached signature (armored or binary) over `document` with any of the pinned `keys`. Returns the key that signed.
pub fn verify_detached<'k>(
    document: &[u8],
    sig_file: &[u8],
    keys: &'k [PubKey],
) -> Result<&'k PubKey, PgpError> {
    let bin = dearmor(sig_file)?;
    let pk = packets(&bin)?;
    let sig = match pk.as_slice() {
        [p] if p.tag == 2 => p.body,
        _ => return Err(PgpError::Malformed("expected exactly one signature packet")),
    };
    if sig.len() < 10 {
        return Err(PgpError::Malformed("short signature"));
    }
    if sig[0] != 4 {
        return Err(PgpError::Unsupported("signature version (v4 only)"));
    }
    if sig[1] != 0x00 {
        return Err(PgpError::Unsupported(
            "signature type (binary document only)",
        ));
    }
    if sig[2] != 22 {
        return Err(PgpError::Unsupported("public-key algorithm (EdDSA only)"));
    }
    // gpg signs with SHA-512 by default for Ed25519 keys; the digest the signature covers is made with that algorithm
    let alg = match sig[3] {
        8 => &digest::SHA256,
        9 => &digest::SHA384,
        10 => &digest::SHA512,
        _ => {
            return Err(PgpError::Unsupported(
                "hash algorithm (SHA-256, SHA-384 or SHA-512 only)",
            ))
        }
    };
    let hlen = u16::from_be_bytes([sig[4], sig[5]]) as usize;
    let hashed_end = 6 + hlen;
    let hashed = sig
        .get(..hashed_end)
        .ok_or(PgpError::Malformed("hashed subpackets"))?;
    let ulen_b = sig
        .get(hashed_end..hashed_end + 2)
        .ok_or(PgpError::Malformed("unhashed length"))?;
    let ulen = u16::from_be_bytes([ulen_b[0], ulen_b[1]]) as usize;
    let after = hashed_end + 2 + ulen;
    let tail = sig
        .get(after..)
        .ok_or(PgpError::Malformed("unhashed subpackets"))?;
    if tail.len() < 2 {
        return Err(PgpError::Malformed("no hash prefix"));
    }
    let left16 = [tail[0], tail[1]];
    let (r, rest) = mpi(&tail[2..])?;
    let (s, rest) = mpi(rest)?;
    if !rest.is_empty() {
        return Err(PgpError::Malformed("trailing bytes in signature"));
    }
    let mut sig64 = [0u8; 64];
    sig64[..32].copy_from_slice(&left_pad32(r)?);
    sig64[32..].copy_from_slice(&left_pad32(s)?);

    let mut ctx = digest::Context::new(alg);
    ctx.update(document);
    ctx.update(hashed);
    ctx.update(&[0x04, 0xFF]);
    ctx.update(&(hashed.len() as u32).to_be_bytes());
    let dg = ctx.finish();
    if dg.as_ref()[..2] != left16 {
        return Err(PgpError::BadSignature);
    }
    for k in keys {
        let pkey = signature::UnparsedPublicKey::new(&signature::ED25519, &k.raw);
        if pkey.verify(dg.as_ref(), &sig64).is_ok() {
            return Ok(k);
        }
    }
    Err(PgpError::BadSignature)
}

#[cfg(test)]
mod tests {
    use super::*;
    const KEY_ASC: &[u8] = include_bytes!("../tests/fixtures/testkey.asc");
    const KEY_BIN: &[u8] = include_bytes!("../tests/fixtures/testkey.pgp");
    const DOC: &[u8] = include_bytes!("../tests/fixtures/manifest.json");
    const SIG_BIN: &[u8] = include_bytes!("../tests/fixtures/manifest.json.sig");
    const SIG_ASC: &[u8] = include_bytes!("../tests/fixtures/manifest.json.asc");
    const RELEASE: &[u8] = include_bytes!("../tests/fixtures/release-signing.asc");

    #[test]
    fn sha512_and_sha384_signatures_verify_and_sha1_is_refused() {
        let keys = parse_keys(include_bytes!("../tests/fixtures/sha512-key.asc")).unwrap();
        let doc = include_bytes!("../tests/fixtures/sha512-doc.json");
        for sig in [
            &include_bytes!("../tests/fixtures/sha512-doc.json.sig")[..],
            &include_bytes!("../tests/fixtures/sha384-doc.json.sig")[..],
        ] {
            assert!(verify_detached(doc, sig, &keys).is_ok());
            let mut other = doc.to_vec();
            other[3] ^= 1;
            assert!(verify_detached(&other, sig, &keys).is_err());
        }
        assert!(matches!(
            verify_detached(
                doc,
                include_bytes!("../tests/fixtures/sha1-doc.json.sig"),
                &keys
            ),
            Err(PgpError::Unsupported(_)) | Err(PgpError::Malformed(_))
        ));
    }

    #[test]
    fn the_pinned_release_key_parses_and_has_the_published_fingerprint() {
        let k = parse_keys(RELEASE).unwrap();
        assert_eq!(k.len(), 1);
        // SECURITY.md: 5439 3549 39B9 C055 2A68  E9BB E323 A6A3 AC0A 6506
        assert_eq!(k[0].fingerprint, "5439354939B9C0552A68E9BBE323A6A3AC0A6506");
    }

    #[test]
    fn a_trust_file_of_two_concatenated_armored_keys_pins_both() {
        // the old and the new key during a key change, as two `gpg --export --armor` outputs one after the other: BOTH are pinned
        let mut both = RELEASE.to_vec();
        both.extend_from_slice(b"\n");
        both.extend_from_slice(KEY_ASC);
        let k = parse_keys(&both).unwrap();
        assert_eq!(k.len(), 2, "the second armored block must not be dropped");
        assert_eq!(k[0].fingerprint, "5439354939B9C0552A68E9BBE323A6A3AC0A6506");
        assert_eq!(k[1], parse_keys(KEY_ASC).unwrap()[0]);
        // a signature of the second key verifies against the pair, and against the first key alone it does not
        assert!(verify_detached(DOC, SIG_ASC, &k).is_ok());
        assert!(verify_detached(DOC, SIG_ASC, &k[..1]).is_err());
    }

    #[test]
    fn a_real_gpg_signature_verifies_armored_and_binary() {
        let keys = parse_keys(KEY_ASC).unwrap();
        assert_eq!(keys, parse_keys(KEY_BIN).unwrap());
        assert_eq!(verify_detached(DOC, SIG_BIN, &keys).unwrap(), &keys[0]);
        assert_eq!(verify_detached(DOC, SIG_ASC, &keys).unwrap(), &keys[0]);
    }

    #[test]
    fn a_changed_document_or_a_different_key_does_not_verify() {
        let keys = parse_keys(KEY_ASC).unwrap();
        assert_eq!(
            verify_detached(b"{\"files\":[1]}", SIG_BIN, &keys),
            Err(PgpError::BadSignature)
        );
        let other = parse_keys(RELEASE).unwrap();
        assert_eq!(
            verify_detached(DOC, SIG_BIN, &other),
            Err(PgpError::BadSignature)
        );
        let mut flipped = SIG_BIN.to_vec();
        let n = flipped.len();
        flipped[n - 3] ^= 1;
        assert!(verify_detached(DOC, &flipped, &keys).is_err());
    }

    #[test]
    fn malformed_input_is_an_error_never_a_panic() {
        let keys = parse_keys(KEY_ASC).unwrap();
        for cut in 0..SIG_BIN.len() {
            let _ = verify_detached(DOC, &SIG_BIN[..cut], &keys);
        }
        // every single-byte corruption of the signature packet fails, except inside the UNHASHED subpackets (issuer hint only: by definition not covered)
        let body_off = SIG_BIN.len() - packets(SIG_BIN).unwrap()[0].body.len();
        let hl = u16::from_be_bytes([SIG_BIN[body_off + 4], SIG_BIN[body_off + 5]]) as usize;
        let u0 = body_off + 6 + hl;
        let ul = u16::from_be_bytes([SIG_BIN[u0], SIG_BIN[u0 + 1]]) as usize;
        for i in 0..SIG_BIN.len() {
            if i >= u0 + 2 && i < u0 + 2 + ul {
                continue;
            }
            let mut s = SIG_BIN.to_vec();
            s[i] ^= 0xFF;
            assert!(
                verify_detached(DOC, &s, &keys).is_err(),
                "byte {i} corrupted still verified"
            );
        }
        assert!(parse_keys(b"").is_err());
        assert!(parse_keys(
            b"-----BEGIN PGP PUBLIC KEY BLOCK-----\n\n!!!\n-----END PGP PUBLIC KEY BLOCK-----"
        )
        .is_err());
        assert!(verify_detached(DOC, &[0x88, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF], &keys).is_err());
    }

    #[test]
    fn only_the_one_supported_signature_shape_is_accepted() {
        let keys = parse_keys(KEY_ASC).unwrap();
        // two packets (the same signature twice) is not "exactly one signature packet"
        let mut two = SIG_BIN.to_vec();
        two.extend_from_slice(SIG_BIN);
        assert_eq!(
            verify_detached(DOC, &two, &keys),
            Err(PgpError::Malformed("expected exactly one signature packet"))
        );
    }
}
