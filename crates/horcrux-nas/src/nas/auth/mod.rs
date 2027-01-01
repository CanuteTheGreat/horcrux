//! NAS Authentication module
//!
//! Handles user and group management for NAS shares, including:
//! - Local user/group management
//! - LDAP integration
//! - Active Directory integration
//! - Kerberos authentication
//! - ACL management

pub mod acl;
#[cfg(feature = "ad")]
pub mod active_directory;
#[cfg(any(feature = "ad", feature = "kerberos", feature = "ldap"))]
mod helper;
#[cfg(feature = "kerberos")]
pub mod kerberos;
#[cfg(feature = "ldap")]
pub mod ldap;
#[cfg(any(feature = "ad", feature = "kerberos", feature = "ldap"))]
mod probe;

use crate::nas::privops;
use crate::nas::QuotaLimit;
use horcrux_common::{Error, Result};
use horcrux_helper::proto::NasUserAct;
use serde::{Deserialize, Serialize};

fn nm(s: &str) -> Result<horcrux_helper::proto::NasName> {
    privops::name(s)
}

fn names(v: &[String]) -> Result<Vec<horcrux_helper::proto::NasName>> {
    v.iter().map(|g| nm(g)).collect()
}

fn val<T, E: std::fmt::Display>(r: std::result::Result<T, E>) -> Result<T> {
    r.map_err(|e| Error::Validation(e.to_string()))
}

/// The optional fields of an account as the helper takes them.
type AccountFields = (
    Option<horcrux_helper::proto::AbsPath>,
    Option<horcrux_helper::proto::NasShell>,
    Option<horcrux_helper::proto::NasComment>,
);

fn fields(user: &NasUser, default_shell: bool) -> Result<AccountFields> {
    use horcrux_helper::proto::*;
    Ok((
        user.home_directory
            .as_deref()
            .map(|h| val(AbsPath::new(h)))
            .transpose()?,
        match user.shell.as_deref() {
            Some(s) => Some(val(NasShell::new(s))?),
            None if default_shell => None,
            None => None,
        },
        user.full_name
            .as_deref()
            .map(|n| val(NasComment::new(n)))
            .transpose()?,
    ))
}

/// NAS User definition
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NasUser {
    /// Unique identifier
    pub id: String,
    /// Username
    pub username: String,
    /// Unix UID
    pub uid: u32,
    /// Primary group name
    pub primary_group: String,
    /// Additional group memberships
    pub groups: Vec<String>,
    /// Home directory path
    pub home_directory: Option<String>,
    /// Login shell
    pub shell: Option<String>,
    /// Password hash (for SMB auth)
    #[serde(skip_serializing)]
    pub password_hash: Option<String>,
    /// Whether SMB access is enabled
    pub smb_enabled: bool,
    /// Whether SSH/SFTP access is enabled
    pub ssh_enabled: bool,
    /// SSH public keys
    pub ssh_public_keys: Vec<String>,
    /// Email address
    pub email: Option<String>,
    /// Full name / display name
    pub full_name: Option<String>,
    /// Quota limits
    pub quota: Option<QuotaLimit>,
    /// Whether the user is enabled
    pub enabled: bool,
    /// Creation timestamp
    pub created_at: i64,
    /// Last update timestamp
    pub updated_at: i64,
}

impl NasUser {
    /// Create a new NAS user with minimal configuration
    pub fn new(id: String, username: String, uid: u32, primary_group: String) -> Self {
        let now = chrono::Utc::now().timestamp();
        Self {
            id,
            username: username.clone(),
            uid,
            primary_group,
            groups: Vec::new(),
            home_directory: Some(format!("/home/{}", username)),
            shell: Some("/bin/bash".to_string()),
            password_hash: None,
            smb_enabled: true,
            ssh_enabled: false,
            ssh_public_keys: Vec::new(),
            email: None,
            full_name: None,
            quota: None,
            enabled: true,
            created_at: now,
            updated_at: now,
        }
    }
}

