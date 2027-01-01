//! Values of the three NAS operations: `nas_user` (accounts and groups of the NAS), `path_acl` (owner, mode and ACL of a path below
//! the policy's NAS roots) and `config_install` / `config_remove` (the include files of the NAS services).
//!
//! Every name is a character class that cannot start an option, reach a second argument or a second line of a file; the password is a
//! type of its own that never prints. Whether a value is allowed *here* (the account is a NAS account, the path lies below a root) is
//! decided later, in `ops::nas`, against the root-owned policy.
use super::{clip, AbsPath, ProtoError};
use serde::{Deserialize, Serialize};

checked_string!(
    /// An account or group name of the NAS: a letter or `_`, then letters, digits, `_`, `-`, `.`; at most 32; no trailing `.`.
    /// It can be neither an option (no leading `-`) nor `user:group` (no `:`).
    NasName,
    |s| !s.is_empty()
        && s.len() <= 32
        && s.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && !s.ends_with('.')
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.')),
    "a NAS account or group name"
);
checked_string!(
    /// The owner or group of a path: a NasName, or a number (an id of a virtual user).
    NasOwner,
    |s| (!s.is_empty() && s.len() <= 10 && s.bytes().all(|c| c.is_ascii_digit()))
        || (!s.is_empty()
            && s.len() <= 32
            && s.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && !s.ends_with('.')
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))),
    "an owner or group name or id"
);
checked_string!(
    /// A login shell: one of the few a NAS account may have.
    NasShell,
    |s| matches!(
        s,
        "/sbin/nologin"
            | "/usr/sbin/nologin"
            | "/bin/false"
            | "/usr/bin/false"
            | "/bin/bash"
            | "/usr/bin/bash"
            | "/bin/sh"
            | "/usr/bin/sh"
    ),
    "a permitted login shell"
);
checked_string!(
    /// The comment (GECOS) of an account: one line, at most 100 characters, no `:`, `,` or `\`.
    NasComment,
    |s| s.len() <= 100
        && !s.starts_with('-')
        && !s
            .chars()
            .any(|c| c.is_control() || matches!(c, ':' | ',' | '\\')),
    "an account comment"
);
checked_string!(
    /// One SSH public key line. It must start with a key type, never with options (`command=`, `from=`, `environment=`), and is one line.
    NasSshKey,
    |s| s.len() <= 4096
        && !s.chars().any(|c| c.is_control())
        && [
            "ssh-ed25519 ",
            "ssh-rsa ",
            "ecdsa-sha2-",
            "sk-ssh-ed25519@",
            "sk-ecdsa-sha2-"
        ]
        .iter()
        .any(|p| s.starts_with(p)),
    "an SSH public key"
);
checked_string!(
    /// A POSIX ACL entry for `setfacl -m`: `[d:]user|group:NAME:rwx`, `[d:]mask::rwx` or `[d:]other::rwx`, and the names of a NasName.
    PosixAclSpec,
    posix_acl_ok,
    "a POSIX ACL entry"
);
checked_string!(
    /// An NFSv4 ACL entry for `nfs4_setfacl -a`: `A|D|U|L:FLAGS:PRINCIPAL:PERMISSIONS`.
    Nfs4AclSpec,
    nfs4_acl_ok,
    "an NFSv4 ACL entry"
);
checked_string!(
    /// The name of an include file a NAS service gets: lowercase letters, digits, `-`, `_`; at most 48; the service's directory and
    /// extension are fixed by the target.
    ConfigName,
    |s| !s.is_empty()
        && s.len() <= 48
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'-' | b'_')),
    "an include file name"
);

fn posix_acl_ok(s: &str) -> bool {
    let rest = s.strip_prefix("d:").unwrap_or(s);
    let mut it = rest.split(':');
    let (Some(kind), Some(name), Some(perm), None) = (it.next(), it.next(), it.next(), it.next())
    else {
        return false;
    };
    let perm_ok = perm.len() == 3
        && perm
            .bytes()
            .zip(*b"rwx")
            .all(|(c, want)| c == want || c == b'-');
    let name_ok = match kind {
        "user" | "group" => name.is_empty() || NasName::new(name).is_ok(),
        "mask" | "other" => name.is_empty(),
        _ => false,
    };
    perm_ok && name_ok
}

