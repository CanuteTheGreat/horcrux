//! Values for the Active Directory join and leave operations. Each one is a character class that cannot start an option or reach a
//! second argument of `net`; the password is a type of its own that never prints.
use super::{clip, ProtoError};
use serde::{Deserialize, Serialize};

fn dns_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 253
        && s.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
}

checked_string!(
    /// A directory domain (realm) as a DNS name: dot separated labels of letters, digits and inner `-`; no `=`, `%`, `\`, space or
    /// leading `-`, so it can be neither an option nor a `key=value` argument of `net ads join`.
    DirectoryDomain,
    dns_name,
    "a directory domain name"
);
checked_string!(
    /// An administrator account name: letters, digits, `.`, `_`, `-`, `@` (user principal name), not starting with `-` or `@`.
    /// Never `%` (`net -U user%password`), never `\`, space or a line break.
    DirectoryUser,
    |s| !s.is_empty()
        && s.len() <= 64
        && !s.starts_with(['-', '@', '.'])
        && s.matches('@').count() <= 1
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '@')),
    "a directory account name"
);

/// The administrator's password. It reaches `net` on standard input; it is never in an argument list, the environment or a log,
/// and `Debug` does not show it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct DirectoryPassword(String);

impl DirectoryPassword {
    pub fn new(s: &str) -> Result<Self, ProtoError> {
        if s.is_empty() || s.len() > 256 || s.contains(['\0', '\n', '\r']) {
            return Err(ProtoError::Refused(format!(
                "not a directory password ({} bytes)",
                clip(&s.len().to_string())
            )));
        }
        Ok(DirectoryPassword(s.to_string()))
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
}
impl std::fmt::Debug for DirectoryPassword {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DirectoryPassword(***)")
    }
}
impl TryFrom<String> for DirectoryPassword {
    type Error = ProtoError;
    fn try_from(s: String) -> Result<Self, ProtoError> {
        DirectoryPassword::new(&s)
    }
}
impl From<DirectoryPassword> for String {
    fn from(v: DirectoryPassword) -> String {
        v.0
    }
}

checked_string!(
    /// An organisational unit for `net ads join createcomputer=OU`: path segments of letters, digits, `_`, `-`, `.` and inner
    /// spaces separated by `/`; no `=`, `,` or leading `-`, so it stays one `key=value` argument with one value.
    DirectoryOu,
    |s| !s.is_empty()
        && s.len() <= 200
        && !s.starts_with(['-', '/', ' '])
        && !s.ends_with(['/', ' '])
        && !s.contains("//")
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | ' ')),
    "an organisational unit"
);

checked_string!(
    /// The name of a keytab the helper keeps: a lower-case name (`[a-z0-9]`, inner `.`, `_`, `-`), at most 48 characters. It is
    /// never a path. `system` is the node's default keytab (`/etc/krb5.keytab`); every other name is a file of its own in the
    /// helper's keytab directory (`/etc/horcrux/keytabs`, root-owned, closed to the API account).
    KeytabName,
    |s| !s.is_empty()
        && s.len() <= 48
        && s.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
        && !s.contains(".."),
    "a keytab name"
);

checked_string!(
    /// A Kerberos principal `primary[/instance]@REALM`: letters, digits, `.`, `_`, `-`, one `/` at most twice, exactly one `@`.
    /// No space, line break or leading `-`, so it can neither end a `ktutil` input line nor become an option.
    KrbPrincipal,
    |s| {
        let Some((name, realm)) = s.split_once('@') else {
            return false;
        };
        let part = |p: &str| {
            !p.is_empty()
                && p.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        };
        s.len() <= 200
            && !s.starts_with('-')
            && part(realm)
            && name.split('/').count() <= 2
            && name.split('/').all(part)
    },
    "a Kerberos principal"
);

/// Encryption types a keytab entry may be made with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum KrbEnctype {
    #[serde(rename = "aes256-cts-hmac-sha1-96")]
    Aes256Sha1,
    #[serde(rename = "aes128-cts-hmac-sha1-96")]
    Aes128Sha1,
    #[serde(rename = "aes256-cts-hmac-sha384-192")]
    Aes256Sha384,
    #[serde(rename = "aes128-cts-hmac-sha256-128")]
    Aes128Sha256,
    #[serde(rename = "arcfour-hmac")]
    Arcfour,
}

impl KrbEnctype {
    pub fn as_str(self) -> &'static str {
        match self {
            KrbEnctype::Aes256Sha1 => "aes256-cts-hmac-sha1-96",
            KrbEnctype::Aes128Sha1 => "aes128-cts-hmac-sha1-96",
            KrbEnctype::Aes256Sha384 => "aes256-cts-hmac-sha384-192",
            KrbEnctype::Aes128Sha256 => "aes128-cts-hmac-sha256-128",
            KrbEnctype::Arcfour => "arcfour-hmac",
        }
    }
}

/// What `directory_machine` does with the machine account of a joined host (`net ads ...`, `net cache flush`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum MachineVerb {
    DnsRegister {},
    DnsUnregister {},
    ChangeTrustPw {},
    CacheFlush {},
    /// `net ads keytab create -P`, then a copy into the named keytab (root-owned, 0600) unless the name is `system`.
    KeytabCreate {
        name: KeytabName,
    },
    /// `net ads keytab add PRINCIPAL` (the system keytab).
    KeytabAdd {
        principal: KrbPrincipal,
    },
}
