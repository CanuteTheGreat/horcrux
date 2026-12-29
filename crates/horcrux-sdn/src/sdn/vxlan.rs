//! VXLAN (Virtual Extensible LAN) Implementation
//!
//! Provides overlay networking across physical network boundaries.
//! VXLAN encapsulates Layer 2 frames in UDP packets for tunneling.

use horcrux_helper::proto::{IfName, Op, VxlanWhat};
use std::net::IpAddr;

/// VXLAN configuration
#[derive(Debug, Clone)]
pub struct VxlanConfig {
    pub vni: u32,                // VXLAN Network Identifier (0-16777215)
    pub local_ip: IpAddr,        // Local tunnel endpoint
    pub group: Option<IpAddr>,   // Multicast group (optional)
    pub remote_ips: Vec<IpAddr>, // Remote tunnel endpoints (for unicast)
    pub port: u16,               // UDP port (default: 4789)
    pub bridge: String,          // Bridge to attach to
    pub device: String,          // Physical device to use (e.g., "eth0", "bond0")
}

pub struct VxlanManager;

impl VxlanManager {
    fn call(op: Op) -> Result<serde_json::Value, String> {
        horcrux_helper::client::backend()
            .call(op)
            .map_err(|e| e.message)
    }

    fn ifname(s: &str) -> Result<IfName, String> {
        IfName::new(s).map_err(|e| e.to_string())
    }

    /// Create a VXLAN interface
    pub fn create_vxlan(config: &VxlanConfig) -> Result<(), String> {
        // Validate VNI
        if config.vni > 16777215 {
            return Err(format!(
                "Invalid VXLAN VNI: {} (must be 0-16777215)",
                config.vni
            ));
        }
        Self::call(Op::VxlanCreate {
            vni: config.vni,
            local: config.local_ip,
            group: config.group,
            remotes: config.remote_ips.clone(),
            port: config.port,
            bridge: Self::ifname(&config.bridge)?,
            device: Self::ifname(&config.device)?,
        })
        .map(|_| ())
    }

    /// Delete a VXLAN interface
    pub fn delete_vxlan(vni: u32) -> Result<(), String> {
        Self::call(Op::VxlanDelete { vni }).map(|_| ())
    }

    /// Add a remote tunnel endpoint (for unicast VXLAN)
    pub fn add_remote_endpoint(vxlan_iface: &str, remote_ip: &IpAddr) -> Result<(), String> {
        Self::call(Op::VxlanRemote {
            vni: Self::vni_of(vxlan_iface)?,
            remote: *remote_ip,
            add: true,
        })
        .map(|_| ())
    }

    /// Remove a remote tunnel endpoint
    pub fn remove_remote_endpoint(vxlan_iface: &str, remote_ip: &IpAddr) -> Result<(), String> {
        Self::call(Op::VxlanRemote {
            vni: Self::vni_of(vxlan_iface)?,
            remote: *remote_ip,
            add: false,
        })
        .map(|_| ())
    }

    fn vni_of(iface: &str) -> Result<u32, String> {
        iface
            .strip_prefix("vxlan")
            .and_then(|n| n.parse().ok())
            .ok_or_else(|| format!("{iface} is not a vxlan<VNI> interface"))
    }

    /// List all VXLAN interfaces
    pub fn list_vxlans() -> Result<Vec<String>, String> {
        let v = Self::call(Op::VxlanQuery {
            query: VxlanWhat::List {},
        })?;
        let stdout = v["text"].as_str().unwrap_or_default();
        let vxlans: Vec<String> = stdout
            .lines()
            .filter(|line| line.contains("vxlan"))
            .filter_map(|line| {
                line.split(':')
                    .nth(1)
                    .map(|s| s.trim().split('@').next().unwrap().to_string())
            })
            .collect();

        Ok(vxlans)
    }

    /// Get VXLAN interface details
    pub fn get_vxlan_info(vni: u32) -> Result<VxlanInfo, String> {
        let vxlan_iface = format!("vxlan{}", vni);
        let v = Self::call(Op::VxlanQuery {
            query: VxlanWhat::Info { vni },
        })
        .map_err(|e| format!("VXLAN interface not found: {e}"))?;
        let stdout = v["text"].as_str().unwrap_or_default();

        Ok(VxlanInfo {
            vni,
            interface: vxlan_iface,
            state: if stdout.contains("UP") {
                "up".to_string()
            } else {
                "down".to_string()
            },
        })
    }
}

/// VXLAN interface information
#[derive(Debug, Clone)]
pub struct VxlanInfo {
    pub vni: u32,
    pub interface: String,
    pub state: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_vni_validation() {
        let config = VxlanConfig {
            vni: 16777216, // Too large
            local_ip: "192.168.1.1".parse().unwrap(),
            group: None,
            remote_ips: vec![],
            port: 4789,
            bridge: "vmbr0".to_string(),
            device: "eth0".to_string(),
        };

        assert!(VxlanManager::create_vxlan(&config).is_err());
    }

    #[test]
    fn test_vxlan_interface_name() {
        let vni = 100;
        let expected = "vxlan100";
        assert_eq!(format!("vxlan{}", vni), expected);
    }
}
