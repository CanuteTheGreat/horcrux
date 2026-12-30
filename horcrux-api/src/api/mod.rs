//! HTTP route modules, one per work lane, each merged into the protected
//! router by a single line in app/mod.rs (the router, formerly main.rs).

// Handler modules compiled in their own crate (rustc peak memory per crate): same paths as before.
pub use horcrux_api_handlers::handlers::auth;
pub use horcrux_api_handlers::handlers::ceph_admin;
pub use horcrux_api_handlers::handlers::ceph_cmd;
pub use horcrux_api_handlers::handlers::ceph_install;
pub use horcrux_api_handlers::handlers::config_merge;
pub use horcrux_api_handlers::handlers::metric_servers;
pub use horcrux_api_handlers::handlers::net_dhcp;
pub use horcrux_api_handlers::handlers::node_memory;
pub use horcrux_api_handlers::handlers::occlumency_domains;
pub use horcrux_api_handlers::handlers::occlumency_policy;
pub use horcrux_api_handlers::handlers::sdn_zones;
pub use horcrux_api_handlers::handlers::system_admin;
pub use horcrux_api_handlers::handlers::tasks;
pub use horcrux_api_handlers::handlers::tls;
pub use horcrux_api_handlers::handlers::unavailable;

pub use horcrux_api_handlers::handlers::access_log;
pub use horcrux_api_handlers::handlers::host_net;
pub use horcrux_api_handlers::handlers::probes;
pub use horcrux_api_handlers::handlers::protection;
pub use horcrux_api_handlers::handlers::security;
pub use horcrux_api_handlers::handlers::storage_content;
pub use horcrux_api_handlers::handlers::storage_volumes;
pub use horcrux_api_handlers::handlers::vm_hw;
pub use horcrux_api_handlers::handlers::vm_import;

pub mod alert_rules;
pub mod attestation;
pub mod audit_view;
#[cfg(feature = "backup")]
pub mod backup;
#[cfg(feature = "cluster")]
pub mod cluster_join;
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
pub mod metrics;
pub mod mgmt_net;
pub mod migration_jobs;
pub mod migration_peer;
pub mod netvm;
pub mod node_disks;
pub mod node_shell;
pub mod node_summary;
pub mod notifications;
pub mod ovf;
pub mod passthrough;
#[allow(dead_code)]
pub mod prometheus_export;
pub mod proxmox_import;
pub mod remote_play;
pub mod resource_pools;
#[cfg(feature = "s3-gateway")]
pub mod s3_gateway;
#[cfg(feature = "san")]
pub mod san;
pub mod sdn_cni;
pub mod sdn_ovs;
pub mod settings;
pub mod svcvm;
pub mod system_role;
pub mod system_role_migrate;
pub mod ui_kit;
pub mod vm_devices;
pub mod vm_guest_exec;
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
