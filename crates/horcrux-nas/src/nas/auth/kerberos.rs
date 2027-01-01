//! Kerberos Authentication module
//!
//! Manages MIT Kerberos for authentication services.

use super::helper;
use super::probe::{self, probe, Query};
use horcrux_common::{Error, Result};
use horcrux_helper::proto::KrbEnctype;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Kerberos Configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KerberosConfig {
    /// Default realm
    pub default_realm: String,
    /// KDC servers (realm -> [servers])
    pub realms: HashMap<String, RealmConfig>,
    /// Domain to realm mappings
    pub domain_realm: HashMap<String, String>,
    /// DNS lookup for KDC
    pub dns_lookup_kdc: bool,
    /// DNS lookup for realm
    pub dns_lookup_realm: bool,
    /// Ticket lifetime
    pub ticket_lifetime: String,
    /// Renewable lifetime
    pub renew_lifetime: String,
    /// Forwardable tickets
    pub forwardable: bool,
    /// Proxiable tickets
    pub proxiable: bool,
}

/// Realm configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RealmConfig {
    /// KDC servers
    pub kdc: Vec<String>,
    /// Admin server
    pub admin_server: Option<String>,
    /// Default domain
    pub default_domain: Option<String>,
}

impl Default for KerberosConfig {
    fn default() -> Self {
        Self {
            default_realm: "HORCRUX.LOCAL".to_string(),
            realms: HashMap::new(),
            domain_realm: HashMap::new(),
            dns_lookup_kdc: true,
            dns_lookup_realm: true,
            ticket_lifetime: "24h".to_string(),
            renew_lifetime: "7d".to_string(),
            forwardable: true,
            proxiable: true,
        }
    }
}

/// Kerberos ticket information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KerberosTicket {
    /// Principal name
    pub principal: String,
    /// Issue time
    pub issue_time: i64,
    /// Expiration time
    pub expire_time: i64,
    /// Renew until time
    pub renew_until: Option<i64>,
    /// Ticket flags
    pub flags: Vec<String>,
}

/// Kerberos principal
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KerberosPrincipal {
    /// Principal name
    pub name: String,
    /// Principal type (user, service, host)
    pub principal_type: String,
    /// Policy name
    pub policy: Option<String>,
    /// Last password change
    pub last_password_change: Option<i64>,
    /// Password expiration
    pub password_expiration: Option<i64>,
    /// Maximum ticket life
    pub max_ticket_life: Option<String>,
    /// Maximum renewable life
    pub max_renewable_life: Option<String>,
}

/// Kerberos Manager
pub struct KerberosManager {
    config: KerberosConfig,
    krb5_conf: String,
    keytab_path: String,
}

/// Reject strings containing characters that would let untrusted input break
/// out of a single line of an interactive `ktutil`/`kadmin` stdin script
/// (newline, carriage return, or NUL). Several functions below build
/// multi-line command scripts for these tools by interpolating caller-
/// supplied principal/password/path values with `format!` and feeding the
/// result over stdin; without this check a value containing e.g. `"\n"`
/// could inject arbitrary additional `ktutil`/`kadmin` commands (such as
/// `write_kt <arbitrary path>` or `delete_entry`).
fn reject_script_injection(field: &str, value: &str) -> Result<()> {
    if value.contains('\n') || value.contains('\r') || value.contains('\0') {
        return Err(Error::Internal(format!(
            "invalid {}: must not contain newline, carriage return, or NUL bytes",
            field
        )));
    }
    Ok(())
}

impl KerberosManager {
    /// Create a new Kerberos manager
    pub fn new() -> Self {
        Self {
            config: KerberosConfig::default(),
            krb5_conf: "/etc/krb5.conf".to_string(),
            keytab_path: "/etc/krb5.keytab".to_string(),
        }
    }

    /// Set configuration
    pub fn set_config(&mut self, config: KerberosConfig) {
        self.config = config;
    }

