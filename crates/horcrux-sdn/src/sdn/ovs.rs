/// Open vSwitch (OVS) Implementation
///
/// Provides advanced software-defined networking with OpenFlow support.
/// OVS is a production-grade multilayer virtual switch.
use horcrux_helper::proto::{
    Op, OvsController, OvsFailMode, OvsField, OvsName, OvsPortKind, OvsProtocol, OvsToken, OvsWhat,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// OVS bridge configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OvsBridge {
    pub name: String,
    pub datapath_type: DatapathType,
    pub fail_mode: Option<FailMode>,
    #[serde(default)]
    pub protocols: Vec<String>, // e.g., ["OpenFlow10", "OpenFlow13"]
    pub controller: Option<String>, // Controller address (e.g., "tcp:127.0.0.1:6633")
}

/// OVS datapath type
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DatapathType {
    System, // Kernel datapath
    Netdev, // Userspace datapath (DPDK)
}

/// Bridge fail mode
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FailMode {
    Standalone, // Act as learning switch
    Secure,     // Drop all packets without controller
}

/// OVS port configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OvsPort {
    pub name: String,
    pub port_type: PortType,
    pub tag: Option<u16>, // VLAN tag (1-4095)
    #[serde(default)]
    pub trunks: Vec<u16>, // Trunk VLANs
    #[serde(default)]
    pub options: HashMap<String, String>, // Type-specific options
}

/// OVS port type
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PortType {
    Internal, // Internal port
    Patch,    // Patch port (connects bridges)
    Vxlan,    // VXLAN tunnel
    Gre,      // GRE tunnel
    Geneve,   // Geneve tunnel
    System,   // System device (e.g., eth0)
}

/// OVS flow rule
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OvsFlow {
    pub table: u8,
    pub priority: u16,
    pub matches: HashMap<String, String>,
    pub actions: Vec<String>,
}

pub struct OvsManager;

impl OvsManager {
    /// Is `ovs-vsctl` there? (the helper runs it; a root API in its own process runs it itself)
    pub fn check_ovs_available() -> bool {
        Self::query(OvsWhat::Version {}).is_ok()
    }

    fn call(op: Op) -> Result<serde_json::Value, String> {
        horcrux_helper::client::backend()
            .call(op)
            .map_err(|e| e.message)
    }

    fn query(q: OvsWhat) -> Result<String, String> {
        let v = Self::call(Op::OvsQuery { query: q })?;
        Ok(v["text"].as_str().unwrap_or_default().to_string())
    }

    fn name(s: &str) -> Result<OvsName, String> {
        OvsName::new(s).map_err(|e| e.to_string())
    }

    pub fn get_ovs_version() -> Result<String, String> {
        let t = Self::query(OvsWhat::Version {})
            .map_err(|_| "OVS not found or not running".to_string())?;
        Ok(t.lines().next().unwrap_or("Unknown").to_string())
    }

    pub fn create_bridge(config: &OvsBridge) -> Result<(), String> {
        let protocols = config
            .protocols
            .iter()
            .map(|p| OvsProtocol::new(p).map_err(|e| e.to_string()))
            .collect::<Result<Vec<_>, _>>()?;
        let controller = match &config.controller {
            Some(c) => Some(OvsController::new(c).map_err(|e| e.to_string())?),
            None => None,
        };
        Self::call(Op::OvsBridgeCreate {
            name: Self::name(&config.name)?,
            netdev: matches!(config.datapath_type, DatapathType::Netdev),
            fail_mode: config.fail_mode.as_ref().map(|m| match m {
                FailMode::Standalone => OvsFailMode::Standalone,
                FailMode::Secure => OvsFailMode::Secure,
            }),
            protocols,
            controller,
        })
        .map(|_| ())
    }

    pub fn delete_bridge(bridge_name: &str) -> Result<(), String> {
        Self::call(Op::OvsBridgeDelete {
            name: Self::name(bridge_name)?,
        })
        .map(|_| ())
    }

    pub fn add_port(bridge_name: &str, port: &OvsPort) -> Result<(), String> {
        let opt = |k: &str| port.options.get(k);
        let ip = |k: &str, what: &str| -> Result<std::net::IpAddr, String> {
            opt(k)
                .ok_or_else(|| format!("{what} requires '{k}' option"))?
                .parse()
                .map_err(|_| format!("'{k}' is not an IP address"))
        };
        let kind = match &port.port_type {
            PortType::Internal => OvsPortKind::Internal {},
            PortType::System => OvsPortKind::System {},
            PortType::Patch => OvsPortKind::Patch {
                peer: Self::name(opt("peer").ok_or("Patch port requires 'peer' option")?)?,
            },
            PortType::Vxlan => OvsPortKind::Vxlan {
                remote_ip: ip("remote_ip", "VXLAN port")?,
                key: match opt("key") {
                    Some(k) => Some(k.parse().map_err(|_| "'key' is not a number".to_string())?),
                    None => None,
                },
            },
            PortType::Gre => OvsPortKind::Gre {
                remote_ip: ip("remote_ip", "GRE port")?,
            },
            PortType::Geneve => OvsPortKind::Geneve {
                remote_ip: ip("remote_ip", "Geneve port")?,
            },
        };
        Self::call(Op::OvsPortAdd {
            bridge: Self::name(bridge_name)?,
            port: Self::name(&port.name)?,
            kind,
            tag: port.tag,
            trunks: port.trunks.clone(),
        })
        .map(|_| ())
    }