/// NAS Group definition
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NasGroup {
    /// Unique identifier
    pub id: String,
    /// Group name
    pub name: String,
    /// Unix GID
    pub gid: u32,
    /// Group members (usernames)
    pub members: Vec<String>,
    /// Description
    pub description: Option<String>,
    /// Quota limits
    pub quota: Option<QuotaLimit>,
    /// Creation timestamp
    pub created_at: i64,
}

impl NasGroup {
    /// Create a new NAS group
    pub fn new(id: String, name: String, gid: u32) -> Self {
        Self {
            id,
            name,
            gid,
            members: Vec::new(),
            description: None,
            quota: None,
            created_at: chrono::Utc::now().timestamp(),
        }
    }
}

/// Authentication manager for NAS
pub struct AuthManager {
    /// UID range start
    uid_start: u32,
    /// GID range start
    gid_start: u32,
}

impl AuthManager {
    /// Create a new auth manager
    pub fn new() -> Self {
        Self {
            uid_start: 10000,
            gid_start: 10000,
        }
    }

    /// Create a system user from NasUser
    pub async fn create_system_user(&self, user: &NasUser) -> Result<()> {
        let (home, shell, comment) = fields(user, true)?;
        privops::user(NasUserAct::UserAdd {
            name: nm(&user.username)?,
            uid: user.uid,
            group: nm(&user.primary_group)?,
            groups: names(&user.groups)?,
            home,
            shell,
            comment,
        })
        .await
        .map_err(|e| Error::Internal(format!("Failed to create user: {}", e)))?;

        // Set up SMB password if enabled
        #[cfg(feature = "smb")]
        if user.smb_enabled {
            self.setup_smb_user(user).await?;
        }

        // Set up SSH keys if enabled
        if user.ssh_enabled && !user.ssh_public_keys.is_empty() {
            self.setup_ssh_keys(user).await?;
        }

        Ok(())
    }

    /// Delete a system user
    pub async fn delete_system_user(&self, user: &NasUser) -> Result<()> {
        privops::user(NasUserAct::UserRemove {
            name: nm(&user.username)?,
            smb: cfg!(feature = "smb"),
        })
        .await
        .map_err(|e| Error::Internal(format!("Failed to delete user: {}", e)))?;
        Ok(())
    }

    /// Create a system group from NasGroup
    pub async fn create_system_group(&self, group: &NasGroup) -> Result<()> {
        privops::user(NasUserAct::GroupAdd {
            name: nm(&group.name)?,
            gid: Some(group.gid),
            members: names(&group.members)?,
        })
        .await
        .map_err(|e| Error::Internal(format!("Failed to create group: {}", e)))?;
        Ok(())
    }

    /// Delete a system group
    pub async fn delete_system_group(&self, group: &NasGroup) -> Result<()> {
        privops::user(NasUserAct::GroupRemove {
            name: nm(&group.name)?,
        })
        .await
        .map_err(|e| Error::Internal(format!("Failed to delete group: {}", e)))?;
        Ok(())
    }

    /// Set user password (both Unix and SMB)
    pub async fn set_password(&self, user: &NasUser, password: &str) -> Result<()> {
        privops::user(NasUserAct::SetPassword {
            name: nm(&user.username)?,
            password: val(horcrux_helper::proto::NasPassword::new(password))?,
            unix: true,
            smb: cfg!(feature = "smb") && user.smb_enabled,
        })
        .await
        .map_err(|e| Error::Internal(format!("Failed to set password: {}", e)))?;
        Ok(())
    }

    /// Set up SMB user
    #[cfg(feature = "smb")]
    async fn setup_smb_user(&self, user: &NasUser) -> Result<()> {
        // Enable user in smbpasswd (without setting password)
        if let Err(e) = privops::user(NasUserAct::SmbAdd {
            name: nm(&user.username)?,
        })
        .await
        {
            tracing::warn!("smbpasswd failed for user {}: {}", user.username, e);
        }
        Ok(())
    }

    /// Set up SSH authorized keys
    async fn setup_ssh_keys(&self, user: &NasUser) -> Result<()> {
        if user.home_directory.is_some() {
            let keys = user
                .ssh_public_keys
                .iter()
                .map(|k| val(horcrux_helper::proto::NasSshKey::new(k.trim())))
                .collect::<Result<Vec<_>>>()?;
            privops::user(NasUserAct::SshKeys {
                name: nm(&user.username)?,
                keys,
            })
            .await
            .map_err(|e| Error::Internal(format!("Failed to write authorized_keys: {}", e)))?;
        }
        Ok(())
    }

