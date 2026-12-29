//! Cloud-init integration for automated VM provisioning
//! Generates cloud-init ISO images with user-data and meta-data
use horcrux_common::Result;
use std::path::PathBuf;

/// Per-boot fixup shared with `ci/cloudinit-nic-rename.py` (which proves it against cloud-init's own renderer).
const NIC_MATCH_BOOTCMD: &str =
    include_str!("../../../../ci/fixtures/cloudinit-nic-bootcmd.golden");

pub use horcrux_common::cloudinit::{CloudInitConfig, EthernetConfig, NetworkConfig, UserConfig};

/// Cloud-init manager
pub struct CloudInitManager {
    iso_dir: PathBuf,
}

impl CloudInitManager {
    pub fn new(iso_dir: PathBuf) -> Self {
        Self { iso_dir }
    }

    /// Generate cloud-init ISO image
    pub async fn generate_iso(&self, vm_id: &str, config: &CloudInitConfig) -> Result<PathBuf> {
        tracing::info!("Generating cloud-init ISO for VM {}", vm_id);

        // The three files are rendered here (with resolved secrets) and travel in one request: the privileged helper stages them
        // in a directory of its own, builds the ISO below the policy's write roots and removes the staging directory.
        let meta_data = self.generate_meta_data(&config.hostname, &config.ssh_keys);
        let user_data = self.generate_user_data(config).await?;
        let network_config = config
            .network
            .as_ref()
            .map(|n| self.generate_network_config(n));

        let iso_path = self.iso_dir.join(format!("cloudinit-{}.iso", vm_id));
        // a seed built before is replaced
        if iso_path.exists() {
            self.delete_iso(vm_id).await?;
        }
        let text = |t: String| {
            horcrux_helper::proto::CloudText::new(&t)
                .map_err(|e| horcrux_common::Error::Validation(format!("cloud-init file: {e}")))
        };
        let op = horcrux_helper::proto::Op::CloudInitIso {
            path: horcrux_helper::proto::AbsPath::new(&iso_path.to_string_lossy())
                .map_err(|e| horcrux_common::Error::Validation(e.to_string()))?,
            user_data: text(user_data)?,
            meta_data: text(meta_data)?,
            network_config: network_config.map(text).transpose()?,
            vm_id: horcrux_helper::proto::VmId::new(vm_id).ok(),
        };
        crate::storage::helper::call(op).await?;

        tracing::info!("Cloud-init ISO created: {}", iso_path.display());
        Ok(iso_path)
    }

    /// Generate meta-data file.
    ///
    /// Written as JSON: cloud-init parses meta-data as YAML (JSON is a
    /// subset), while CirrOS and other minimal NoCloud implementations
    /// only accept JSON - a `key: value` file made them reject the whole
    /// seed and fall back to minutes of EC2 metadata retries.
    fn generate_meta_data(&self, hostname: &str, ssh_keys: &[String]) -> String {
        let mut meta = serde_json::json!({
            "instance-id": uuid::Uuid::new_v4().to_string(),
            "local-hostname": hostname,
        });
        // SSH keys also travel as meta-data `public-keys` (the NoCloud/EC2
        // convention): cloud-init reads them from there as well as from
        // user-data, and CirrOS and other minimal guests only read meta-data.
        if !ssh_keys.is_empty() {
            meta["public-keys"] = serde_json::json!(ssh_keys);
        }
        let mut s = meta.to_string();
        s.push('\n');
        s
    }

