#![allow(clippy::redundant_pattern_matching)]
//! Active Directory Integration module
//!
//! Manages Active Directory domain join and integration via Samba/Winbind.

use super::helper;
use super::probe::{self, probe, Database, Query};
use horcrux_common::{Error, Result};
use horcrux_helper::proto::{MachineVerb, ServiceUnit, ServiceVerb};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::Duration;

/// Active Directory Configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdConfig {
    /// AD domain name (e.g., CORP.EXAMPLE.COM)
    pub domain: String,
    /// Workgroup/NetBIOS name
    pub workgroup: String,
    /// AD domain controller
    pub domain_controller: Option<String>,
    /// ID mapping backend (rid, ad, autorid)
    pub idmap_backend: String,
    /// ID range start
    pub idmap_range_start: u32,
    /// ID range end
    pub idmap_range_end: u32,
    /// Default shell for AD users
    pub default_shell: String,
    /// Home directory template
    pub home_dir_template: String,
    /// Enable offline authentication
    pub offline_auth: bool,
    /// Kerberos realm (usually same as domain)
    pub kerberos_realm: String,
    /// Use RFC2307 attributes from AD
    pub use_rfc2307: bool,
}

impl Default for AdConfig {
    fn default() -> Self {
        Self {
            domain: String::new(),
            workgroup: String::new(),
            domain_controller: None,
            idmap_backend: "rid".to_string(),
            idmap_range_start: 10000,
            idmap_range_end: 999999,
            default_shell: "/bin/bash".to_string(),
            home_dir_template: "/home/%U".to_string(),
            offline_auth: true,
            kerberos_realm: String::new(),
            use_rfc2307: false,
        }
    }
}

/// AD Domain Join Status
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdJoinStatus {
    /// Whether joined to a domain
    pub joined: bool,
    /// Domain name
    pub domain: Option<String>,
    /// Domain controller
    pub domain_controller: Option<String>,
    /// Machine account name
    pub machine_account: Option<String>,
    /// Join timestamp
    pub joined_at: Option<i64>,
    /// Winbind running
    pub winbind_running: bool,
}

/// AD User from winbind
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdUser {
    /// Username (DOMAIN\user or user@domain)
    pub username: String,
    /// Unix UID
    pub uid: u32,
    /// Primary GID
    pub gid: u32,
    /// Full name
    pub full_name: Option<String>,
    /// Home directory
    pub home_directory: String,
    /// Login shell
    pub shell: String,
    /// SID
    pub sid: Option<String>,
}

/// AD Group from winbind
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdGroup {
    /// Group name (DOMAIN\group)
    pub name: String,
    /// Unix GID
    pub gid: u32,
    /// SID
    pub sid: Option<String>,
    /// Members (usernames)
    pub members: Vec<String>,
}

/// Active Directory Manager
pub struct ActiveDirectoryManager {
    config: AdConfig,
    smb_conf: String,
    krb5_conf: String,
}

impl ActiveDirectoryManager {
    /// Create a new AD manager
    pub fn new() -> Self {
        Self {
            config: AdConfig::default(),
            smb_conf: "/etc/samba/smb.conf".to_string(),
            krb5_conf: "/etc/krb5.conf".to_string(),
        }
    }

    /// Set configuration
    pub fn set_config(&mut self, config: AdConfig) {
        self.config = config;
    }

    /// Join Active Directory domain
    pub async fn join_domain(&self, admin_user: &str, admin_password: &str) -> Result<()> {
        // First, configure Samba and Kerberos
        self.write_smb_conf().await?;
        self.write_krb5_conf().await?;

        // `net ads join` does its own Kerberos authentication: the helper runs it with the password on standard input
        helper::join(&self.config.domain, admin_user, admin_password, None, false).await?;

        // Start winbind
        self.start_winbind().await?;

        // Configure NSS
        self.configure_nss().await?;

        // Configure PAM
        self.configure_pam().await?;

        Ok(())
    }