fn nfs4_acl_ok(s: &str) -> bool {
    let mut it = s.split(':');
    let (Some(t), Some(flags), Some(who), Some(perms), None) =
        (it.next(), it.next(), it.next(), it.next(), it.next())
    else {
        return false;
    };
    let who_ok = matches!(who, "OWNER@" | "GROUP@" | "EVERYONE@")
        || (who.len() <= 64
            && who
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b'@')));
    matches!(t, "A" | "D" | "U" | "L")
        && flags.bytes().all(|c| b"fdinSF".contains(&c))
        && perms.bytes().all(|c| b"rwaDdxtTnNcCoy".contains(&c))
        && who_ok
}

/// The password of a NAS account. It reaches `chpasswd` and `smbpasswd` on standard input; it is never in an argument list, the
/// environment or a log, and `Debug` does not show it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct NasPassword(String);

impl NasPassword {
    pub fn new(s: &str) -> Result<Self, ProtoError> {
        if s.is_empty() || s.len() > 256 || s.contains(['\0', '\n', '\r']) {
            return Err(ProtoError::Refused(format!(
                "not an account password ({} bytes)",
                clip(&s.len().to_string())
            )));
        }
        Ok(NasPassword(s.to_string()))
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
}
impl std::fmt::Debug for NasPassword {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NasPassword(***)")
    }
}
impl TryFrom<String> for NasPassword {
    type Error = ProtoError;
    fn try_from(s: String) -> Result<Self, ProtoError> {
        NasPassword::new(&s)
    }
}
impl From<NasPassword> for String {
    fn from(v: NasPassword) -> String {
        v.0
    }
}

/// The text of an include file: at most 56 KiB (a frame is 64 KiB), no NUL. Rendered by the NAS crate, checked by the helper.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ConfigText(String);

impl ConfigText {
    pub const MAX: usize = 56 * 1024;
    pub fn new(s: &str) -> Result<Self, ProtoError> {
        if s.len() > Self::MAX || s.contains('\0') {
            return Err(ProtoError::Refused(format!(
                "not an include file text ({} bytes)",
                s.len()
            )));
        }
        Ok(ConfigText(s.to_string()))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
impl std::fmt::Debug for ConfigText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ConfigText({} bytes)", self.0.len())
    }
}
impl TryFrom<String> for ConfigText {
    type Error = ProtoError;
    fn try_from(s: String) -> Result<Self, ProtoError> {
        ConfigText::new(&s)
    }
}
impl From<ConfigText> for String {
    fn from(v: ConfigText) -> String {
        v.0
    }
}

/// What the NAS asks for an account or a group. Every account it changes is a member of the group `horcrux-nas` (the helper puts it
/// there when it creates it) and has an id at or above the policy's `nas.id_min`; every group it changes has a gid at or above it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "act", rename_all = "snake_case", deny_unknown_fields)]
pub enum NasUserAct {
    /// `useradd -u UID -g GROUP [-G ..] [-d HOME -m] -s SHELL [-c ..] NAME`, then the account joins `horcrux-nas`.
    UserAdd {
        name: NasName,
        uid: u32,
        group: NasName,
        groups: Vec<NasName>,
        home: Option<AbsPath>,
        shell: Option<NasShell>,
        comment: Option<NasComment>,
    },
    /// `usermod -g GROUP [-G ..] [-d HOME] [-s SHELL] [-c ..] NAME` (the helper keeps the account in `horcrux-nas`).
    UserUpdate {
        name: NasName,
        group: NasName,
        groups: Vec<NasName>,
        home: Option<AbsPath>,
        shell: Option<NasShell>,
        comment: Option<NasComment>,
    },
    /// `smbpasswd -x` (when `smb`), then `userdel` (with `-r` only when the home lies below a NAS root).
    UserRemove { name: NasName, smb: bool },
    /// `usermod -L|-U`, and `smbpasswd -d|-e` when `smb`.
    UserLock {
        name: NasName,
        lock: bool,
        smb: bool,
    },
    /// The Unix password (`chpasswd`) and/or the SMB password (`smbpasswd -a -s`), both on standard input.
    SetPassword {
        name: NasName,
        password: NasPassword,
        unix: bool,
        smb: bool,
    },
    /// `smbpasswd -a -n NAME`: the SMB account without a password yet.
    SmbAdd { name: NasName },
    /// `smbpasswd -e|-d NAME`.
    SmbSwitch { name: NasName, enable: bool },
    /// `smbpasswd -x NAME`.
    SmbDelete { name: NasName },
    /// `pdbedit -L -u NAME` (one account) or `pdbedit -L -v` (all of them).
    SmbQuery { name: Option<NasName> },
    /// `groupadd [-g GID] NAME`; a group that exists already is not an error. `members` join it afterwards.
    GroupAdd {
        name: NasName,
        gid: Option<u32>,
        members: Vec<NasName>,
    },
    /// `groupdel NAME`.
    GroupRemove { name: NasName },
    /// `usermod -aG GROUP USER` or `gpasswd -d USER GROUP`.
    GroupMember {
        group: NasName,
        user: NasName,
        add: bool,
    },
    /// The account's `~/.ssh/authorized_keys` (home below a NAS root): directory 0700, file 0600, both the account's own.
    SshKeys { name: NasName, keys: Vec<NasSshKey> },
}