    /// Get next available UID by scanning /etc/passwd
    pub async fn next_uid(&self) -> Result<u32> {
        let passwd = tokio::fs::read_to_string("/etc/passwd")
            .await
            .unwrap_or_default();

        let max_uid = passwd
            .lines()
            .filter_map(|line| {
                let parts: Vec<&str> = line.split(':').collect();
                if parts.len() >= 3 {
                    parts[2].parse::<u32>().ok()
                } else {
                    None
                }
            })
            .filter(|&uid| uid >= self.uid_start)
            .max()
            .unwrap_or(self.uid_start - 1);

        Ok(max_uid + 1)
    }

    /// Get next available GID by scanning /etc/group
    pub async fn next_gid(&self) -> Result<u32> {
        let group_file = tokio::fs::read_to_string("/etc/group")
            .await
            .unwrap_or_default();

        let max_gid = group_file
            .lines()
            .filter_map(|line| {
                let parts: Vec<&str> = line.split(':').collect();
                if parts.len() >= 3 {
                    parts[2].parse::<u32>().ok()
                } else {
                    None
                }
            })
            .filter(|&gid| gid >= self.gid_start)
            .max()
            .unwrap_or(self.gid_start - 1);

        Ok(max_gid + 1)
    }

    /// List all system users in the NAS UID range
    pub async fn list_system_users(&self) -> Result<Vec<SystemUserInfo>> {
        let passwd = tokio::fs::read_to_string("/etc/passwd")
            .await
            .map_err(|e| Error::Internal(format!("Failed to read /etc/passwd: {}", e)))?;

        let mut users = Vec::new();

        for line in passwd.lines() {
            let parts: Vec<&str> = line.split(':').collect();
            if parts.len() >= 7 {
                if let Ok(uid) = parts[2].parse::<u32>() {
                    // Only include users in NAS UID range
                    if uid >= self.uid_start {
                        users.push(SystemUserInfo {
                            username: parts[0].to_string(),
                            uid,
                            gid: parts[3].parse().unwrap_or(0),
                            full_name: parts[4].to_string(),
                            home: parts[5].to_string(),
                            shell: parts[6].to_string(),
                        });
                    }
                }
            }
        }

        Ok(users)
    }

    /// List all system groups in the NAS GID range
    pub async fn list_system_groups(&self) -> Result<Vec<SystemGroupInfo>> {
        let group_file = tokio::fs::read_to_string("/etc/group")
            .await
            .map_err(|e| Error::Internal(format!("Failed to read /etc/group: {}", e)))?;

        let mut groups = Vec::new();

        for line in group_file.lines() {
            let parts: Vec<&str> = line.split(':').collect();
            if parts.len() >= 4 {
                if let Ok(gid) = parts[2].parse::<u32>() {
                    // Only include groups in NAS GID range
                    if gid >= self.gid_start {
                        let members: Vec<String> = if parts[3].is_empty() {
                            Vec::new()
                        } else {
                            parts[3].split(',').map(|s| s.to_string()).collect()
                        };

                        groups.push(SystemGroupInfo {
                            name: parts[0].to_string(),
                            gid,
                            members,
                        });
                    }
                }
            }
        }

        Ok(groups)
    }

    /// Get a system user by username
    pub async fn get_system_user(&self, username: &str) -> Result<SystemUserInfo> {
        let passwd = tokio::fs::read_to_string("/etc/passwd")
            .await
            .map_err(|e| Error::Internal(format!("Failed to read /etc/passwd: {}", e)))?;

        for line in passwd.lines() {
            let parts: Vec<&str> = line.split(':').collect();
            if parts.len() >= 7 && parts[0] == username {
                return Ok(SystemUserInfo {
                    username: parts[0].to_string(),
                    uid: parts[2].parse().unwrap_or(0),
                    gid: parts[3].parse().unwrap_or(0),
                    full_name: parts[4].to_string(),
                    home: parts[5].to_string(),
                    shell: parts[6].to_string(),
                });
            }
        }

        Err(Error::NotFound(format!("User '{}' not found", username)))
    }