    /// Leave Active Directory domain. The helper runs `net ads leave` with the machine account's own credentials (it is refused
    /// unless the host is joined), so no administrator credentials are needed or taken.
    pub async fn leave_domain(&self, _admin_user: &str, _admin_password: &str) -> Result<()> {
        helper::leave().await?;

        // Stop winbind
        let _ = self.stop_winbind().await;

        Ok(())
    }

    /// Check domain join status (`wbinfo --check-secret`: the machine account's secret is good, which is what a join leaves behind)
    pub async fn get_join_status(&self) -> Result<AdJoinStatus> {
        let joined = probe(Query::WbCheckSecret)
            .await
            .map(|o| o.ok)
            .unwrap_or(false);

        let (domain, domain_controller, machine_account) = if joined {
            let info = self.get_domain_info().await.unwrap_or_default();
            (
                info.get("Domain").cloned(),
                info.get("DC").cloned(),
                info.get("Account").cloned(),
            )
        } else {
            (None, None, None)
        };

        let winbind_running = self.is_winbind_running().await;

        Ok(AdJoinStatus {
            joined,
            domain,
            domain_controller,
            machine_account,
            joined_at: None,
            winbind_running,
        })
    }

    /// Get domain information
    async fn get_domain_info(&self) -> Result<HashMap<String, String>> {
        let output = probe(Query::NetAdsInfo).await?;

        let mut info = HashMap::new();
        if output.ok {
            for line in output.stdout.lines() {
                if let Some((key, value)) = line.split_once(':') {
                    info.insert(key.trim().to_string(), value.trim().to_string());
                }
            }
        }

        Ok(info)
    }

    /// List AD users via winbind
    pub async fn list_users(&self) -> Result<Vec<AdUser>> {
        let output = probe(Query::WbUsers).await?;

        if !output.ok {
            return Ok(Vec::new());
        }

        let mut users = Vec::new();

        for line in output.stdout.lines() {
            let username = line.trim();
            if !username.is_empty() {
                if let Ok(user) = self.get_user_info(username).await {
                    users.push(user);
                }
            }
        }

        Ok(users)
    }

    /// Get user info via getent
    async fn get_user_info(&self, username: &str) -> Result<AdUser> {
        let output = probe(Query::Getent(Database::Passwd, username)).await?;

        if !output.ok {
            return Err(Error::NotFound(format!("User '{}' not found", username)));
        }

        let parts: Vec<&str> = output.stdout.trim().split(':').collect();

        if parts.len() < 7 {
            return Err(Error::Internal("Invalid passwd entry".to_string()));
        }

        Ok(AdUser {
            username: parts[0].to_string(),
            uid: parts[2].parse().unwrap_or(0),
            gid: parts[3].parse().unwrap_or(0),
            full_name: if parts[4].is_empty() {
                None
            } else {
                Some(parts[4].to_string())
            },
            home_directory: parts[5].to_string(),
            shell: parts[6].to_string(),
            sid: None,
        })
    }

    /// List AD groups via winbind
    pub async fn list_groups(&self) -> Result<Vec<AdGroup>> {
        let output = probe(Query::WbGroups).await?;

        if !output.ok {
            return Ok(Vec::new());
        }

        let mut groups = Vec::new();

        for line in output.stdout.lines() {
            let name = line.trim();
            if !name.is_empty() {
                if let Ok(group) = self.get_group_info(name).await {
                    groups.push(group);
                }
            }
        }

        Ok(groups)
    }

    /// Get group info via getent
    async fn get_group_info(&self, name: &str) -> Result<AdGroup> {
        let output = probe(Query::Getent(Database::Group, name)).await?;

        if !output.ok {
            return Err(Error::NotFound(format!("Group '{}' not found", name)));
        }

        let parts: Vec<&str> = output.stdout.trim().split(':').collect();

        if parts.len() < 4 {
            return Err(Error::Internal("Invalid group entry".to_string()));
        }

        let members: Vec<String> = if parts[3].is_empty() {
            Vec::new()
        } else {
            parts[3].split(',').map(|s| s.to_string()).collect()
        };

        Ok(AdGroup {
            name: parts[0].to_string(),
            gid: parts[2].parse().unwrap_or(0),
            sid: None,
            members,
        })
    }

