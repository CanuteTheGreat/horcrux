//! HTTP route modules, one per work lane, each merged into the protected
//! router by a single line in app/mod.rs (the router, formerly main.rs).

pub mod access_log;
pub mod alert_rules;
pub mod attestation;
pub mod audit_view;
pub mod auth;
#[cfg(feature = "backup")]
pub mod backup;
pub mod ceph_admin;
pub mod ceph_install;
#[cfg(feature = "cluster")]
pub mod cluster_join;
pub mod config_merge;
pub mod container_runtimes;
#[cfg(feature = "cluster")]
pub mod ct_move;
pub mod dashboards;
pub mod declarative;
#[cfg(feature = "cluster")]
pub mod drain;
pub mod esxi;
pub mod firewall_objects;
pub mod gaming;
pub mod guest_state;
#[cfg(feature = "cluster")]
pub mod ha_fence_agent;
#[cfg(feature = "cluster")]
pub mod ha_loop;
#[cfg(feature = "kubernetes")]
pub mod helm;
pub mod host_net;
pub mod hx_cluster;
pub mod hx_console;
#[cfg(feature = "qemu")]
pub mod hx_console_ask;
#[cfg(feature = "cluster")]
pub mod idle_power;
pub mod import_cleanup;
#[cfg(any(feature = "lxd", feature = "incus"))]
pub mod incus_instances;
pub mod infra_map;
pub mod inventory;
#[cfg(feature = "kubernetes")]
pub mod k8s_config;
pub mod lane_m;
pub mod libvirt_import;
pub mod mdev;
pub mod metric_servers;
pub mod metrics;
pub mod mgmt_net;
pub mod migration_jobs;
pub mod migration_peer;
pub mod net_dhcp;
pub mod netvm;
pub mod node_disks;
pub mod node_memory;
pub mod node_shell;
pub mod node_summary;
pub mod notifications;
pub mod occlumency_domains;
pub mod occlumency_policy;
pub mod ovf;
pub mod passthrough;
#[allow(dead_code)]
pub(crate) mod probes;
pub mod prometheus_export;
pub mod protection;
pub mod proxmox_import;
pub mod remote_play;
pub mod resource_pools;
#[cfg(feature = "s3-gateway")]
pub mod s3_gateway;
#[cfg(feature = "san")]
pub mod san;
pub mod sdn_cni;
pub mod sdn_ovs;
pub mod sdn_zones;
pub mod security;
pub mod settings;
pub mod storage_content;
pub mod storage_volumes;
pub mod svcvm;
pub mod system_admin;
pub mod system_role;
pub mod system_role_migrate;
pub mod tasks;
pub mod tls;
pub mod ui_kit;
pub mod unavailable;
pub mod vm_devices;
pub mod vm_guest_exec;
pub mod vm_hw;
pub mod vm_import;
pub mod vm_isolation;
pub mod vm_migration;
pub mod web_listeners;

use crate::AppState;
use axum::Router;
use std::sync::Arc;

/// Access control + certificate routes that need a login (app/mod.rs wraps
/// them in the auth and RBAC middleware with every other protected route).
pub fn access_routes() -> Router<Arc<AppState>> {
    auth::protected_routes().merge(tls::routes())
}

#[cfg(feature = "qemu")]
pub mod domains;
#[cfg(feature = "qemu")]
pub mod sandbox;
