//! Horcrux Console resume grants (docs/design/horcrux-console.md, C4).
//!
//! A live console session carries a grant: who may see which guest with
//! which rights, signed by the node that authenticated the user. With it a
//! client re-establishes the session on whichever node runs the guest now
//! (after a failover or a migration), through any node of the cluster,
//! without signing in again: the user may have signed in on the node that
//! just failed.
//!
//! * Signed with a key DERIVED from the cluster's service secret (HMAC-
//!   SHA256 over a fixed label), never with a token secret itself: a grant
//!   is not a bearer token anywhere (its claims do not even parse as one),
//!   and only cluster members can mint one.
//! * Short-lived: `exp` is the end of the resume window; the session renews
//!   the grant while it runs, so a grant only outlives its session by the
//!   window.
//! * Revocable: a stopped session's grant id is refused on every node until
//!   it expires (the console broker keeps the list).
use hmac::{Hmac, Mac};
use jsonwebtoken::{decode, encode, Algorithm, DecodingKey, EncodingKey, Header, Validation};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

/// Marks the claims as a console grant (`typ`).
pub const GRANT_TYPE: &str = "hxc-grant";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConsoleGrant {
    /// Always [`GRANT_TYPE`].
    pub typ: String,
    /// Grant id: one per console session lineage (kept across resumes).
    pub gid: String,
    pub vm: String,
    /// User name (the identity every node knows the user by).
    pub user: String,
    /// The user's id on the node that issued the first grant.
    pub uid: String,
    pub input: bool,
    pub clipboard: bool,
    pub mic: bool,
    /// File/drive transfer and print jobs (VM.Console.Files; absent in
    /// grants of nodes before C5 = no).
    #[serde(default)]
    pub files: bool,
    /// USB redirection (VM.Console.USB).
    #[serde(default)]
    pub usb: bool,
    /// Console profile name (`desktop`, `gaming`, `console`).
    pub profile: String,
    /// Node that authenticated the user.
    pub origin: String,
    pub iat: i64,
    pub exp: i64,
}

fn key() -> Vec<u8> {
    let secret = super::auth::cluster_service_secret();
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(secret.as_bytes())
        .expect("HMAC takes any key length");
    m.update(b"horcrux-console-grant/v1");
    m.finalize().into_bytes().to_vec()
}

/// Sign `g` valid for `ttl_secs` from now (sets `typ`, `iat`, `exp`).
pub fn sign(mut g: ConsoleGrant, ttl_secs: i64) -> Result<(String, i64), String> {
    let now = chrono::Utc::now().timestamp();
    g.typ = GRANT_TYPE.to_string();
    g.iat = now;
    g.exp = now + ttl_secs.max(1);
    let exp = g.exp;
    encode(
        &Header::new(Algorithm::HS256),
        &g,
        &EncodingKey::from_secret(&key()),
    )
    .map(|t| (t, exp))
    .map_err(|e| format!("console grant: {e}"))
}

/// Check signature, type and expiry.
pub fn verify(token: &str) -> Result<ConsoleGrant, String> {
    if token.is_empty() || token.len() > 4096 {
        return Err("no console grant".into());
    }
    let mut v = Validation::new(Algorithm::HS256);
    v.validate_exp = true;
    v.leeway = 0;
    v.required_spec_claims = ["exp".to_string()].into_iter().collect();
    let g = decode::<ConsoleGrant>(token, &DecodingKey::from_secret(&key()), &v)
        .map_err(|e| format!("console grant refused: {e}"))?
        .claims;
    if g.typ != GRANT_TYPE {
        return Err("console grant refused: not a console grant".into());
    }
    if g.gid.is_empty() || g.vm.is_empty() || g.user.is_empty() {
        return Err("console grant refused: incomplete".into());
    }
    Ok(g)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn sample() -> ConsoleGrant {
        ConsoleGrant {
            typ: String::new(),
            gid: "g1".into(),
            vm: "vm1".into(),
            user: "alice".into(),
            uid: "u1".into(),
            input: true,
            clipboard: false,
            mic: false,
            files: false,
            usb: false,
            profile: "desktop".into(),
            origin: "node1".into(),
            iat: 0,
            exp: 0,
        }
    }

    #[test]
    fn round_trip_and_tamper() {
        let (t, exp) = sign(sample(), 60).unwrap();
        let g = verify(&t).unwrap();
        assert_eq!(g.vm, "vm1");
        assert_eq!(g.typ, GRANT_TYPE);
        assert_eq!(g.exp, exp);
        // flip one character of the payload: the signature no longer holds
        let mut parts: Vec<String> = t.split('.').map(str::to_string).collect();
        let mut p = parts[1].clone().into_bytes();
        p[5] = if p[5] == b'A' { b'B' } else { b'A' };
        parts[1] = String::from_utf8(p).unwrap();
        assert!(verify(&parts.join(".")).is_err());
        assert!(verify("").is_err());
    }

    #[test]
    fn expired_grants_are_refused() {
        let mut g = sample();
        g.typ = GRANT_TYPE.into();
        g.iat = chrono::Utc::now().timestamp() - 100;
        g.exp = chrono::Utc::now().timestamp() - 1;
        let t = encode(
            &Header::new(Algorithm::HS256),
            &g,
            &EncodingKey::from_secret(&key()),
        )
        .unwrap();
        assert!(verify(&t).unwrap_err().contains("refused"));
    }

    #[test]
    fn a_token_signed_with_the_secret_itself_is_not_a_grant() {
        let mut g = sample();
        g.typ = GRANT_TYPE.into();
        g.exp = chrono::Utc::now().timestamp() + 60;
        let raw = super::super::auth::cluster_service_secret();
        let t = encode(
            &Header::new(Algorithm::HS256),
            &g,
            &EncodingKey::from_secret(raw.as_bytes()),
        )
        .unwrap();
        assert!(verify(&t).is_err());
    }
}