    /// Get groups for a user
    pub async fn get_user_groups(&self, username: &str) -> Result<Vec<String>> {
        let output = probe(Query::WbUserGroups(username)).await?;

        if !output.ok {
            return Ok(Vec::new());
        }

        Ok(output
            .stdout
            .lines()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect())
    }

    /// Authenticate user against AD (`ntlm_auth` basic helper: the password is on its standard input, not in an argument)
    pub async fn authenticate(&self, username: &str, password: &str) -> Result<bool> {
        let output = probe(Query::NtlmAuth {
            user: username,
            password,
        })
        .await?;

        Ok(output.ok && output.stdout.trim_start().starts_with("OK"))
    }

    /// Convert SID to Unix ID
    pub async fn sid_to_uid(&self, sid: &str) -> Result<u32> {
        let output = probe(Query::WbSidToUid(sid)).await?;

        if !output.ok {
            return Err(Error::NotFound("SID not found".to_string()));
        }

        output
            .stdout
            .trim()
            .parse()
            .map_err(|_| Error::Internal("Invalid UID".to_string()))
    }

    /// Convert Unix ID to SID
    pub async fn uid_to_sid(&self, uid: u32) -> Result<String> {
        let output = probe(Query::WbUidToSid(uid)).await?;

        if !output.ok {
            return Err(Error::NotFound("UID not found".to_string()));
        }

        Ok(output.stdout.trim().to_string())
    }

    /// Generate smb.conf for AD
    fn generate_smb_conf(&self) -> String {
        let mut config = String::new();

        config.push_str("[global]\n");
        config.push_str(&format!("   workgroup = {}\n", self.config.workgroup));
        config.push_str(&format!("   realm = {}\n", self.config.kerberos_realm));
        config.push_str("   security = ADS\n");
        config.push_str("   encrypt passwords = yes\n");
        config.push_str(&format!(
            "   idmap config * : backend = {}\n",
            self.config.idmap_backend
        ));
        config.push_str(&format!(
            "   idmap config * : range = {}-{}\n",
            self.config.idmap_range_start, self.config.idmap_range_end
        ));
        config.push_str(&format!(
            "   idmap config {} : backend = {}\n",
            self.config.workgroup, self.config.idmap_backend
        ));
        config.push_str(&format!(
            "   idmap config {} : range = {}-{}\n",
            self.config.workgroup, self.config.idmap_range_start, self.config.idmap_range_end
        ));

        if self.config.use_rfc2307 {
            config.push_str(&format!(
                "   idmap config {} : schema_mode = rfc2307\n",
                self.config.workgroup
            ));
        }

        config.push_str(&format!(
            "   template shell = {}\n",
            self.config.default_shell
        ));
        config.push_str(&format!(
            "   template homedir = {}\n",
            self.config.home_dir_template
        ));
        config.push_str("   winbind use default domain = yes\n");
        config.push_str("   winbind enum users = yes\n");
        config.push_str("   winbind enum groups = yes\n");

        if self.config.offline_auth {
            config.push_str("   winbind offline logon = yes\n");
        }

        config.push_str("   winbind refresh tickets = yes\n");
        config.push_str("   kerberos method = secrets and keytab\n");
        config.push_str("   dedicated keytab file = /etc/krb5.keytab\n");

        if let Some(ref dc) = self.config.domain_controller {
            config.push_str(&format!("   password server = {}\n", dc));
        }

        config
    }

    /// Write smb.conf
    async fn write_smb_conf(&self) -> Result<()> {
        let config = self.generate_smb_conf();
        tokio::fs::write(&self.smb_conf, config)
            .await
            .map_err(|e| Error::Internal(format!("Failed to write smb.conf: {}", e)))
    }