    /// Get a system user by UID
    pub async fn get_system_user_by_uid(&self, uid: u32) -> Result<SystemUserInfo> {
        let passwd = tokio::fs::read_to_string("/etc/passwd")
            .await
            .map_err(|e| Error::Internal(format!("Failed to read /etc/passwd: {}", e)))?;

        for line in passwd.lines() {
            let parts: Vec<&str> = line.split(':').collect();
            if parts.len() >= 7 {
                if let Ok(user_uid) = parts[2].parse::<u32>() {
                    if user_uid == uid {
                        return Ok(SystemUserInfo {
                            username: parts[0].to_string(),
                            uid: user_uid,
                            gid: parts[3].parse().unwrap_or(0),
                            full_name: parts[4].to_string(),
                            home: parts[5].to_string(),
                            shell: parts[6].to_string(),
                        });
                    }
                }
            }
        }

        Err(Error::NotFound(format!("User with UID {} not found", uid)))
    }

    /// Get a system group by name
    pub async fn get_system_group(&self, name: &str) -> Result<SystemGroupInfo> {
        let group_file = tokio::fs::read_to_string("/etc/group")
            .await
            .map_err(|e| Error::Internal(format!("Failed to read /etc/group: {}", e)))?;

        for line in group_file.lines() {
            let parts: Vec<&str> = line.split(':').collect();
            if parts.len() >= 4 && parts[0] == name {
                let members: Vec<String> = if parts[3].is_empty() {
                    Vec::new()
                } else {
                    parts[3].split(',').map(|s| s.to_string()).collect()
                };

                return Ok(SystemGroupInfo {
                    name: parts[0].to_string(),
                    gid: parts[2].parse().unwrap_or(0),
                    members,
                });
            }
        }

        Err(Error::NotFound(format!("Group '{}' not found", name)))
    }

    /// Get a system group by GID
    pub async fn get_system_group_by_gid(&self, gid: u32) -> Result<SystemGroupInfo> {
        let group_file = tokio::fs::read_to_string("/etc/group")
            .await
            .map_err(|e| Error::Internal(format!("Failed to read /etc/group: {}", e)))?;

        for line in group_file.lines() {
            let parts: Vec<&str> = line.split(':').collect();
            if parts.len() >= 4 {
                if let Ok(group_gid) = parts[2].parse::<u32>() {
                    if group_gid == gid {
                        let members: Vec<String> = if parts[3].is_empty() {
                            Vec::new()
                        } else {
                            parts[3].split(',').map(|s| s.to_string()).collect()
                        };

                        return Ok(SystemGroupInfo {
                            name: parts[0].to_string(),
                            gid: group_gid,
                            members,
                        });
                    }
                }
            }
        }

        Err(Error::NotFound(format!("Group with GID {} not found", gid)))
    }

    /// Update a system user
    pub async fn update_system_user(&self, user: &NasUser) -> Result<()> {
        let (home, shell, comment) = fields(user, false)?;
        privops::user(NasUserAct::UserUpdate {
            name: nm(&user.username)?,
            group: nm(&user.primary_group)?,
            groups: names(&user.groups)?,
            home,
            shell,
            comment,
        })
        .await
        .map_err(|e| Error::Internal(format!("Failed to update user: {}", e)))?;

        // Update SSH keys if needed
        if user.ssh_enabled && !user.ssh_public_keys.is_empty() {
            self.setup_ssh_keys(user).await?;
        }

        Ok(())
    }

    /// Add a user to a group
    pub async fn add_user_to_group(&self, username: &str, group: &str) -> Result<()> {
        privops::user(NasUserAct::GroupMember {
            group: nm(group)?,
            user: nm(username)?,
            add: true,
        })
        .await
        .map_err(|e| Error::Internal(format!("Failed to add user to group: {}", e)))?;
        Ok(())
    }

