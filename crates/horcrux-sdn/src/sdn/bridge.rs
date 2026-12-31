//! Bridge Management Module
//!
//! Manages Linux bridges for network connectivity. Changes go through the privileged helper's typed operations
//! (`horcrux-helper`, family 2): a root API runs them in-process, an unprivileged API asks the helper daemon. Reads come
//! from sysfs, which needs no privilege.

use horcrux_helper::client::backend;
use horcrux_helper::proto::{IfName, Op};

pub struct BridgeManager;

/// One helper operation; the error is the helper's own message.
pub(crate) fn helper(op: Op) -> Result<(), String> {
    backend().call(op).map(|_| ()).map_err(|e| e.message)
}

pub(crate) fn ifname(s: &str) -> Result<IfName, String> {
    IfName::new(s).map_err(|e| e.to_string())
}

impl BridgeManager {
    /// Create a Linux bridge (an existing one is fine) and bring it up
    pub fn create(name: &str) -> Result<(), String> {
        helper(Op::BridgeCreate {
            name: ifname(name)?,
            vlan_filtering: false,
            up: true,
        })
        .map_err(|e| format!("Failed to create bridge: {e}"))
    }

    /// Delete a bridge (one that is already gone is fine)
    pub fn delete(name: &str) -> Result<(), String> {
        let n = ifname(name)?;
        // Bring down first
        let _ = helper(Op::LinkSetState {
            name: n.clone(),
            up: false,
        });
        helper(Op::LinkDelete { name: n }).map_err(|e| format!("Failed to delete bridge: {e}"))
    }

    /// Set bridge state (up/down)
    pub fn set_state(name: &str, up: bool) -> Result<(), String> {
        helper(Op::LinkSetState {
            name: ifname(name)?,
            up,
        })
        .map_err(|e| format!("Failed to set bridge state: {e}"))
    }

    /// Add interface to bridge
    pub fn add_port(bridge: &str, interface: &str) -> Result<(), String> {
        helper(Op::BridgePortAdd {
            bridge: ifname(bridge)?,
            port: ifname(interface)?,
        })
        .map_err(|e| format!("Failed to add port to bridge: {e}"))
    }

    /// Remove interface from bridge
    pub fn remove_port(interface: &str) -> Result<(), String> {
        helper(Op::BridgePortRemove {
            port: ifname(interface)?,
        })
        .map_err(|e| format!("Failed to remove port from bridge: {e}"))
    }

    /// Enable VLAN filtering on bridge
    pub fn enable_vlan_filtering(bridge: &str) -> Result<(), String> {
        helper(Op::BridgeVlanFiltering {
            bridge: ifname(bridge)?,
            on: true,
        })
        .map_err(|e| format!("Failed to enable VLAN filtering: {e}"))
    }

    /// List all bridges (a device with a `bridge` directory in sysfs)
    pub fn list() -> Result<Vec<String>, String> {
        let rd = std::fs::read_dir("/sys/class/net")
            .map_err(|e| format!("Failed to list bridges: {e}"))?;
        let mut v: Vec<String> = rd
            .flatten()
            .filter(|e| e.path().join("bridge").is_dir())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        v.sort();
        Ok(v)
    }

    /// Get bridge ports (the entries of the bridge's `brif` directory)
    pub fn get_ports(bridge: &str) -> Result<Vec<String>, String> {
        let name = ifname(bridge)?;
        let dir = std::path::Path::new("/sys/class/net")
            .join(name.as_str())
            .join("brif");
        let rd = std::fs::read_dir(&dir).map_err(|e| format!("Failed to get bridge ports: {e}"))?;
        let mut v: Vec<String> = rd
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        v.sort();
        Ok(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bridge_names_are_validated_before_anything_is_asked_of_the_helper() {
        for bad in ["", "a/b", "a b", "0123456789abcdef", ".."] {
            assert!(BridgeManager::create(bad).is_err(), "{bad:?}");
            assert!(BridgeManager::add_port("vmbr0", bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn listing_reads_sysfs() {
        // works without root and never fails on a host with /sys
        assert!(BridgeManager::list().is_ok());
        assert!(BridgeManager::get_ports("no-such-bridge").is_err());
    }
}