    pub fn delete_port(bridge_name: &str, port_name: &str) -> Result<(), String> {
        Self::call(Op::OvsPortDelete {
            bridge: Self::name(bridge_name)?,
            port: Self::name(port_name)?,
        })
        .map(|_| ())
    }

    pub fn set_port_vlan(_bridge_name: &str, port_name: &str, vlan: u16) -> Result<(), String> {
        if vlan == 0 || vlan > 4095 {
            return Err(format!("Invalid VLAN tag: {} (must be 1-4095)", vlan));
        }
        Self::call(Op::OvsPortSetTag {
            port: Self::name(port_name)?,
            tag: vlan,
        })
        .map(|_| ())
    }

    pub fn set_port_trunks(
        _bridge_name: &str,
        port_name: &str,
        trunks: &[u16],
    ) -> Result<(), String> {
        Self::call(Op::OvsPortSetTrunks {
            port: Self::name(port_name)?,
            trunks: trunks.to_vec(),
        })
        .map(|_| ())
    }

    pub fn list_bridges() -> Result<Vec<String>, String> {
        Ok(Self::lines(&Self::query(OvsWhat::ListBridges {})?))
    }

    pub fn list_ports(bridge_name: &str) -> Result<Vec<String>, String> {
        Ok(Self::lines(&Self::query(OvsWhat::ListPorts {
            bridge: Self::name(bridge_name)?,
        })?))
    }

    fn lines(t: &str) -> Vec<String> {
        t.lines()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    }

    /// The newest OpenFlow version in a bridge's `protocols` value (the helper picks it itself now).
    #[allow(dead_code)]
    fn newest_protocol(value: &str) -> Option<String> {
        value
            .trim()
            .trim_matches(|c| c == '[' || c == ']')
            .split(',')
            .map(|p| p.trim().trim_matches('"'))
            .filter(|p| {
                p.starts_with("OpenFlow")
                    && p[8..].chars().all(|c| c.is_ascii_digit())
                    && p.len() > 8
            })
            .max_by_key(|p| p[8..].parse::<u32>().unwrap_or(0))
            .map(str::to_string)
    }

    pub fn add_flow(bridge_name: &str, flow: &OvsFlow) -> Result<(), String> {
        let mut matches = Vec::new();
        for (k, v) in &flow.matches {
            matches.push((
                OvsField::new(k).map_err(|e| e.to_string())?,
                OvsToken::new(v).map_err(|e| e.to_string())?,
            ));
        }
        let actions = flow
            .actions
            .iter()
            .map(|a| OvsToken::new(a).map_err(|e| e.to_string()))
            .collect::<Result<Vec<_>, _>>()?;
        Self::call(Op::OvsFlowAdd {
            bridge: Self::name(bridge_name)?,
            table: flow.table,
            priority: flow.priority,
            matches,
            actions,
        })
        .map(|_| ())
    }

    pub fn delete_flows(bridge_name: &str) -> Result<(), String> {
        Self::call(Op::OvsFlowsDelete {
            bridge: Self::name(bridge_name)?,
        })
        .map(|_| ())
    }

    pub fn show_flows(bridge_name: &str) -> Result<String, String> {
        Self::query(OvsWhat::DumpFlows {
            bridge: Self::name(bridge_name)?,
        })
    }

    pub fn get_bridge_info(bridge_name: &str) -> Result<BridgeInfo, String> {
        let info = Self::query(OvsWhat::BridgeInfo {
            bridge: Self::name(bridge_name)?,
        })?;
        let ports = Self::list_ports(bridge_name)?;
        Ok(BridgeInfo {
            name: bridge_name.to_string(),
            ports,
            info,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeInfo {
    pub name: String,
    pub ports: Vec<String>,
    pub info: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_vlan_validation() {
        assert!(OvsManager::set_port_vlan("br0", "port1", 0).is_err());
        assert!(OvsManager::set_port_vlan("br0", "port1", 4096).is_err());
    }

    #[test]
    fn newest_protocol_is_picked_from_the_bridge_value() {
        let n = OvsManager::newest_protocol;
        assert_eq!(n("[OpenFlow13]\n").as_deref(), Some("OpenFlow13"));
        assert_eq!(
            n("[OpenFlow10, OpenFlow15, OpenFlow13]").as_deref(),
            Some("OpenFlow15")
        );
        assert_eq!(n("[]\n"), None);
        assert_eq!(n(""), None);
    }

    #[test]
    fn documented_request_bodies_parse() {
        let p: OvsPort = serde_json::from_str(
            r#"{"name":"vxlan100","port_type":"vxlan","options":{"remote_ip":"192.168.1.100","key":"100"}}"#,
        )
        .unwrap();
        assert!(p.trunks.is_empty() && p.tag.is_none());
        let b: OvsBridge =
            serde_json::from_str(r#"{"name":"ovsbr0","datapath_type":"system"}"#).unwrap();
        assert!(b.protocols.is_empty());
    }

    #[test]
    fn test_datapath_type_serialization() {
        let dt = DatapathType::System;
        let json = serde_json::to_string(&dt).unwrap();
        assert_eq!(json, "\"system\"");
    }

    #[test]
    fn test_fail_mode_serialization() {
        let fm = FailMode::Standalone;
        let json = serde_json::to_string(&fm).unwrap();
        assert_eq!(json, "\"standalone\"");
    }
}