    /// Remove a user from a group
    pub async fn remove_user_from_group(&self, username: &str, group: &str) -> Result<()> {
        privops::user(NasUserAct::GroupMember {
            group: nm(group)?,
            user: nm(username)?,
            add: false,
        })
        .await
        .map_err(|e| Error::Internal(format!("Failed to remove user from group: {}", e)))?;
        Ok(())
    }

    /// Enable a user account
    pub async fn enable_user(&self, username: &str) -> Result<()> {
        privops::user(NasUserAct::UserLock {
            name: nm(username)?,
            lock: false,
            smb: cfg!(feature = "smb"),
        })
        .await
        .map_err(|e| Error::Internal(format!("Failed to enable user: {}", e)))?;
        Ok(())
    }

    /// Disable a user account
    pub async fn disable_user(&self, username: &str) -> Result<()> {
        privops::user(NasUserAct::UserLock {
            name: nm(username)?,
            lock: true,
            smb: cfg!(feature = "smb"),
        })
        .await
        .map_err(|e| Error::Internal(format!("Failed to disable user: {}", e)))?;
        Ok(())
    }

    /// Check if a user exists
    pub async fn user_exists(&self, username: &str) -> bool {
        self.get_system_user(username).await.is_ok()
    }

    /// Check if a group exists
    pub async fn group_exists(&self, name: &str) -> bool {
        self.get_system_group(name).await.is_ok()
    }

    /// Get all groups a user belongs to (from the group database; no program)
    pub async fn get_user_groups(&self, username: &str) -> Result<Vec<String>> {
        let passwd = tokio::fs::read_to_string("/etc/passwd")
            .await
            .unwrap_or_default();
        let primary = passwd.lines().find_map(|l| {
            let f: Vec<&str> = l.split(':').collect();
            (f.len() >= 4 && f[0] == username).then(|| f[3].to_string())
        });
        let Some(primary) = primary else {
            return Err(Error::NotFound(format!("User '{}' not found", username)));
        };
        let group_file = tokio::fs::read_to_string("/etc/group")
            .await
            .unwrap_or_default();
        let mut out = Vec::new();
        for l in group_file.lines() {
            let f: Vec<&str> = l.split(':').collect();
            if f.len() >= 3
                && (f[2] == primary
                    || f.get(3)
                        .is_some_and(|m| m.split(',').any(|m| m == username)))
            {
                out.push(f[0].to_string());
            }
        }
        Ok(out)
    }

    /// Verify a password against the system shadow database (Unix auth).
    ///
    /// Previously this matched on username only and then *unconditionally*
    /// returned `Ok(true)` ("Placeholder" for real verification), meaning
    /// any password -- including an empty or wrong one -- authenticated
    /// successfully for any user with a non-locked shadow entry. That's a
    /// full authentication bypass for every NAS auth consumer wired to this
    /// (SMB/NFS/FTP/WebDAV local-user auth). Verify the supplied password
    /// against the real shadow hash using `pwhash`, which implements the
    /// glibc crypt(3) formats (DES, MD5, SHA-256, SHA-512, bcrypt) in pure
    /// Rust so this works without shelling out or relying on PAM being
    /// configured.
    pub async fn verify_password(&self, username: &str, password: &str) -> Result<bool> {
        let shadow = tokio::fs::read_to_string("/etc/shadow").await;

        if let Ok(content) = shadow {
            for line in content.lines() {
                let parts: Vec<&str> = line.split(':').collect();
                if parts.len() >= 2 && parts[0] == username {
                    let hash = parts[1].to_string();

                    // Empty hash means no password set; "*"/"!"/"!!" mean the
                    // account is locked. Neither should ever authenticate.
                    if hash.is_empty() || hash.starts_with('*') || hash.starts_with('!') {
                        return Ok(false);
                    }

                    let password = password.to_string();
                    // pwhash's crypt verification is CPU-bound (and the
                    // slow hash formats are deliberately slow), so run it
                    // off the async executor.
                    let matches = tokio::task::spawn_blocking(move || {
                        pwhash::unix::verify(password.as_bytes(), &hash)
                    })
                    .await
                    .map_err(|e| {
                        Error::Internal(format!("Password verification task failed: {}", e))
                    })?;

                    return Ok(matches);
                }
            }
        }

        Ok(false)
    }

