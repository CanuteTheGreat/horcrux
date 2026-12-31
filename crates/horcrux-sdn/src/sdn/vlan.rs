//! VLAN (Virtual LAN) Implementation
//!
//! Provides VLAN tagging and bridge management for network isolation.
//! Uses Linux bridge interfaces with VLAN filtering. Changes go through the privileged helper's typed operations
//! (`horcrux-helper`, family 2); lists come from sysfs.

use super::bridge::{helper, ifname};
use horcrux_helper::proto::Op;

/// VLAN configuration
#[derive(Debug, Clone)]
pub struct VlanConfig {
    pub tag: u16,             // VLAN tag (1-4094)
    pub parent_iface: String, // Parent interface (e.g., "eth0")
    pub bridge: String,       // Bridge name (e.g., "vmbr0")
}

pub struct VlanManager;

fn sysfs_names(keep: impl Fn(&std::path::Path) -> bool) -> Result<Vec<String>, String> {
    let rd =
        std::fs::read_dir("/sys/class/net").map_err(|e| format!("Failed to list links: {e}"))?;
    let mut v: Vec<String> = rd
        .flatten()
        .filter(|e| keep(&e.path()))
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    v.sort();
    Ok(v)
}

impl VlanManager {
    /// Create a VLAN interface
    pub fn create_vlan(config: &VlanConfig) -> Result<(), String> {
        // Validate VLAN tag
        if config.tag < 1 || config.tag > 4094 {
            return Err(format!("Invalid VLAN tag: {} (must be 1-4094)", config.tag));
        }

        let vlan_iface = format!("{}.{}", config.parent_iface, config.tag);

        // ip link add link eth0 name eth0.100 type vlan id 100, then up
        helper(Op::VlanCreate {
            parent: ifname(&config.parent_iface)?,
            id: config.tag,
            name: ifname(&vlan_iface)?,
            protocol: horcrux_helper::proto::VlanProtocol::Dot1q,
        })
        .map_err(|e| format!("Failed to create VLAN interface: {e}"))?;

        // Add VLAN interface to bridge
        Self::add_to_bridge(&vlan_iface, &config.bridge)?;

        Ok(())
    }

    /// Delete a VLAN interface
    pub fn delete_vlan(parent_iface: &str, tag: u16) -> Result<(), String> {
        let vlan_iface = format!("{}.{}", parent_iface, tag);
        helper(Op::LinkDelete {
            name: ifname(&vlan_iface)?,
        })
        .map_err(|e| format!("Failed to delete VLAN interface: {e}"))
    }

    /// Create a Linux bridge with VLAN filtering
    pub fn create_bridge(bridge_name: &str) -> Result<(), String> {
        helper(Op::BridgeCreate {
            name: ifname(bridge_name)?,
            vlan_filtering: true,
            up: true,
        })
        .map_err(|e| format!("Failed to create bridge: {e}"))
    }

    /// Delete a Linux bridge
    pub fn delete_bridge(bridge_name: &str) -> Result<(), String> {
        let n = ifname(bridge_name)?;
        // Bring bridge down first
        let _ = helper(Op::LinkSetState {
            name: n.clone(),
            up: false,
        });
        helper(Op::LinkDelete { name: n }).map_err(|e| format!("Failed to delete bridge: {e}"))
    }

    /// Add interface to bridge
    pub fn add_to_bridge(iface: &str, bridge: &str) -> Result<(), String> {
        helper(Op::BridgePortAdd {
            bridge: ifname(bridge)?,
            port: ifname(iface)?,
        })
        .map_err(|e| format!("Failed to add interface to bridge: {e}"))
    }

    /// Remove interface from bridge
    pub fn remove_from_bridge(iface: &str) -> Result<(), String> {
        helper(Op::BridgePortRemove {
            port: ifname(iface)?,
        })
        .map_err(|e| format!("Failed to remove interface from bridge: {e}"))
    }

    /// List all VLAN interfaces (links whose uevent says DEVTYPE=vlan)
    pub fn list_vlans() -> Result<Vec<String>, String> {
        sysfs_names(|p| {
            std::fs::read_to_string(p.join("uevent"))
                .map(|u| u.lines().any(|l| l == "DEVTYPE=vlan"))
                .unwrap_or(false)
        })
    }

    /// List all bridges
    pub fn list_bridges() -> Result<Vec<String>, String> {
        sysfs_names(|p| p.join("bridge").is_dir())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_vlan_tag_validation() {
        let config = VlanConfig {
            tag: 0, // Invalid
            parent_iface: "eth0".to_string(),
            bridge: "vmbr0".to_string(),
        };

        assert!(VlanManager::create_vlan(&config).is_err());

        let config = VlanConfig {
            tag: 5000, // Invalid
            parent_iface: "eth0".to_string(),
            bridge: "vmbr0".to_string(),
        };

        assert!(VlanManager::create_vlan(&config).is_err());
    }

    #[test]
    fn lists_read_sysfs() {
        assert!(VlanManager::list_bridges().is_ok());
        assert!(VlanManager::list_vlans().is_ok());
    }
}