    /// Generate krb5.conf content
    pub fn generate_config(&self) -> String {
        let mut config = String::new();

        // [libdefaults]
        config.push_str("[libdefaults]\n");
        config.push_str(&format!(
            "    default_realm = {}\n",
            self.config.default_realm
        ));
        config.push_str(&format!(
            "    dns_lookup_kdc = {}\n",
            self.config.dns_lookup_kdc
        ));
        config.push_str(&format!(
            "    dns_lookup_realm = {}\n",
            self.config.dns_lookup_realm
        ));
        config.push_str(&format!(
            "    ticket_lifetime = {}\n",
            self.config.ticket_lifetime
        ));
        config.push_str(&format!(
            "    renew_lifetime = {}\n",
            self.config.renew_lifetime
        ));
        config.push_str(&format!("    forwardable = {}\n", self.config.forwardable));
        config.push_str(&format!("    proxiable = {}\n", self.config.proxiable));
        config.push_str("    default_ccache_name = KEYRING:persistent:%{uid}\n");
        config.push('\n');

        // [realms]
        config.push_str("[realms]\n");
        for (realm, realm_config) in &self.config.realms {
            config.push_str(&format!("    {} = {{\n", realm));
            for kdc in &realm_config.kdc {
                config.push_str(&format!("        kdc = {}\n", kdc));
            }
            if let Some(ref admin) = realm_config.admin_server {
                config.push_str(&format!("        admin_server = {}\n", admin));
            }
            if let Some(ref domain) = realm_config.default_domain {
                config.push_str(&format!("        default_domain = {}\n", domain));
            }
            config.push_str("    }\n");
        }
        config.push('\n');

        // [domain_realm]
        if !self.config.domain_realm.is_empty() {
            config.push_str("[domain_realm]\n");
            for (domain, realm) in &self.config.domain_realm {
                config.push_str(&format!("    {} = {}\n", domain, realm));
                config.push_str(&format!("    .{} = {}\n", domain, realm));
            }
            config.push('\n');
        }

        config
    }

    /// Write krb5.conf
    pub async fn write_config(&self) -> Result<()> {
        let config = self.generate_config();
        tokio::fs::write(&self.krb5_conf, config)
            .await
            .map_err(|e| Error::Internal(format!("Failed to write krb5.conf: {}", e)))
    }

    /// Test Kerberos configuration: the client tools are installed (a search of the PATH)
    pub async fn test_config(&self) -> Result<bool> {
        Ok(probe::which("kinit"))
    }

    /// Obtain TGT for a principal (the API account's own credential cache; the password is on `kinit`'s standard input)
    pub async fn kinit(&self, principal: &str, password: &str) -> Result<()> {
        let output = probe(Query::Kinit {
            principal,
            password,
        })
        .await?;

        if !output.ok {
            return Err(Error::Authentication(format!(
                "kinit failed: {}",
                output.stderr
            )));
        }

        Ok(())
    }

    /// Obtain TGT using a keytab file the API account can read (the API's own credential cache). The keytabs the helper keeps are
    /// root-only: they are not read here.
    pub async fn kinit_keytab(&self, principal: &str, keytab: Option<&str>) -> Result<()> {
        let keytab_path = keytab.unwrap_or(&self.keytab_path);

        let output = probe(Query::KinitKeytab {
            principal,
            keytab: keytab_path,
        })
        .await?;

        if !output.ok {
            return Err(Error::Authentication(format!(
                "kinit failed: {}",
                output.stderr
            )));
        }

        Ok(())
    }

    /// Destroy credentials
    pub async fn kdestroy(&self) -> Result<()> {
        let output = probe(Query::Kdestroy).await?;

        if !output.ok {
            return Err(Error::Internal(format!(
                "kdestroy failed: {}",
                output.stderr
            )));
        }

        Ok(())
    }

    /// List current tickets
    pub async fn klist(&self) -> Result<Vec<KerberosTicket>> {
        let output = probe(Query::KlistCaches).await?;

        if !output.ok {
            return Ok(Vec::new());
        }

        Ok(Self::parse_klist(&output.stdout))
    }

    /// Parse klist output
    fn parse_klist(output: &str) -> Vec<KerberosTicket> {
        let mut tickets = Vec::new();

        for line in output.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with("Principal") || line.starts_with("---") {
                continue;
            }

            // Parse ticket entry (simplified)
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 2 {
                tickets.push(KerberosTicket {
                    principal: parts.last().unwrap_or(&"").to_string(),
                    issue_time: chrono::Utc::now().timestamp(),
                    expire_time: chrono::Utc::now().timestamp() + 86400,
                    renew_until: None,
                    flags: Vec::new(),
                });
            }
        }

