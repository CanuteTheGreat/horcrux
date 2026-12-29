#![allow(unused_variables)]

use leptos::*;
use leptos_meta::*;
use leptos_router::*;

use features::{provide_features, Gated, IfFeature};
use pages::nas::{
    DirectoryPage as NasDirectoryPage, GroupsPage as NasGroupsPage, IscsiPage as NasIscsiPage,
    NasDashboard, NasUsersPage, PoolsPage as NasPoolsPage, ProtectionPage as NasProtectionPage,
    S3Page as NasS3Page, SchedulerPage as NasSchedulerPage, ServicesPage as NasServicesPage,
    SharesPage as NasSharesPage,
};

pub mod api;
mod components;
pub mod features;
pub mod pages;
pub(crate) mod poll;
pub mod titles;
pub mod ui2;
pub mod utils;
mod webauthn;
mod websocket;

use pages::{
    AlertCenterPage, Alerts, ApiKeysPage, BackupDashboard, BackupJobsPage, BackupVerifyPage,
    CertificatesPage, CloneList, ClusterDashboard, ClusterManagementPage, ConfigMapsPage,
    ContainerCreate, ContainerEventsPage, ContainerExecPage, ContainerList, ContainerLogsPage,
    ContainerNetworksPage, Dashboard, DashboardsPage, DeploymentsPage, DiskManagementPage,
    GamingVmWizard, GpuManagement, HaDashboard, HaFailoverPage, HaGroupsPage, HelmChartsPage,
    HelmReleasesPage, HelmRepositoriesPage, ImagesPage, IngressesPage, KubernetesManagement, Login,
    LxcContainerPage, LxcTemplatesPage, MaintenancePage, MetricServersPage, MetricsExplorerPage,
    MfaPage, MigrationCenterPage, Monitoring, NetworkManagement, NotificationsPage,
    ObservabilityPage, PermissionsPage, PodsPage, RealmsPage, ReplicationList,
    RetentionPoliciesPage, RolesPage, SecretsPage, ServicesPage, SessionsPage, SmartMonitoringPage,
    SnapshotList, SnapshotManagerPage, StacksPage, StorageManagement, TemplateManagerPage,
    UserMenu, UsersPage, VmConsole, VmCreate, VmImportEsxiPage, VmImportLibvirtPage,
    VmImportOvfPage, VmImportProxmoxPage, VmIncusPage, VmList, VolumesPage,
};

/// Pages mount only for a signed-in browser. Without this, a first visit rendered the dashboard,
/// which fired a dozen API calls that all answered 401 (console errors, wasted requests) before
/// UserMenu's session check moved the browser to /login. A browser without a stored token asks
/// the server once (a session cookie may still be valid) and goes to /login if that fails.
#[component]
fn SessionGate(children: ChildrenFn) -> impl IntoView {
    let location = use_location();
    let navigate = use_navigate();
    let (server_session, set_server_session) = create_signal(false);
    let allowed = create_memo(move |_| {
        location.pathname.get() == "/login"
            || api::get_auth_token().is_some()
            || server_session.get()
    });
    create_effect(move |_| {
        if allowed.get() {
            return;
        }
        let navigate = navigate.clone();
        spawn_local(async move {
            match api::get_me().await {
                Ok(_) => set_server_session.set(true),
                Err(_) => navigate(&crate::pages::login::login_href(), Default::default()),
            }
        });
    });
    view! { <Show when=move || allowed.get() fallback=|| ()>{children()}</Show> }
}

/// The classic dashboard. For a browser that switched v2 on, a classic page that links to `/` loads the v2 overview instead.
#[component]
fn ClassicOrV2Home() -> impl IntoView {
    if ui2::world::enabled() {
        if let Some(w) = web_sys::window() {
            let _ = w.location().reload();
        }
        return ().into_view();
    }
    view! { <Dashboard/> }.into_view()
}