/// The ACL part of a `path_acl` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum AclChange {
    /// `setfacl [-R] -m SPEC`
    Modify { spec: PosixAclSpec },
    /// `setfacl [-R] -b`
    RemoveAll {},
    /// `setfacl -x user:NAME` or `group:NAME`
    RemoveEntry { group: bool, name: NasName },
    /// `getfacl SRC | setfacl --set-file=- PATH`: the source lies below a NAS root too.
    CopyFrom { src: AbsPath },
    /// `nfs4_setfacl -a SPEC`
    Nfs4Add { spec: Nfs4AclSpec },
    /// `nfs4_setfacl -s A::OWNER@:rwatTnNcCoy`
    Nfs4Reset {},
}

/// The NAS services that get an include file. The directory and the extension of each are fixed in the helper.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigTarget {
    /// `/etc/samba/horcrux.d/NAME.conf`, included from `smb.conf`; checked with `testparm -s`.
    Samba,
    /// `/etc/exports.d/NAME.exports`; every line parsed by the helper, then `exportfs -ra`.
    NfsExports,
    /// `/etc/nfs.conf.d/NAME.conf`
    NfsConf,
    /// `/etc/nginx/conf.d/NAME.conf`; checked with `nginx -t`.
    Nginx,
    /// `/etc/nginx/htpasswd/NAME`: `user:hash` lines of the WebDAV users.
    NginxUsers,
    /// `/etc/proftpd/conf.d/NAME.conf`; checked with `proftpd -t`.
    Proftpd,
    /// `/etc/proftpd/NAME.passwd`: the virtual users of the FTP service.
    ProftpdUsers,
    /// `/etc/netatalk/horcrux.d/NAME.conf`, included from `afp.conf`.
    Netatalk,
    /// `/etc/avahi/services/NAME.service`
    Avahi,
    /// `/etc/rsyncd.d/NAME.conf`, included from `rsyncd.conf`.
    Rsyncd,
    /// `/etc/rsyncd.d/NAME.secrets`, mode 0600.
    RsyncSecrets,
    /// `/etc/ssh/sshd_config.d/NAME.conf`; checked with `sshd -t`.
    Sshd,
}

impl ConfigTarget {
    pub const ALL: [ConfigTarget; 12] = [
        ConfigTarget::Samba,
        ConfigTarget::NfsExports,
        ConfigTarget::NfsConf,
        ConfigTarget::Nginx,
        ConfigTarget::NginxUsers,
        ConfigTarget::Proftpd,
        ConfigTarget::ProftpdUsers,
        ConfigTarget::Netatalk,
        ConfigTarget::Avahi,
        ConfigTarget::Rsyncd,
        ConfigTarget::RsyncSecrets,
        ConfigTarget::Sshd,
    ];
}
