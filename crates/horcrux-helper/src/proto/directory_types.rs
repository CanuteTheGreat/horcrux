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
