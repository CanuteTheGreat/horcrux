//! What an installed host holds today: guests, networks, storage, cluster. Pure data (serde, versioned), so the check
//! runs on a real host (gathered by [`crate::migrate::gather`]) and on synthetic inventories in tests.

use serde::{Deserialize, Serialize};

pub const SCHEMA: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GuestKind {
    Vm,
    Container,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestNic {
    /// Host bridge, or with `macvtap` the host interface the device sits on.
    pub bridge: String,
    #[serde(default)]
    pub macvtap: bool,
    #[serde(default)]
    pub mac: Option<String>,
    #[serde(default)]
    pub vlan: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestDisk {
    pub path: String,
    #[serde(default)]
    pub size_bytes: u64,
    /// Storage pool id; `None` = the node's VM directory.
    #[serde(default)]
    pub pool: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Guest {
    pub id: String,
    pub name: String,
    pub kind: GuestKind,
    /// qemu | lxd | incus | docker | podman
    pub runtime: String,
    #[serde(default)]
    pub running: bool,
    #[serde(default)]
    pub nics: Vec<GuestNic>,
    /// PCI passthrough addresses (`0000:01:00.0`).
    #[serde(default)]
    pub hostpci: Vec<String>,
    /// USB passthrough, `vendor:product`.
    #[serde(default)]
    pub usb: Vec<String>,
    #[serde(default)]
    pub disks: Vec<GuestDisk>,
    #[serde(default)]
    pub snapshots: u32,
    /// Published host ports (containers).
    #[serde(default)]
    pub host_ports: Vec<u16>,
    #[serde(default)]
    pub ha: bool,
    #[serde(default)]
    pub memory_mb: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bridge {
    pub name: String,
    /// Host interfaces enslaved to it (physical NICs).
    #[serde(default)]
    pub ports: Vec<String>,
    /// The host has an IP address on the bridge itself.
    #[serde(default)]
    pub host_ip: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pool {
    pub id: String,
    /// dir | zfs | lvm | nfs | cifs | ceph | rbd | iscsi | other
    pub kind: String,
    #[serde(default)]
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Cluster {
    pub nodes: u32,
    #[serde(default)]
    pub node_name: String,
    /// Online peer votes above half the configured total. Positive means safe to leave.
    #[serde(default)]
    pub quorum_margin: Option<i32>,
    /// Role of every other node (`server` / `occlumency`), when known.
    #[serde(default)]
    pub peer_roles: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Inventory {
    pub schema_version: u32,
    #[serde(default)]
    pub guests: Vec<Guest>,
    #[serde(default)]
    pub bridges: Vec<Bridge>,
    #[serde(default)]
    pub pools: Vec<Pool>,
    #[serde(default)]
    pub cluster: Option<Cluster>,
    #[serde(default)]
    pub backup_jobs: u32,
    #[serde(default)]
    pub snapshot_schedules: u32,
    #[serde(default)]
    pub firewall_rules: u32,
    #[serde(default)]
    pub users: u32,
    #[serde(default)]
    pub networks: u32,
    /// Size of the node database in bytes (copied before anything changes).
    #[serde(default)]
    pub db_bytes: u64,
}

impl Default for Inventory {
    fn default() -> Self {
        Inventory {
            schema_version: SCHEMA,
            guests: vec![],
            bridges: vec![],
            pools: vec![],
            cluster: None,
            backup_jobs: 0,
            snapshot_schedules: 0,
            firewall_rules: 0,
            users: 0,
            networks: 0,
            db_bytes: 0,
        }
    }
}

impl Inventory {
    pub fn vms(&self) -> impl Iterator<Item = &Guest> {
        self.guests.iter().filter(|g| g.kind == GuestKind::Vm)
    }
    pub fn disk_bytes(&self) -> u64 {
        self.guests
            .iter()
            .flat_map(|g| g.disks.iter())
            .map(|d| d.size_bytes)
            .sum()
    }
}