#[component]
pub fn App() -> impl IntoView {
    provide_meta_context();
    // Which USE-flag features the server was built with: menu entries and
    // pages of the others are hidden (see features.rs).
    let features = provide_features();
    let _peers = features::provide_peers();

    // Per-page <title> ("VMs · Horcrux"); detail pages add the object's name via titles::set_subject.
    titles::provide_subject();

    // Phone layout: the nav is an off-canvas drawer opened by the hamburger, closed by a tap on a link,
    // a tap outside (backdrop) or Escape.
    let (nav_open, set_nav_open) = create_signal(false);
    let _esc = window_event_listener(ev::keydown, move |e| {
        if e.key() == "Escape" {
            set_nav_open.set(false);
        }
    });

    view! {
        <Meta name="description" content="Horcrux Virtualization Management Platform"/>

        <Router>
            <titles::PageTitle/>
            <div class="nav-backdrop" class:open=move || nav_open.get() on:click=move |_| set_nav_open.set(false)></div>
            <nav class="navbar" class:nav-open=move || nav_open.get() class:logged-out=move || use_location().pathname.get() == "/login" data-features-loaded=move || features.loaded().to_string()>
                <button class="menu-toggle" type="button" aria-label="Open menu"
                    aria-expanded=move || nav_open.get().to_string()
                    on:click=move |_| set_nav_open.update(|o| *o = !*o)>"☰"</button>
                <div class="navbar-brand">
                    <img class="brand-mark" src="/brand/mark.png" alt="" width="40" height="40"/>
                    <h1>"Horcrux"</h1>
                    <span class="tagline">"Security-first hypervisor and HCI OS"</span>
                </div>
                <div class="navbar-menu" on:click=move |ev| {
                    if event_target::<web_sys::Element>(&ev).closest("a").ok().flatten().is_some() {
                        set_nav_open.set(false);
                    }
                }>
                    <A href="/" class="navbar-item">"Dashboard"</A>
                    <div class="navbar-dropdown">
                        <span class="navbar-item dropdown-trigger">"Compute ▾"</span>
                        <div class="dropdown-content">
                            <A href="/vms" class="dropdown-item">"Virtual Machines"</A>
                            <A href="/containers" class="dropdown-item">"Containers"</A>
                            <IfFeature feature="docker|podman">
                                <A href="/containers/images" class="dropdown-item">"Images"</A>
                                <A href="/containers/volumes" class="dropdown-item">"Volumes"</A>
                                <A href="/containers/networks" class="dropdown-item">"Container Networks"</A>
                                <A href="/containers/stacks" class="dropdown-item">"Stacks (Compose)"</A>
                                <A href="/containers/events" class="dropdown-item">"Container Events"</A>
                            </IfFeature>
                            <IfFeature feature="kubernetes">
                                <A href="/kubernetes" class="dropdown-item">"Kubernetes"</A>
                            </IfFeature>
                        </div>
                    </div>
                    <div class="navbar-dropdown">
                        <span class="navbar-item dropdown-trigger">"Infrastructure ▾"</span>
                        <div class="dropdown-content">
                            <A href="/map" class="dropdown-item">"Infrastructure map"</A>
                            <A href="/resources" class="dropdown-item">"Resources (search, tags, tree)"</A>
                            <A href="/storage" class="dropdown-item">"Storage"</A>
                            <A href="/storage/disks" class="dropdown-item">"Disks"</A>
                            <A href="/storage/smart" class="dropdown-item">"SMART Health"</A>
                            <A href="/storage/san" class="dropdown-item">"SAN"</A>
                            <A href="/storage/ceph" class="dropdown-item">"Ceph"</A>
                            <A href="/storage/isos" class="dropdown-item">"ISO Library"</A>
                            <A href="/storage/content" class="dropdown-item">"Storage Content"</A>
                            <A href="/pools" class="dropdown-item">"Resource Pools"</A>
                            <A href="/network" class="dropdown-item">"Network"</A>
                            <A href="/network/bridges" class="dropdown-item">"Host Bridges"</A>
                            <A href="/network/management" class="dropdown-item">"Management Link"</A>
                            <A href="/network/dhcp" class="dropdown-item">"DHCP & DNS"</A>
                            <A href="/network/firewall-objects" class="dropdown-item">"Firewall Objects"</A>
                            <A href="/network/sdn" class="dropdown-item">"SDN (Zones, VNets, IPAM)"</A>
                            <A href="/system/power" class="dropdown-item">"Guest Power (Save State)"</A>
                            <A href="/system/health" class="dropdown-item">"Node Health"</A>
                            <A href="/system/config" class="dropdown-item">"Node Configuration"</A>
                            <A href="/system/console" class="dropdown-item">"Horcrux Console"</A>
                            <A href="/system/services" class="dropdown-item">"Node Services"</A>
                            <A href="/system/shell" class="dropdown-item">"Node Shell"</A>
                            <A href="/security" class="dropdown-item">"Security"</A>
                            <A href="/audit" class="dropdown-item">"Audit Log"</A>
                            <A href="/system/logs" class="dropdown-item">"System Log"</A>
                            <A href="/system/packages" class="dropdown-item">"Packages"</A>
                            <A href="/system/boot-environments" class="dropdown-item">"Boot Environments"</A>
                            <A href="/system/diagnostics" class="dropdown-item">"Diagnostics"</A>
                            <A href="/system/about" class="dropdown-item">"About & Licenses"</A>
                            <A href="/tasks" class="dropdown-item">"Tasks"</A>
                            <A href="/gpu" class="dropdown-item">"GPU / PCI Passthrough"</A>
                            <IfFeature feature="cluster">
                                <A href="/ha" class="dropdown-item">"High Availability"</A>
                                <A href="/ha/maintenance" class="dropdown-item">"Maintenance & Rebalance"</A>
                                <A href="/ha/migration" class="dropdown-item">"Migration Center"</A>
                            </IfFeature>
                        </div>
                    </div>
                    <IfFeature feature="nas">
                        <div class="navbar-dropdown" id="nav-nas">
                            <span class="navbar-item dropdown-trigger">"NAS ▾"</span>
                            <div class="dropdown-content">
                                <A href="/nas" class="dropdown-item">"NAS Overview"</A>
                                <A href="/nas/shares" class="dropdown-item">"Shares"</A>
                                <A href="/nas/users" class="dropdown-item">"Users"</A>
                                <A href="/nas/groups" class="dropdown-item">"Groups"</A>
                                <A href="/nas/pools" class="dropdown-item">"Pools"</A>
                                <A href="/nas/services" class="dropdown-item">"Services"</A>
                                <A href="/nas/protection" class="dropdown-item">"Snapshots & Replication"</A>
                                <A href="/nas/scheduler" class="dropdown-item">"Scheduler"</A>
                                <IfFeature feature="ldap|ldap-server|kerberos|ad">
                                    <A href="/nas/directory" class="dropdown-item">"Directory Services"</A>
                                </IfFeature>
                                <IfFeature feature="iscsi-target">
                                    <A href="/nas/iscsi" class="dropdown-item">"iSCSI Targets"</A>
                                </IfFeature>
                                <IfFeature feature="s3-gateway">
                                    <A href="/nas/s3" class="dropdown-item">"S3 Gateway"</A>
                                </IfFeature>
                            </div>
                        </div>
                    </IfFeature>
                    <div class="navbar-dropdown">
                        <span class="navbar-item dropdown-trigger">"Operations ▾"</span>
                        <div class="dropdown-content">
                            <IfFeature feature="backup">
                                <A href="/backup" class="dropdown-item">"Backup & Protection"</A>
                            </IfFeature>
                            <A href="/snapshots" class="dropdown-item">"Snapshots"</A>
                            <A href="/clones" class="dropdown-item">"Clones"</A>
                            <A href="/templates" class="dropdown-item">"VM Templates"</A>
                            <A href="/replication" class="dropdown-item">"Replication"</A>
                        </div>
                    </div>
                    <div class="navbar-dropdown">
                        <span class="navbar-item dropdown-trigger">"Monitoring ▾"</span>
                        <div class="dropdown-content">
                            <A href="/monitoring" class="dropdown-item">"Overview"</A>
                            <A href="/monitoring/alerts" class="dropdown-item">"Alert Center"</A>
                            <A href="/monitoring/notifications" class="dropdown-item">"Notifications"</A>
                            <A href="/monitoring/metric-servers" class="dropdown-item">"Metric Servers"</A>
                            <A href="/monitoring/dashboards" class="dropdown-item">"Dashboards"</A>
                            <A href="/monitoring/metrics" class="dropdown-item">"Metrics Explorer"</A>
                        </div>
                    </div>
                    <A href="/alerts" class="navbar-item">"System Alerts"</A>
                    <div class="navbar-dropdown">
                        <span class="navbar-item dropdown-trigger">"Administration ▾"</span>
                        <div class="dropdown-content">
                            <A href="/auth/users" class="dropdown-item">"Users"</A>
                            <A href="/auth/roles" class="dropdown-item">"Roles"</A>
                            <A href="/auth/permissions" class="dropdown-item">"Permissions & Groups"</A>
                            <A href="/auth/realms" class="dropdown-item">"Authentication Realms"</A>
                            <A href="/auth/mfa" class="dropdown-item">"Account Security (2FA)"</A>
                            <A href="/system/certificates" class="dropdown-item">"Certificates"</A>
                            <A href="/system/web" class="dropdown-item">"Web listeners"</A>
                            <A href="/system/role" class="dropdown-item">"Security role"</A>
                            <A href="/system/domain-policy" class="dropdown-item">"Domain policy"</A>
                            <A href="/system/domain-rules" class="dropdown-item">"Domain rules"</A>
                            <A href="/system/measured-boot" class="dropdown-item">"Measured boot"</A>
                            <A href="/system/devices" class="dropdown-item">"USB and sound"</A>
                            <A href="/domains" class="dropdown-item">"Domains"</A>
                            <A href="/auth/sessions" class="dropdown-item">"Active Sessions"</A>
                            <A href="/auth/api-keys" class="dropdown-item">"API Keys"</A>
                        </div>
                    </div>
                </div>
                <UserMenu/>
            </nav>

            // Logged out (/login): no navbar or footer, and the page is not boxed in the content column;
            // the login page is one full-bleed composition (style/main.css "Login page").
            <main class="container" class:login-main=move || use_location().pathname.get() == "/login">
                <SessionGate>
                <Routes>
                    <Route path="/" view=ClassicOrV2Home/>
                    <Route path="/vms" view=VmList/>
                    <Route path="/vms/create" view=VmCreate/>
                    <Route path="/vms/gaming/new" view=GamingVmWizard/>
                    <Route path="/vms/import" view=crate::pages::ImportPage/>
                    <Route path="/vms/import-ovf" view=VmImportOvfPage/>
                    <Route path="/vms/import-libvirt" view=VmImportLibvirtPage/>
                    <Route path="/vms/incus" view=VmIncusPage/>
                    <Route path="/vms/import-esxi" view=VmImportEsxiPage/>
                    <Route path="/vms/import-proxmox" view=VmImportProxmoxPage/>
                    <Route path="/vms/:id" view=crate::pages::VmDetailPage/>
                    <Route path="/resources" view=crate::pages::ResourcesPage/>
                    <Route path="/map" view=crate::pages::InfraMapPage/>
                    <Route path="/vms/:id/console" view=VmConsole/>
                    <Route path="/vms/:id/hardware" view=crate::pages::VmHardwarePage/>
                    <Route path="/vms/:id/remote-play" view=crate::pages::VmRemotePlayPage/>
                    <Route path="/vms/:id/firewall" view=crate::pages::VmFirewallPage/>
                    <Route path="/storage/isos" view=crate::pages::IsoLibraryPage/>
                    <Route path="/storage/content" view=crate::pages::StorageContentPage/>
                    <Route path="/pools" view=crate::pages::ResourcePoolsPage/>
                    <Route path="/domains" view=crate::pages::DomainsPage/>
                    <Route path="/network/firewall-objects" view=crate::pages::FirewallObjectsPage/>
                    <Route path="/network/bridges" view=crate::pages::HostBridgesPage/>
                    <Route path="/network/management" view=crate::pages::MgmtLinkPage/>
                    <Route path="/network/dhcp" view=crate::pages::DhcpNetworksPage/>
                    <Route path="/network/sdn" view=crate::pages::sdn_zones::SdnZonesPage/>
                    <Route path="/system/power" view=crate::pages::GuestPowerPage/>
                    <Route path="/system/health" view=crate::pages::system::health::SystemHealthPage/>
                    <Route path="/system/config" view=crate::pages::system::configuration::SystemConfigurationPage/>
                    <Route path="/system/console" view=crate::pages::system::console_settings::ConsoleSettingsPage/>
                    <Route path="/system/services" view=crate::pages::system::services::ServicesPage/>
                    <Route path="/system/shell" view=crate::pages::system::shell::NodeShellPage/>
                    <Route path="/security" view=crate::pages::security::SecurityOverviewPage/>
                    <Route path="/security/vulnerabilities" view=crate::pages::security::SecurityVulnsPage/>
                    <Route path="/security/vulnerabilities/:id" view=crate::pages::security::SecurityScanPage/>
                    <Route path="/security/hardening" view=crate::pages::security::SecurityHardeningPage/>
                    <Route path="/security/runtime" view=crate::pages::security::SecurityRuntimePage/>
                    <Route path="/security/activity" view=crate::pages::security_activity::SecurityActivityPage/>
                    <Route path="/security/templates" view=crate::pages::security_templates::SecurityTemplatesPage/>
                    <Route path="/security/secrets" view=crate::pages::security::SecuritySecretsPage/>
                    <Route path="/security/events" view=crate::pages::security::SecurityEventsPage/>
                    <Route path="/security/settings" view=crate::pages::security::SecuritySettingsPage/>
                    <Route path="/audit" view=crate::pages::AuditLogPage/>
                    <Route path="/system/logs" view=crate::pages::system::logs::SystemLogsPage/>
                    <Route path="/system/packages" view=crate::pages::system::package_manager::PackageManagerPage/>
                    <Route path="/system/boot-environments" view=crate::pages::system::boot_environments::BootEnvironmentsPage/>
                    <Route path="/system/diagnostics" view=crate::pages::system::diagnostics::DiagnosticsPage/>
                    <Route path="/system/about" view=crate::pages::system::about::AboutPage/>
                    <Route path="/system/licenses" view=crate::pages::system::about::LicensesPage/>
                    <Route path="/tasks" view=crate::pages::system::tasks::TasksPage/>
                    <Route path="/containers" view=ContainerList/>
                    <Route path="/containers/create" view=ContainerCreate/>
                    <Route path="/containers/images" view=|| view! { <Gated feature="docker|podman"><ImagesPage/></Gated> }/>
                    <Route path="/containers/volumes" view=|| view! { <Gated feature="docker|podman"><VolumesPage/></Gated> }/>
                    <Route path="/containers/networks" view=|| view! { <Gated feature="docker|podman"><ContainerNetworksPage/></Gated> }/>
                    <Route path="/containers/stacks" view=|| view! { <Gated feature="docker|podman"><StacksPage/></Gated> }/>
                    <Route path="/containers/events" view=|| view! { <Gated feature="docker|podman"><ContainerEventsPage/></Gated> }/>
                    <Route path="/containers/:id" view=|| view! { <Gated feature="docker|podman|lxc|lxd|incus"><crate::pages::ContainerDetailPage/></Gated> }/>
                    <Route path="/containers/:id/logs" view=|| view! { <Gated feature="docker|podman|lxc|lxd|incus"><ContainerLogsPage/></Gated> }/>
                    <Route path="/containers/:id/firewall" view=|| view! { <Gated feature="docker|podman|lxc|lxd|incus"><crate::pages::ContainerFirewallPage/></Gated> }/>
                    <Route path="/containers/:id/exec" view=|| view! { <Gated feature="docker|podman|lxc|lxd|incus"><ContainerExecPage/></Gated> }/>
                    <Route path="/containers/:id/console" view=|| view! { <Gated feature="lxc|lxd|incus"><crate::pages::ContainerSystemConsolePage/></Gated> }/>
                    <Route path="/containers/lxc/templates" view=|| view! { <Gated feature="lxc"><LxcTemplatesPage/></Gated> }/>
                    <Route path="/containers/:id/lxc" view=|| view! { <Gated feature="lxc"><LxcContainerPage/></Gated> }/>
                    <Route path="/kubernetes" view=|| view! { <Gated feature="kubernetes"><KubernetesManagement/></Gated> }/>
                    <Route path="/kubernetes/:cluster_id/dashboard" view=|| view! { <Gated feature="kubernetes"><ClusterDashboard/></Gated> }/>
                    <Route path="/kubernetes/:cluster_id/pods" view=|| view! { <Gated feature="kubernetes"><PodsPage/></Gated> }/>
                    <Route path="/kubernetes/:cluster_id/deployments" view=|| view! { <Gated feature="kubernetes"><DeploymentsPage/></Gated> }/>
                    <Route path="/kubernetes/:cluster_id/services" view=|| view! { <Gated feature="kubernetes"><ServicesPage/></Gated> }/>
                    <Route path="/kubernetes/:cluster_id/ingresses" view=|| view! { <Gated feature="kubernetes"><IngressesPage/></Gated> }/>
                    <Route path="/kubernetes/:cluster_id/:namespace/pods" view=|| view! { <Gated feature="kubernetes"><PodsPage/></Gated> }/>
                    <Route path="/kubernetes/:cluster_id/:namespace/deployments" view=|| view! { <Gated feature="kubernetes"><DeploymentsPage/></Gated> }/>
                    <Route path="/kubernetes/:cluster_id/:namespace/services" view=|| view! { <Gated feature="kubernetes"><ServicesPage/></Gated> }/>
                    <Route path="/kubernetes/:cluster_id/:namespace/ingresses" view=|| view! { <Gated feature="kubernetes"><IngressesPage/></Gated> }/>
                    <Route path="/kubernetes/:cluster_id/helm/repositories" view=|| view! { <Gated feature="kubernetes"><HelmRepositoriesPage/></Gated> }/>
                    <Route path="/kubernetes/:cluster_id/helm/charts" view=|| view! { <Gated feature="kubernetes"><HelmChartsPage/></Gated> }/>
                    <Route path="/kubernetes/:cluster_id/helm/releases" view=|| view! { <Gated feature="kubernetes"><HelmReleasesPage/></Gated> }/>
                    <Route path="/kubernetes/:cluster_id/config/configmaps" view=|| view! { <Gated feature="kubernetes"><ConfigMapsPage/></Gated> }/>
                    <Route path="/kubernetes/:cluster_id/config/secrets" view=|| view! { <Gated feature="kubernetes"><SecretsPage/></Gated> }/>
                    <Route path="/kubernetes/:cluster_id/:namespace/configmaps" view=|| view! { <Gated feature="kubernetes"><ConfigMapsPage/></Gated> }/>
                    <Route path="/kubernetes/:cluster_id/:namespace/secrets" view=|| view! { <Gated feature="kubernetes"><SecretsPage/></Gated> }/>
                    <Route path="/storage" view=StorageManagement/>
                    <Route path="/storage/disks" view=DiskManagementPage/>
                    <Route path="/storage/smart" view=SmartMonitoringPage/>
                    <Route path="/storage/san" view=crate::pages::SanPage/>
                    <Route path="/storage/san/new" view=crate::pages::SanWizard/>
                    <Route path="/storage/ceph" view=crate::pages::ceph::CephPage/>
                    <Route path="/network" view=NetworkManagement/>
                    <Route path="/gpu" view=GpuManagement/>
                    <Route path="/snapshots" view=SnapshotList/>
                    <Route path="/clones" view=CloneList/>
                    <Route path="/replication" view=ReplicationList/>
                    <Route path="/monitoring" view=Monitoring/>
                    <Route path="/alerts" view=Alerts/>
                    <Route path="/login" view=Login/>
                    <Route path="/auth/users" view=UsersPage/>
                    <Route path="/auth/roles" view=RolesPage/>
                    <Route path="/auth/sessions" view=SessionsPage/>
                    <Route path="/auth/api-keys" view=ApiKeysPage/>
                    <Route path="/auth/mfa" view=MfaPage/>
                    <Route path="/auth/permissions" view=PermissionsPage/>
                    <Route path="/auth/realms" view=RealmsPage/>
                    <Route path="/system/certificates" view=CertificatesPage/>
                    <Route path="/system/web" view=crate::pages::system::web_listeners::WebListenersPage/>
                    <Route path="/system/role" view=crate::pages::system::role::RolePage/>
                    <Route path="/system/role/migrate" view=crate::pages::system::role_migrate::RoleMigratePage/>
                    <Route path="/system/domain-policy" view=crate::pages::system::occ_policy::DomainPolicyPage/>
                    <Route path="/system/domain-rules" view=crate::pages::system::occ_rules::DomainRulesPage/>
                    <Route path="/system/measured-boot" view=crate::pages::system::occ_attestation::MeasuredBootPage/>
                    <Route path="/system/devices" view=crate::pages::system::occlumency_devices::DevicesPage/>
                    <Route path="/backup" view=|| view! { <Gated feature="backup"><BackupDashboard/></Gated> }/>
                    <Route path="/backup/jobs" view=|| view! { <Gated feature="backup"><BackupJobsPage/></Gated> }/>
                    <Route path="/backup/retention" view=|| view! { <Gated feature="backup"><RetentionPoliciesPage/></Gated> }/>
                    <Route path="/backup/verify" view=|| view! { <Gated feature="backup"><BackupVerifyPage/></Gated> }/>
                    <Route path="/backup/snapshots" view=SnapshotManagerPage/>
                    <Route path="/templates" view=TemplateManagerPage/>
                    <Route path="/ha" view=|| view! { <Gated feature="cluster"><HaDashboard/></Gated> }/>
                    <Route path="/ha/cluster" view=|| view! { <Gated feature="cluster"><ClusterManagementPage/></Gated> }/>
                    <Route path="/ha/failover" view=|| view! { <Gated feature="cluster"><HaFailoverPage/></Gated> }/>
                    <Route path="/ha/maintenance" view=|| view! { <Gated feature="cluster"><MaintenancePage/></Gated> }/>
                    <Route path="/ha/groups" view=|| view! { <Gated feature="cluster"><HaGroupsPage/></Gated> }/>
                    <Route path="/ha/migration" view=|| view! { <Gated feature="cluster"><MigrationCenterPage/></Gated> }/>
                    <Route path="/monitoring/alerts" view=AlertCenterPage/>
                    <Route path="/monitoring/notifications" view=NotificationsPage/>
                    <Route path="/monitoring/metric-servers" view=MetricServersPage/>
                    <Route path="/monitoring/dashboards" view=DashboardsPage/>
                    <Route path="/monitoring/metrics" view=MetricsExplorerPage/>
                    <Route path="/monitoring/observability" view=ObservabilityPage/>
                    // NAS (USE=nas and its protocol/service flags)
                    <Route path="/nas" view=|| view! { <Gated feature="nas"><NasDashboard/></Gated> }/>
                    <Route path="/nas/shares" view=|| view! { <Gated feature="nas"><NasSharesPage/></Gated> }/>
                    <Route path="/nas/users" view=|| view! { <Gated feature="nas"><NasUsersPage/></Gated> }/>
                    <Route path="/nas/groups" view=|| view! { <Gated feature="nas"><NasGroupsPage/></Gated> }/>
                    <Route path="/nas/pools" view=|| view! { <Gated feature="nas"><NasPoolsPage/></Gated> }/>
                    <Route path="/nas/services" view=|| view! { <Gated feature="nas"><NasServicesPage/></Gated> }/>
                    <Route path="/nas/protection" view=|| view! { <Gated feature="nas"><NasProtectionPage/></Gated> }/>
                    <Route path="/nas/scheduler" view=|| view! { <Gated feature="nas"><NasSchedulerPage/></Gated> }/>
                    <Route path="/nas/directory" view=|| view! { <Gated feature="ldap|ldap-server|kerberos|ad"><NasDirectoryPage/></Gated> }/>
                    <Route path="/nas/iscsi" view=|| view! { <Gated feature="iscsi-target"><NasIscsiPage/></Gated> }/>
                    <Route path="/nas/s3" view=|| view! { <Gated feature="s3-gateway"><NasS3Page/></Gated> }/>
                    // Anything else: say so and offer a way on (it used to be a blank page).
                    <Route path="/*any" view=crate::components::not_found::NotFound/>
                </Routes>
                </SessionGate>
            </main>

            <footer class="footer" class:logged-out=move || use_location().pathname.get() == "/login">
                <p>"Horcrux" <crate::components::product_version::ProductVersion/></p>
            </footer>
        </Router>
    }
}