    /// Generate user-data file (cloud-config format)
    async fn generate_user_data(&self, config: &CloudInitConfig) -> Result<String> {
        let mut user_data = String::from("#cloud-config\n");

        // Hostname
        user_data.push_str(&format!("hostname: {}\n", config.hostname));
        user_data.push_str(&format!("fqdn: {}.local\n", config.hostname));
        user_data.push_str("manage_etc_hosts: true\n\n");

        // User configuration
        if let Some(user) = &config.user {
            user_data.push_str("users:\n");
            user_data.push_str("  - name: ");
            user_data.push_str(&user.name);
            user_data.push('\n');

            if user.sudo {
                user_data.push_str("    sudo: ALL=(ALL) NOPASSWD:ALL\n");
            }

            user_data.push_str("    groups: sudo\n");

            if let Some(shell) = &user.shell {
                user_data.push_str(&format!("    shell: {}\n", shell));
            } else {
                user_data.push_str("    shell: /bin/bash\n");
            }

            // Password (prefer hashed, but support plain for convenience)
            if let Some(hashed) = &user.password {
                user_data.push_str(&format!("    passwd: {}\n", hashed));
            } else if let Some(plain) = &user.plain_password {
                // Hash the password using SHA-512
                let hashed = self.hash_password(plain).await?;
                user_data.push_str(&format!("    passwd: {}\n", hashed));
            }

            user_data.push_str("    lock_passwd: false\n");
        }

        // SSH keys
        if !config.ssh_keys.is_empty() {
            user_data.push_str("\nssh_authorized_keys:\n");
            for key in &config.ssh_keys {
                user_data.push_str(&format!("  - {}\n", key));
            }
        }

        // Packages to install
        if !config.packages.is_empty() {
            user_data.push_str("\npackages:\n");
            for package in &config.packages {
                user_data.push_str(&format!("  - {}\n", package));
            }
        }

        // Commands to run
        if !config.runcmd.is_empty() {
            user_data.push_str("\nruncmd:\n");
            for cmd in &config.runcmd {
                user_data.push_str(&format!("  - {}\n", cmd));
            }
        }

        // cloud-init's networkd renderer writes `Name=<id>` next to the MAC in [Match] (it relies on
        // renaming the NIC itself); a NIC that arrives under another kernel name (eth0 -> enp0s3) is then
        // left unmanaged. Every boot, drop the Name= line from the rendered files so the MAC alone matches.
        if config
            .network
            .as_ref()
            .is_some_and(|n| n.ethernets.iter().any(|e| e.mac.is_some()))
        {
            user_data.push('\n');
            user_data.push_str(NIC_MATCH_BOOTCMD);
        }

        // SSH configuration
        user_data.push_str("\nssh_pwauth: true\n");
        user_data.push_str("disable_root: false\n");
        user_data.push_str("package_update: true\n");
        user_data.push_str("package_upgrade: true\n");

        Ok(user_data)
    }

    /// Generate network-config file (Netplan format)
    fn generate_network_config(&self, network: &NetworkConfig) -> String {
        let mut config = format!("version: {}\n", network.version);

        if !network.ethernets.is_empty() {
            config.push_str("ethernets:\n");

            for eth in &network.ethernets {
                config.push_str(&format!("  {}:\n", eth.name));
                // Match on the MAC only: the kernel name (eth0/ens18/enp0s3)
                // depends on PCI slot and machine type, and a seed that
                // pins a name leaves the NIC unmanaged after a move.
                if let Some(mac) = eth.mac.as_deref().filter(|m| !m.trim().is_empty()) {
                    config.push_str(&format!(
                        "    match:\n      macaddress: \"{}\"\n",
                        mac.trim().to_ascii_lowercase()
                    ));
                }

                if eth.dhcp4 {
                    config.push_str("    dhcp4: true\n");
                } else {
                    config.push_str("    dhcp4: false\n");

                    if !eth.addresses.is_empty() {
                        config.push_str("    addresses:\n");
                        for addr in &eth.addresses {
                            config.push_str(&format!("      - {}\n", addr));
                        }
                    }

                    if let Some(gateway) = &eth.gateway4 {
                        config.push_str(&format!("    gateway4: {}\n", gateway));
                    }

                    if !eth.nameservers.is_empty() {
                        config.push_str("    nameservers:\n");
                        config.push_str("      addresses:\n");
                        for ns in &eth.nameservers {
                            config.push_str(&format!("        - {}\n", ns));
                        }
                    }
                }
            }
        }

        config
    }

    /// Hash a password with SHA-512 crypt, in this process (nothing is started, the clear text goes nowhere else).
    async fn hash_password(&self, password: &str) -> Result<String> {
        pwhash::sha512_crypt::hash(password)
            .map_err(|e| horcrux_common::Error::System(format!("Failed to hash password: {e}")))
    }

    /// Delete cloud-init ISO
    pub async fn delete_iso(&self, vm_id: &str) -> Result<()> {
        let iso_path = self.iso_dir.join(format!("cloudinit-{}.iso", vm_id));
        if iso_path.exists() {
            crate::storage::helper::call(horcrux_helper::proto::Op::ImageDelete {
                path: horcrux_helper::proto::AbsPath::new(&iso_path.to_string_lossy())
                    .map_err(|e| horcrux_common::Error::Validation(e.to_string()))?,
            })
            .await?;
            tracing::info!("Deleted cloud-init ISO: {}", iso_path.display());
        }
        Ok(())
    }