    /// Generate krb5.conf for AD
    fn generate_krb5_conf(&self) -> String {
        format!(
            r#"[libdefaults]
    default_realm = {}
    dns_lookup_kdc = true
    dns_lookup_realm = true
    ticket_lifetime = 24h
    renew_lifetime = 7d
    forwardable = true
    rdns = false
    default_ccache_name = KEYRING:persistent:%{{uid}}

[realms]
    {} = {{
        kdc = {}
        admin_server = {}
        default_domain = {}
    }}

[domain_realm]
    .{} = {}
    {} = {}
"#,
            self.config.kerberos_realm,
            self.config.kerberos_realm,
            self.config
                .domain_controller
                .as_deref()
                .unwrap_or(&self.config.domain),
            self.config
                .domain_controller
                .as_deref()
                .unwrap_or(&self.config.domain),
            self.config.domain.to_lowercase(),
            self.config.domain.to_lowercase(),
            self.config.kerberos_realm,
            self.config.domain.to_lowercase(),
            self.config.kerberos_realm,
        )
    }

    /// Write krb5.conf
    async fn write_krb5_conf(&self) -> Result<()> {
        let config = self.generate_krb5_conf();
        tokio::fs::write(&self.krb5_conf, config)
            .await
            .map_err(|e| Error::Internal(format!("Failed to write krb5.conf: {}", e)))
    }

    /// Configure NSS for winbind
    async fn configure_nss(&self) -> Result<()> {
        // Read current nsswitch.conf
        let content = tokio::fs::read_to_string("/etc/nsswitch.conf")
            .await
            .unwrap_or_default();

        let mut new_content = String::new();
        let mut passwd_done = false;
        let mut group_done = false;

        for line in content.lines() {
            if line.starts_with("passwd:") && !line.contains("winbind") {
                new_content.push_str(&format!("{} winbind\n", line.trim()));
                passwd_done = true;
            } else if line.starts_with("group:") && !line.contains("winbind") {
                new_content.push_str(&format!("{} winbind\n", line.trim()));
                group_done = true;
            } else {
                new_content.push_str(line);
                new_content.push('\n');
            }
        }

        if !passwd_done {
            new_content.push_str("passwd: files winbind\n");
        }
        if !group_done {
            new_content.push_str("group: files winbind\n");
        }

        tokio::fs::write("/etc/nsswitch.conf", new_content)
            .await
            .map_err(|e| Error::Internal(format!("Failed to write nsswitch.conf: {}", e)))
    }

    /// Configure PAM for winbind
    async fn configure_pam(&self) -> Result<()> {
        // This is simplified - real implementation would modify PAM config files
        // using pam-auth-update or similar
        Ok(())
    }

    /// Start winbind service (the helper picks systemd or OpenRC)
    async fn start_winbind(&self) -> Result<()> {
        if helper::service(ServiceUnit::Winbind, ServiceVerb::Start).await? {
            Ok(())
        } else {
            Err(Error::Internal("Failed to start winbind".to_string()))
        }
    }

    /// Stop winbind service
    async fn stop_winbind(&self) -> Result<()> {
        let _ = helper::service(ServiceUnit::Winbind, ServiceVerb::Stop).await;

        Ok(())
    }

    /// Check if winbind is running
    async fn is_winbind_running(&self) -> bool {
        helper::service(ServiceUnit::Winbind, ServiceVerb::Status)
            .await
            .unwrap_or(false)
    }

    /// Refresh winbind cache
    pub async fn refresh_cache(&self) -> Result<()> {
        let _ = helper::machine(MachineVerb::CacheFlush {}, "cache flush").await;

        Ok(())
    }

