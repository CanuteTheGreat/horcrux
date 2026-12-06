//! Cloud-init integration for automated VM provisioning
//! Generates cloud-init ISO images with user-data and meta-data
use horcrux_common::Result;
use std::path::PathBuf;

/// Per-boot fixup shared with `ci/cloudinit-nic-rename.py` (which proves it against cloud-init's own renderer).
const NIC_MATCH_BOOTCMD: &str =
    include_str!("../../../../ci/fixtures/cloudinit-nic-bootcmd.golden");

pub use horcrux_common::cloudinit::{CloudInitConfig, EthernetConfig, NetworkConfig, UserConfig};

async fn set_private(p: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = tokio::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600)).await;
}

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

        // Create temporary directory for cloud-init files
        // Private working directory (0700): it holds the rendered user-data
        // (with resolved secrets) until the ISO is built, then is removed.
        let temp_dir = self.iso_dir.join(format!("cloudinit-{}", vm_id));
        tokio::fs::create_dir_all(&self.iso_dir).await?;
        {
            use std::os::unix::fs::PermissionsExt;
            let _ =
                tokio::fs::set_permissions(&self.iso_dir, std::fs::Permissions::from_mode(0o700))
                    .await;
        }
        let _ = tokio::fs::remove_dir_all(&temp_dir).await;
        tokio::fs::DirBuilder::new()
            .mode(0o700)
            .create(&temp_dir)
            .await?;

        // Generate meta-data
        let meta_data = self.generate_meta_data(&config.hostname, &config.ssh_keys);
        let meta_data_path = temp_dir.join("meta-data");
        tokio::fs::write(&meta_data_path, meta_data).await?;

        // Generate user-data
        let user_data = self.generate_user_data(config).await?;
        let user_data_path = temp_dir.join("user-data");
        tokio::fs::write(&user_data_path, user_data).await?;

        // Generate network-config if provided
        if let Some(network) = &config.network {
            let network_config = self.generate_network_config(network);
            let network_config_path = temp_dir.join("network-config");
            tokio::fs::write(&network_config_path, network_config).await?;
        }

        // Create ISO image using genisoimage or mkisofs
        let iso_path = self.iso_dir.join(format!("cloudinit-{}.iso", vm_id));
        if let Err(e) = self.create_iso(&temp_dir, &iso_path).await {
            tokio::fs::remove_dir_all(&temp_dir).await.ok();
            return Err(e);
        }

        // Clean up temporary directory (also when the ISO could not be built)
        tokio::fs::remove_dir_all(&temp_dir).await.ok();
        set_private(&iso_path).await;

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

    /// Hash a password with SHA-512 crypt. The clear text goes to the hasher
    /// on stdin, never on its command line (visible to every local user).
    async fn hash_password(&self, password: &str) -> Result<String> {
        use tokio::io::AsyncWriteExt;
        for (cmd, args) in [
            ("mkpasswd", vec!["--method=SHA-512", "--stdin"]),
            ("openssl", vec!["passwd", "-6", "-stdin"]),
        ] {
            let Ok(mut child) = tokio::process::Command::new(cmd)
                .args(&args)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
            else {
                continue;
            };
            if let Some(mut si) = child.stdin.take() {
                let _ = si.write_all(password.as_bytes()).await;
                let _ = si.write_all(b"\n").await;
            }
            if let Ok(out) = child.wait_with_output().await {
                if out.status.success() {
                    let h = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    if h.starts_with('$') {
                        return Ok(h);
                    }
                }
            }
        }
        Err(horcrux_common::Error::System(
            "Failed to hash password. Install mkpasswd or openssl.".to_string(),
        ))
    }

    /// Create ISO image from directory
    async fn create_iso(&self, source_dir: &PathBuf, output_iso: &PathBuf) -> Result<()> {
        // Try genisoimage first, then mkisofs, then xorriso
        let commands = vec!["genisoimage", "mkisofs", "xorriso"];

        for cmd in commands {
            let result = if cmd == "xorriso" {
                tokio::process::Command::new(cmd)
                    .arg("-as")
                    .arg("mkisofs")
                    .arg("-output")
                    .arg(output_iso)
                    .arg("-volid")
                    .arg("cidata")
                    .arg("-joliet")
                    .arg("-rock")
                    .arg(source_dir)
                    .output()
                    .await
            } else {
                tokio::process::Command::new(cmd)
                    .arg("-output")
                    .arg(output_iso)
                    .arg("-volid")
                    .arg("cidata")
                    .arg("-joliet")
                    .arg("-rock")
                    .arg(source_dir)
                    .output()
                    .await
            };

            match result {
                Ok(output) if output.status.success() => {
                    return Ok(());
                }
                Ok(_) => continue,
                Err(_) => continue,
            }
        }

        Err(horcrux_common::Error::System(
            "Failed to create ISO. Install genisoimage, mkisofs, or xorriso.".to_string(),
        ))
    }

    /// Delete cloud-init ISO
    pub async fn delete_iso(&self, vm_id: &str) -> Result<()> {
        let iso_path = self.iso_dir.join(format!("cloudinit-{}.iso", vm_id));
        if iso_path.exists() {
            tokio::fs::remove_file(&iso_path).await?;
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