        tickets
    }

    /// Create a keytab entry (the helper writes it: root-owned, 0600; `keytab` must be
    /// `/etc/horcrux/keytabs/NAME.keytab`: the default `/etc/krb5.keytab` is written by `net ads keytab` only and is refused)
    pub async fn create_keytab(
        &self,
        principal: &str,
        password: &str,
        keytab: Option<&str>,
    ) -> Result<()> {
        let keytab_path = keytab.unwrap_or(&self.keytab_path);
        reject_script_injection("principal", principal)?;
        reject_script_injection("password", password)?;
        reject_script_injection("keytab path", keytab_path)?;

        helper::keytab_install(
            keytab_path,
            principal,
            password,
            vec![KrbEnctype::Aes256Sha1],
        )
        .await
    }

    /// List keytab entries (the helper reads the file: a keytab is root-only)
    pub async fn list_keytab(&self, keytab: Option<&str>) -> Result<Vec<String>> {
        let keytab_path = keytab.unwrap_or(&self.keytab_path);

        Ok(helper::keytab_list(keytab_path).await.unwrap_or_default())
    }

    /// Verify that the keytab holds the principal. (A ticket request with the file would need a keytab the API account can read; the
    /// helper's keytabs are root-only, so this looks at the entries and does not ask the KDC.)
    pub async fn verify_keytab(&self, principal: &str, keytab: Option<&str>) -> Result<bool> {
        let entries = self.list_keytab(keytab).await?;
        Ok(entries.iter().any(|e| e == principal))
    }

    /// Get Kerberos status
    pub async fn get_status(&self) -> Result<KerberosStatus> {
        let config_exists = tokio::fs::metadata(&self.krb5_conf).await.is_ok();
        let keytab_exists = tokio::fs::metadata(&self.keytab_path).await.is_ok();
        let tickets = self.klist().await.unwrap_or_default();

        Ok(KerberosStatus {
            configured: config_exists,
            default_realm: self.config.default_realm.clone(),
            keytab_exists,
            active_tickets: tickets.len() as u32,
            realms: self.config.realms.keys().cloned().collect(),
        })
    }

    /// Configure PAM for Kerberos authentication
    pub async fn configure_pam(&self) -> Result<()> {
        // Generate pam_krb5.conf
        let pam_config = format!(
            r#"# Horcrux Kerberos PAM configuration
[pam]
    krb5_auth = true
    krb5_ccache_type = KEYRING
    krb5_validate = true
    ticket_lifetime = {}
    renew_lifetime = {}
"#,
            self.config.ticket_lifetime, self.config.renew_lifetime,
        );

        tokio::fs::write("/etc/security/pam_krb5.conf", pam_config)
            .await
            .map_err(|e| Error::Internal(format!("Failed to write pam_krb5.conf: {}", e)))?;

        Ok(())
    }

    /// Add a realm to configuration
    pub fn add_realm(&mut self, realm: &str, kdc: Vec<String>, admin_server: Option<String>) {
        self.config.realms.insert(
            realm.to_string(),
            RealmConfig {
                kdc,
                admin_server,
                default_domain: None,
            },
        );
    }

    /// Remove a realm from configuration
    pub fn remove_realm(&mut self, realm: &str) {
        self.config.realms.remove(realm);
    }

    /// Add domain to realm mapping
    pub fn add_domain_mapping(&mut self, domain: &str, realm: &str) {
        self.config
            .domain_realm
            .insert(domain.to_string(), realm.to_string());
    }
}

/// Kerberos status
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KerberosStatus {
    pub configured: bool,
    pub default_realm: String,
    pub keytab_exists: bool,
    pub active_tickets: u32,
    pub realms: Vec<String>,
}

impl Default for KerberosManager {
    fn default() -> Self {
        Self::new()
    }
}

impl KerberosManager {
    /// Add entry to keytab with specific encryption types (the entries the keytab already has for the principal are replaced)
    pub async fn add_keytab_entry(
        &self,
        principal: &str,
        password: &str,
        keytab: Option<&str>,
        enctypes: &[&str],
    ) -> Result<()> {
        let keytab_path = keytab.unwrap_or(&self.keytab_path);
        let enctypes = if enctypes.is_empty() {
            vec![
                "aes256-cts-hmac-sha1-96",
                "aes128-cts-hmac-sha1-96",
                "arcfour-hmac",
            ]
        } else {
            enctypes.to_vec()
        };

        reject_script_injection("principal", principal)?;
        reject_script_injection("password", password)?;
        reject_script_injection("keytab path", keytab_path)?;
        for enctype in &enctypes {
            reject_script_injection("encryption type", enctype)?;
        }
        let enctypes = enctypes
            .iter()
            .map(|e| helper::enctype(e))
            .collect::<Result<Vec<_>>>()?;

        helper::keytab_install(keytab_path, principal, password, enctypes).await
    }

    /// Remove entry from keytab
    pub async fn remove_keytab_entry(&self, principal: &str, keytab: Option<&str>) -> Result<()> {
        let keytab_path = keytab.unwrap_or(&self.keytab_path);

        helper::keytab_remove(keytab_path, principal).await
    }