    /// Get AD status
    pub async fn get_status(&self) -> Result<AdStatus> {
        let join_status = self.get_join_status().await?;

        Ok(AdStatus {
            joined: join_status.joined,
            domain: join_status.domain,
            domain_controller: join_status.domain_controller,
            winbind_running: join_status.winbind_running,
            kerberos_realm: self.config.kerberos_realm.clone(),
            idmap_backend: self.config.idmap_backend.clone(),
        })
    }
}

/// AD status
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdStatus {
    pub joined: bool,
    pub domain: Option<String>,
    pub domain_controller: Option<String>,
    pub winbind_running: bool,
    pub kerberos_realm: String,
    pub idmap_backend: String,
}

impl Default for ActiveDirectoryManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ActiveDirectoryManager {
    /// Register DNS records for the machine account
    pub async fn register_dns(&self) -> Result<()> {
        helper::machine(MachineVerb::DnsRegister {}, "DNS registration failed").await
    }

    /// Unregister DNS records
    pub async fn unregister_dns(&self) -> Result<()> {
        helper::machine(MachineVerb::DnsUnregister {}, "DNS unregistration failed").await
    }

    /// Rotate machine account password
    pub async fn rotate_machine_password(&self) -> Result<()> {
        helper::machine(MachineVerb::ChangeTrustPw {}, "Password rotation failed").await
    }

    /// Get machine keytab from AD: `keytab_path` is `/etc/krb5.keytab` or `/etc/horcrux/keytabs/NAME.keytab` (root-owned, 0600, made by
    /// the helper); any other path is refused.
    pub async fn get_machine_keytab(&self, keytab_path: &str) -> Result<()> {
        let name = helper::keytab_name(keytab_path)?;
        helper::machine(MachineVerb::KeytabCreate { name }, "Keytab creation failed").await
    }

    /// Add service principal to keytab
    pub async fn add_keytab_principal(&self, principal: &str) -> Result<()> {
        let principal = helper::principal(principal)?;
        helper::machine(
            MachineVerb::KeytabAdd { principal },
            "Add keytab principal failed",
        )
        .await
    }

    /// List keytab principals (the system keytab is root-only: the helper reads it)
    pub async fn list_keytab_principals(&self) -> Result<Vec<String>> {
        Ok(helper::keytab_list("/etc/krb5.keytab")
            .await
            .unwrap_or_default())
    }

    /// Lookup user by SID
    pub async fn lookup_user_by_sid(&self, sid: &str) -> Result<AdUser> {
        let output = probe(Query::WbSidToName(sid)).await?;

        if !output.ok {
            return Err(Error::NotFound(format!("SID '{}' not found", sid)));
        }

        let name = output.stdout.trim().to_string();
        // Extract the actual username if format is DOMAIN\user
        let username = name.split('\\').next_back().unwrap_or(&name);

        self.get_user_info(username).await
    }

    /// Lookup group by SID
    pub async fn lookup_group_by_sid(&self, sid: &str) -> Result<AdGroup> {
        let output = probe(Query::WbSidToName(sid)).await?;

        if !output.ok {
            return Err(Error::NotFound(format!("SID '{}' not found", sid)));
        }

        let name = output.stdout.trim().to_string();
        let groupname = name.split('\\').next_back().unwrap_or(&name);

        self.get_group_info(groupname).await
    }

    /// Get user SID
    pub async fn get_user_sid(&self, username: &str) -> Result<String> {
        let output = probe(Query::WbNameToSid(username)).await?;

        if !output.ok {
            return Err(Error::NotFound(format!("User '{}' not found", username)));
        }

        // Output format: SID type
        let sid = output
            .stdout
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_string();
        Ok(sid)
    }

    /// Get group SID
    pub async fn get_group_sid(&self, groupname: &str) -> Result<String> {
        let output = probe(Query::WbNameToSid(groupname)).await?;

        if !output.ok {
            return Err(Error::NotFound(format!("Group '{}' not found", groupname)));
        }

        let sid = output
            .stdout
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_string();
        Ok(sid)
    }