    /// Get authentication status for a user
    pub async fn get_auth_status(&self, username: &str) -> Result<UserAuthStatus> {
        let user = self.get_system_user(username).await?;

        // Check if account is locked
        let shadow = tokio::fs::read_to_string("/etc/shadow")
            .await
            .unwrap_or_default();

        let mut locked = false;
        let mut has_password = false;

        for line in shadow.lines() {
            let parts: Vec<&str> = line.split(':').collect();
            if parts.len() >= 2 && parts[0] == username {
                let hash = parts[1];
                locked = hash.starts_with('!');
                has_password = !hash.is_empty() && hash != "*" && hash != "!" && hash != "!!";
                break;
            }
        }

        // Check SMB status
        #[cfg(feature = "smb")]
        let smb_enabled = {
            match nm(username) {
                Ok(name) => privops::user(NasUserAct::SmbQuery { name: Some(name) })
                    .await
                    .map(|v| v["ok"] == true)
                    .unwrap_or(false),
                Err(_) => false,
            }
        };

        #[cfg(not(feature = "smb"))]
        let smb_enabled = false;

        Ok(UserAuthStatus {
            username: username.to_string(),
            uid: user.uid,
            locked,
            has_password,
            smb_enabled,
            shell_login: user.shell != "/sbin/nologin" && user.shell != "/bin/false",
        })
    }
}

/// System user info (from /etc/passwd)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemUserInfo {
    pub username: String,
    pub uid: u32,
    pub gid: u32,
    pub full_name: String,
    pub home: String,
    pub shell: String,
}

/// System group info (from /etc/group)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemGroupInfo {
    pub name: String,
    pub gid: u32,
    pub members: Vec<String>,
}

/// User authentication status
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserAuthStatus {
    pub username: String,
    pub uid: u32,
    pub locked: bool,
    pub has_password: bool,
    pub smb_enabled: bool,
    pub shell_login: bool,
}

impl Default for AuthManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_new_user() {
        let user = NasUser::new(
            "user1".to_string(),
            "testuser".to_string(),
            10001,
            "users".to_string(),
        );

        assert_eq!(user.username, "testuser");
        assert_eq!(user.uid, 10001);
        assert!(user.enabled);
        assert!(user.smb_enabled);
    }

    #[test]
    fn test_new_group() {
        let group = NasGroup::new("group1".to_string(), "testgroup".to_string(), 10001);

        assert_eq!(group.name, "testgroup");
        assert_eq!(group.gid, 10001);
        assert!(group.members.is_empty());
    }

    /// Regression test for the auth-bypass bug where `verify_password`
    /// accepted any password for any user whose shadow entry wasn't
    /// explicitly locked, because the actual hash comparison was a
    /// "Placeholder" that always returned `Ok(true)`. This exercises the
    /// real `pwhash::unix::verify` codepath the fixed implementation now
    /// relies on, against a known SHA-512 crypt ($6$) hash, confirming the
    /// correct password matches and a wrong one is rejected.
    #[test]
    fn test_shadow_hash_verification_rejects_wrong_password() {
        // $6$ (SHA-512 crypt) hash of "correct horse battery staple",
        // generated with: openssl passwd -6 -salt testsalt123 -stdin
        let hash = "$6$testsalt123$1zwNx3XV5YigpGUqv6iOXPdJH5Bi0QnMZIQDFEPIL5zM3tt1NzTBS7RmlU2hGD9rb4c4ZaKo6hvV6F7tWj4MZ/";
        let correct = "correct horse battery staple";
        let wrong = "wrong-password";

        assert!(
            pwhash::unix::verify(correct.as_bytes(), hash),
            "correct password must verify against its own shadow hash"
        );
        assert!(
            !pwhash::unix::verify(wrong.as_bytes(), hash),
            "wrong password must never verify -- this is the exact bug that was fixed \
             (previously verify_password() returned Ok(true) unconditionally once a \
             matching, non-locked username was found, regardless of the password)"
        );
    }
}
