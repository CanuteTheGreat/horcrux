mod alerts;
pub mod audit;
pub mod auth;
pub mod backup;
pub mod ceph;
pub mod ceph_install;
mod clone_list;
mod console;
mod container_console;
pub mod container_create;
mod container_detail;
mod container_events;
mod container_firewall;
mod container_images;
mod container_list;
mod container_networks;
mod container_stacks;
mod container_volumes;
pub mod dashboard;
mod dhcp_networks;
mod domains;
mod firewall_objects;
mod gaming_wizard;
mod gpu;
pub mod ha;
mod host_bridges;
mod import;
mod infra_map;
mod iso_library;
pub mod kubernetes;
pub mod login;
pub mod lxc;
mod mgmt_link;
mod monitoring;
pub mod nas;
mod network;
mod power;
mod replication_list;
mod resource_pools;
mod resources;
pub mod sdn_zones;
pub mod security;
pub mod security_activity;
pub mod security_templates;
mod snapshot_list;
pub mod storage;
mod storage_content;
pub mod system;
pub mod vm_advanced;
mod vm_create;
mod vm_detail;
pub mod vm_devices;
mod vm_display;
mod vm_firewall;
mod vm_hardware;
pub mod vm_import_esxi;
pub mod vm_import_libvirt;
pub mod vm_import_ovf;
pub mod vm_import_proxmox;
pub mod vm_incus;
mod vm_list;
pub mod vm_passthrough;
mod vm_remote_play;

pub use alerts::Alerts;
pub use clone_list::CloneList;
pub use console::VmConsole;
pub use container_console::{ContainerExecPage, ContainerLogsPage, ContainerSystemConsolePage};
pub use container_create::ContainerCreate;
pub use container_detail::ContainerDetailPage;
pub use container_events::ContainerEventsPage;
pub use container_firewall::ContainerFirewallPage;
pub use container_images::ImagesPage;
pub use container_list::ContainerList;
pub use container_networks::ContainerNetworksPage;
pub use container_stacks::StacksPage;
pub use container_volumes::VolumesPage;
pub use dashboard::Dashboard;
pub use dhcp_networks::DhcpNetworksPage;
pub use domains::DomainsPage;
pub use firewall_objects::FirewallObjectsPage;
pub use gaming_wizard::GamingVmWizard;
pub use gpu::GpuManagement;
pub use host_bridges::HostBridgesPage;
pub use infra_map::InfraMapPage;
pub use iso_library::IsoLibraryPage;
pub use login::Login;
pub use lxc::{LxcContainerPage, LxcTemplatesPage};
pub use mgmt_link::MgmtLinkPage;
pub use monitoring::Monitoring;
pub use network::NetworkManagement;
pub use power::{blocker_summary, blocker_summary_of, human_size, saved_label, GuestPowerPage};
pub use replication_list::ReplicationList;
pub use resource_pools::ResourcePoolsPage;
pub use resources::ResourcesPage;
pub use snapshot_list::SnapshotList;
pub use storage::{DiskManagementPage, SanPage, SanWizard, SmartMonitoringPage, StorageManagement};
pub use storage_content::StorageContentPage;
pub use vm_create::VmCreate;
pub use vm_detail::VmDetailPage;
pub use vm_firewall::VmFirewallPage;
pub use vm_hardware::VmHardwarePage;
pub use vm_import_esxi::VmImportEsxiPage;
pub use vm_import_libvirt::{ImportCleanup, UnmanagedLibvirtBanner, VmImportLibvirtPage};

pub use import::ImportPage;
pub use vm_import_ovf::VmImportOvfPage;
pub use vm_import_proxmox::VmImportProxmoxPage;
pub use vm_incus::VmIncusPage;
pub use vm_list::VmList;
pub use vm_remote_play::VmRemotePlayPage;

// Re-export auth components
pub use auth::{
    ApiKeysPage, CertificatesPage, MfaPage, PermissionsPage, RealmsPage, RolesPage, SessionsPage,
    UserMenu, UsersPage,
};

// Re-export kubernetes components
pub use kubernetes::{
    ClusterDashboard, ConfigMapsPage, DeploymentsPage, HelmChartsPage, HelmReleasesPage,
    HelmRepositoriesPage, IngressesPage, KubernetesManagement, PodsPage, SecretsPage, ServicesPage,
};

// Re-export backup components
pub use backup::{
    BackupDashboard, BackupJobsPage, BackupVerifyPage, RetentionPoliciesPage, SnapshotManagerPage,
    TemplateManagerPage,
};

// Re-export HA components
pub use ha::{
    ClusterManagementPage, HaDashboard, HaFailoverPage, HaGroupsPage, MaintenancePage,
    MigrationCenterPage,
};

// Re-export monitoring components
pub use monitoring::{
    AlertCenterPage, DashboardsPage, MetricServersPage, MetricsExplorerPage, NotificationsPage,
    ObservabilityPage,
};

// Re-export system components

// Re-export dashboard components

// Re-export audit components
pub use audit::AuditLogPage;

// Re-export storage components

// Re-export NAS components
#[allow(unused_imports)]
pub use nas::{
    DirectoryPage, GroupsPage as NasGroupsPage, IscsiPage, NasDashboard, NasUsersPage, PoolsPage,
    S3Page, SchedulerPage as NasSchedulerPage, ServicesPage as NasServicesPage,
    SharesPage as NasSharesPage,
};