    /// Test trust relationship
    pub async fn test_trust(&self) -> Result<TrustStatus> {
        let secret_ok = probe(Query::WbCheckSecret).await?.ok;
        let ping_ok = probe(Query::WbPing).await?.ok;

        Ok(TrustStatus {
            secret_valid: secret_ok,
            dc_reachable: ping_ok,
        })
    }

    /// List trusted domains
    pub async fn list_trusts(&self) -> Result<Vec<TrustedDomain>> {
        let output = probe(Query::WbAllDomains).await?;

        if !output.ok {
            return Ok(Vec::new());
        }

        let mut domains = Vec::new();

        for line in output.stdout.lines() {
            let name = line.trim();
            if !name.is_empty() {
                domains.push(TrustedDomain {
                    name: name.to_string(),
                    trust_type: "Unknown".to_string(),
                    is_transitive: false,
                });
            }
        }

        Ok(domains)
    }

    /// Ping domain controller
    pub async fn ping_dc(&self) -> Result<DcPingResult> {
        let start = std::time::Instant::now();

        let success = probe(Query::WbPing).await?.ok;
        let latency_ms = start.elapsed().as_millis() as u64;

        // Get DC name
        let dc_name = match probe(Query::WbDcName(&self.config.domain)).await {
            Ok(out) => out
                .stdout
                .lines()
                .find(|l| l.contains("DC name"))
                .and_then(|l| l.split(':').nth(1))
                .map(|s| s.trim().to_string()),
            Err(_) => None,
        };

        Ok(DcPingResult {
            success,
            latency_ms,
            dc_name,
        })
    }

    /// Configure NTP to sync with AD domain
    pub async fn configure_time_sync(&self) -> Result<()> {
        // Try to get DC as NTP server
        let dc = self
            .config
            .domain_controller
            .as_ref()
            .cloned()
            .unwrap_or_else(|| self.config.domain.clone());

        // Write chrony or ntp config
        let chrony_config = format!(
            r#"# AD Domain Controller time sync
server {} iburst prefer
driftfile /var/lib/chrony/drift
makestep 1.0 3
rtcsync
"#,
            dc
        );

        // Try chrony first
        if tokio::fs::write("/etc/chrony.conf", &chrony_config)
            .await
            .is_err()
        {
            // Fall back to ntp.conf format
            let ntp_config = format!(
                r#"# AD Domain Controller time sync
server {} iburst prefer
driftfile /var/lib/ntp/drift
"#,
                dc
            );

            tokio::fs::write("/etc/ntp.conf", &ntp_config)
                .await
                .map_err(|e| Error::Internal(format!("Failed to write NTP config: {}", e)))?;
        }

        // Restart the time service (whichever of the two is installed; the helper picks systemd or OpenRC)
        let _ = helper::service(ServiceUnit::Chronyd, ServiceVerb::Restart).await;
        let _ = helper::service(ServiceUnit::Ntpd, ServiceVerb::Restart).await;

        Ok(())
    }

    /// Get effective permissions for a user on a path: the owner, group and other bits of the file against the user's uid and group
    /// list (system calls, no process). Access control lists are not looked at.
    pub async fn get_effective_permissions(
        &self,
        username: &str,
        path: &str,
    ) -> Result<EffectivePermissions> {
        // Get user's SID
        let user_sid = self.get_user_sid(username).await.ok();

        // Get user's groups
        let groups = self.get_user_groups(username).await.unwrap_or_default();

        let (can_read, can_write, can_execute) = mode_access(username, path);

        Ok(EffectivePermissions {
            username: username.to_string(),
            path: path.to_string(),
            can_read,
            can_write,
            can_execute,
            groups,
            user_sid,
        })
    }