    /// Get ISO path for VM
    pub fn get_iso_path(&self, vm_id: &str) -> PathBuf {
        self.iso_dir.join(format!("cloudinit-{}.iso", vm_id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_generate_meta_data() {
        let manager = CloudInitManager::new(PathBuf::from("/tmp/cloudinit"));
        let meta_data = manager.generate_meta_data("test-vm", &[]);

        // JSON (valid YAML too), so JSON-only NoCloud readers accept it.
        let v: serde_json::Value = serde_json::from_str(&meta_data).expect("meta-data is JSON");
        assert_eq!(v["local-hostname"], "test-vm");
        assert!(uuid::Uuid::parse_str(v["instance-id"].as_str().unwrap()).is_ok());
        assert!(v.get("public-keys").is_none(), "no keys, no public-keys");

        let keys = vec!["ssh-ed25519 AAAA test@x".to_string()];
        let v: serde_json::Value =
            serde_json::from_str(&manager.generate_meta_data("test-vm", &keys)).unwrap();
        assert_eq!(v["public-keys"][0], "ssh-ed25519 AAAA test@x");
    }

    #[tokio::test]
    async fn test_generate_user_data() {
        let manager = CloudInitManager::new(PathBuf::from("/tmp/cloudinit"));

        let config = CloudInitConfig {
            hostname: "test-vm".to_string(),
            user: Some(UserConfig {
                name: "ubuntu".to_string(),
                password: None,
                plain_password: None,
                sudo: true,
                shell: Some("/bin/bash".to_string()),
            }),
            ssh_keys: vec!["ssh-rsa AAAA...".to_string()],
            network: None,
            packages: vec!["curl".to_string(), "vim".to_string()],
            runcmd: vec!["echo 'Hello World'".to_string()],
        };

        let user_data = manager.generate_user_data(&config).await.unwrap();

        assert!(user_data.contains("#cloud-config"));
        assert!(user_data.contains("hostname: test-vm"));
        assert!(user_data.contains("name: ubuntu"));
        assert!(user_data.contains("sudo: ALL=(ALL) NOPASSWD:ALL"));
        assert!(user_data.contains("ssh-rsa AAAA..."));
        assert!(user_data.contains("- curl"));
        assert!(user_data.contains("- vim"));
    }

    #[test]
    fn test_generate_network_config() {
        let manager = CloudInitManager::new(PathBuf::from("/tmp/cloudinit"));

        let network = NetworkConfig {
            version: 2,
            ethernets: vec![EthernetConfig {
                name: "eth0".to_string(),
                mac: None,
                dhcp4: false,
                addresses: vec!["192.168.1.100/24".to_string()],
                gateway4: Some("192.168.1.1".to_string()),
                nameservers: vec!["8.8.8.8".to_string(), "8.8.4.4".to_string()],
            }],
        };

        let config = manager.generate_network_config(&network);

        assert!(config.contains("version: 2"));
        assert!(config.contains("eth0:"));
        assert!(config.contains("dhcp4: false"));
        assert!(config.contains("192.168.1.100/24"));
        assert!(config.contains("gateway4: 192.168.1.1"));
        assert!(config.contains("8.8.8.8"));
    }

    #[tokio::test]
    async fn network_config_matches_the_nic_by_mac_never_by_kernel_name() {
        let manager = CloudInitManager::new(PathBuf::from("/tmp"));
        let network = NetworkConfig {
            version: 2,
            ethernets: vec![EthernetConfig {
                name: "nic0".to_string(),
                mac: Some("52:54:00:12:34:56".to_string()),
                dhcp4: true,
                addresses: vec![],
                gateway4: None,
                nameservers: vec![],
            }],
        };
        let config = manager.generate_network_config(&network);
        assert!(
            config.contains("match:\n      macaddress: \"52:54:00:12:34:56\""),
            "{config}"
        );
        assert!(!config.contains("set-name"), "{config}");
        // golden file shared with ci/cloudinit-nic-rename.py, which renders it with cloud-init's own networkd renderer
        let ud_cfg = CloudInitConfig {
            network: Some(network.clone()),
            ..Default::default()
        };
        let ud = manager.generate_user_data(&ud_cfg).await.unwrap();
        assert!(
            ud.contains("bootcmd:") && ud.contains("sed -i '/^Name=/d'"),
            "{ud}"
        );
        let golden = include_str!("../../../../ci/fixtures/cloudinit-network-config.golden");
        assert_eq!(config, golden);
    }
}