    /// Create service principal keytab
    pub async fn create_service_keytab(
        &self,
        service: &str,
        hostname: &str,
        realm: &str,
        password: &str,
        keytab: &str,
    ) -> Result<()> {
        let principal = format!("{}/{}@{}", service, hostname, realm);
        self.add_keytab_entry(&principal, password, Some(keytab), &[])
            .await
    }

    /// Renew TGT
    pub async fn krenew(&self) -> Result<()> {
        let output = probe(Query::KinitRenew).await?;

        if !output.ok {
            return Err(Error::Internal(format!(
                "kinit -R failed: {}",
                output.stderr
            )));
        }

        Ok(())
    }

    /// Get ticket details
    pub async fn get_ticket_details(&self) -> Result<TicketDetails> {
        let output = probe(Query::KlistDetails).await?;

        if !output.ok {
            return Err(Error::NotFound("No valid tickets".to_string()));
        }

        Ok(Self::parse_ticket_details(&output.stdout))
    }

    fn parse_ticket_details(output: &str) -> TicketDetails {
        let mut details = TicketDetails {
            principal: String::new(),
            cache_name: String::new(),
            tickets: Vec::new(),
        };

        let mut current_ticket: Option<TicketInfo> = None;

        for line in output.lines() {
            let line = line.trim();

            if line.starts_with("Ticket cache:") {
                details.cache_name = line.replace("Ticket cache:", "").trim().to_string();
            } else if line.starts_with("Default principal:") {
                details.principal = line.replace("Default principal:", "").trim().to_string();
            } else if line.contains("@") && !line.starts_with("Valid") && !line.starts_with("renew")
            {
                if let Some(ticket) = current_ticket.take() {
                    details.tickets.push(ticket);
                }

                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.len() >= 5 {
                    current_ticket = Some(TicketInfo {
                        service_principal: parts.last().unwrap_or(&"").to_string(),
                        valid_starting: format!(
                            "{} {}",
                            parts.first().unwrap_or(&""),
                            parts.get(1).unwrap_or(&"")
                        ),
                        expires: format!(
                            "{} {}",
                            parts.get(2).unwrap_or(&""),
                            parts.get(3).unwrap_or(&"")
                        ),
                        renew_until: None,
                        flags: Vec::new(),
                        encryption: String::new(),
                    });
                }
            } else if line.starts_with("renew until") {
                if let Some(ref mut ticket) = current_ticket {
                    ticket.renew_until = Some(line.replace("renew until", "").trim().to_string());
                }
            } else if line.starts_with("Etype") {
                if let Some(ref mut ticket) = current_ticket {
                    ticket.encryption = line.to_string();
                }
            } else if line.starts_with("Flags:") {
                if let Some(ref mut ticket) = current_ticket {
                    ticket.flags = line
                        .replace("Flags:", "")
                        .split_whitespace()
                        .map(|s| s.to_string())
                        .collect();
                }
            }
        }

        if let Some(ticket) = current_ticket {
            details.tickets.push(ticket);
        }

        details
    }
}

/// Detailed ticket information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TicketDetails {
    pub principal: String,
    pub cache_name: String,
    pub tickets: Vec<TicketInfo>,
}

/// Individual ticket information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TicketInfo {
    pub service_principal: String,
    pub valid_starting: String,
    pub expires: String,
    pub renew_until: Option<String>,
    pub flags: Vec<String>,
    pub encryption: String,
}

#[cfg(test)]
mod injection_guard_tests {
    use super::*;

    #[test]
    fn rejects_newline_in_password() {
        assert!(reject_script_injection("password", "normal-pass").is_ok());
        assert!(
            reject_script_injection("password", "pw\nwrite_kt /etc/cron.d/evil\nquit").is_err()
        );
    }

    #[test]
    fn rejects_carriage_return_and_nul() {
        assert!(reject_script_injection("principal", "host/foo\r\nquit").is_err());
        assert!(reject_script_injection("principal", "host/foo\0bar").is_err());
    }

    #[tokio::test]
    async fn create_keytab_rejects_malicious_password() {
        let mgr = KerberosManager::new();
        let result = mgr
            .create_keytab(
                "host/example.com@EXAMPLE.COM",
                "pw\nwrite_kt /tmp/pwned.keytab\nquit",
                Some("/tmp/does-not-matter.keytab"),
            )
            .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn add_keytab_entry_rejects_malicious_principal() {
        let mgr = KerberosManager::new();
        let result = mgr
            .add_keytab_entry(
                "host/example.com@EXAMPLE.COM\nwrite_kt /tmp/pwned.keytab",
                "normal-password",
                Some("/tmp/does-not-matter.keytab"),
                &[],
            )
            .await;
        assert!(result.is_err());
    }
}