    /// Join domain with additional options
    pub async fn join_domain_advanced(&self, options: DomainJoinOptions) -> Result<()> {
        // Configure files first
        self.write_smb_conf().await?;
        self.write_krb5_conf().await?;

        // Configure time sync if requested
        if options.sync_time {
            let _ = self.configure_time_sync().await;
        }

        helper::join(
            &self.config.domain,
            &options.admin_user,
            &options.admin_password,
            options.computer_ou.as_deref(),
            options.no_dns_update,
        )
        .await?;

        // Register DNS if requested
        if options.register_dns {
            let _ = self.register_dns().await;
        }

        // Start winbind
        self.start_winbind().await?;

        // Configure NSS
        self.configure_nss().await?;

        // Configure PAM with advanced options
        if options.create_home_dirs {
            self.configure_pam_advanced(true).await?;
        } else {
            self.configure_pam().await?;
        }

        Ok(())
    }

    /// Configure PAM with additional options
    async fn configure_pam_advanced(&self, create_home: bool) -> Result<()> {
        let pam_winbind = r#"# Horcrux AD PAM configuration
auth        sufficient    pam_winbind.so
account     sufficient    pam_winbind.so
password    sufficient    pam_winbind.so
session     optional      pam_winbind.so
"#
        .to_string();

        tokio::fs::write("/etc/pam.d/horcrux-ad", &pam_winbind)
            .await
            .map_err(|e| Error::Internal(format!("Failed to write PAM config: {}", e)))?;

        if create_home {
            // Configure mkhomedir
            let mkhomedir =
                "session     optional      pam_mkhomedir.so skel=/etc/skel umask=0077\n";
            let mut content = tokio::fs::read_to_string("/etc/pam.d/horcrux-ad")
                .await
                .unwrap_or_default();
            content.push_str(mkhomedir);
            tokio::fs::write("/etc/pam.d/horcrux-ad", content)
                .await
                .map_err(|e| Error::Internal(format!("Failed to write PAM config: {}", e)))?;
        }

        Ok(())
    }

    /// Verify join prerequisites
    pub async fn verify_prerequisites(&self) -> Result<JoinPrerequisites> {
        let mut prereqs = JoinPrerequisites {
            dns_resolves: false,
            dc_reachable: false,
            ports_open: Vec::new(),
            time_synced: false,
            samba_installed: false,
            winbind_installed: false,
            krb5_installed: false,
            errors: Vec::new(),
        };

        // Check if samba, winbind and Kerberos are installed (a search of the PATH, no process)
        prereqs.samba_installed = probe::which("net");

        if !prereqs.samba_installed {
            prereqs
                .errors
                .push("Samba (net command) not installed".to_string());
        }

        prereqs.winbind_installed = probe::which("wbinfo");

        if !prereqs.winbind_installed {
            prereqs.errors.push("Winbind not installed".to_string());
        }

        prereqs.krb5_installed = probe::which("kinit");

        if !prereqs.krb5_installed {
            prereqs
                .errors
                .push("MIT Kerberos not installed".to_string());
        }

        // Check DNS resolution
        let dc = self
            .config
            .domain_controller
            .as_ref()
            .cloned()
            .unwrap_or_else(|| self.config.domain.clone());

        // Check DNS resolution (the resolver, as `host` would ask it)
        prereqs.dns_resolves = match tokio::time::timeout(
            Duration::from_secs(5),
            tokio::net::lookup_host((dc.as_str(), 0)),
        )
        .await
        {
            Ok(Ok(mut addrs)) => addrs.next().is_some(),
            _ => false,
        };
        if !prereqs.dns_resolves {
            prereqs.errors.push(format!("Cannot resolve {}", dc));
        }

        // Check the ports Kerberos, LDAP, SMB and the password service use: a TCP connection to each
        for port in [88u16, 389, 445, 464] {
            let open = matches!(
                tokio::time::timeout(
                    Duration::from_secs(3),
                    tokio::net::TcpStream::connect((dc.as_str(), port))
                )
                .await,
                Ok(Ok(_))
            );
            if open {
                prereqs.ports_open.push(port);
            }
        }

        // The DC answers on at least one of them (an ICMP echo needs a raw socket)
        prereqs.dc_reachable = !prereqs.ports_open.is_empty();
        if !prereqs.dc_reachable {
            prereqs.errors.push(format!("Cannot reach {}", dc));
        }

        // Check time sync: one SNTP query to the DC; less than 5 minutes apart is good, no answer is not held against the host
        prereqs.time_synced = match sntp_offset(&dc).await {
            Some(offset) => offset.abs() < 300.0,
            None => true,
        };

        if !prereqs.time_synced {
            prereqs
                .errors
                .push("Time not synchronized with DC (>5 min offset)".to_string());
        }

        Ok(prereqs)
    }
}

/// Trust status
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrustStatus {
    pub secret_valid: bool,
    pub dc_reachable: bool,
}

/// Trusted domain
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrustedDomain {
    pub name: String,
    pub trust_type: String,
    pub is_transitive: bool,
}

/// DC ping result
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DcPingResult {
    pub success: bool,
    pub latency_ms: u64,
    pub dc_name: Option<String>,
}

/// Effective permissions
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EffectivePermissions {
    pub username: String,
    pub path: String,
    pub can_read: bool,
    pub can_write: bool,
    pub can_execute: bool,
    pub groups: Vec<String>,
    pub user_sid: Option<String>,
}

/// Domain join options
#[derive(Debug, Clone)]
pub struct DomainJoinOptions {
    pub admin_user: String,
    pub admin_password: String,
    pub computer_ou: Option<String>,
    pub sync_time: bool,
    pub register_dns: bool,
    pub no_dns_update: bool,
    pub create_home_dirs: bool,
}

/// Join prerequisites check
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JoinPrerequisites {
    pub dns_resolves: bool,
    pub dc_reachable: bool,
    pub ports_open: Vec<u16>,
    pub time_synced: bool,
    pub samba_installed: bool,
    pub winbind_installed: bool,
    pub krb5_installed: bool,
    pub errors: Vec<String>,
}

/// The owner, group or other bits that apply to `username` on `path`: (read, write, execute).
fn mode_access(username: &str, path: &str) -> (bool, bool, bool) {
    use std::os::unix::fs::MetadataExt;
    let Ok(Some(user)) = nix::unistd::User::from_name(username) else {
        return (false, false, false);
    };
    let Ok(meta) = std::fs::metadata(path) else {
        return (false, false, false);
    };
    let mut gids = vec![user.gid];
    if let Ok(c) = std::ffi::CString::new(username) {
        if let Ok(g) = nix::unistd::getgrouplist(&c, user.gid) {
            gids = g;
        }
    }
    let mode = meta.mode();
    let bits = if user.uid.as_raw() == 0 {
        // root reads and writes everything; it runs what anyone may run (or any directory)
        let x = meta.is_dir() || mode & 0o111 != 0;
        return (true, true, x);
    } else if meta.uid() == user.uid.as_raw() {
        (mode >> 6) & 7
    } else if gids.iter().any(|g| g.as_raw() == meta.gid()) {
        (mode >> 3) & 7
    } else {
        mode & 7
    };
    (bits & 4 != 0, bits & 2 != 0, bits & 1 != 0)
}

/// Seconds the host's clock is off the server's, from one SNTP answer; `None` when there is none.
async fn sntp_offset(server: &str) -> Option<f64> {
    use std::time::{SystemTime, UNIX_EPOCH};
    let sock = tokio::net::UdpSocket::bind("0.0.0.0:0").await.ok()?;
    let mut req = [0u8; 48];
    req[0] = 0x1b;
    sock.connect((server, 123)).await.ok()?;
    sock.send(&req).await.ok()?;
    let mut buf = [0u8; 48];
    let n = tokio::time::timeout(Duration::from_secs(3), sock.recv(&mut buf))
        .await
        .ok()?
        .ok()?;
    if n < 48 {
        return None;
    }
    let secs = u32::from_be_bytes([buf[40], buf[41], buf[42], buf[43]]) as f64 - 2_208_988_800.0;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_secs_f64();
    Some(secs - now)
}
