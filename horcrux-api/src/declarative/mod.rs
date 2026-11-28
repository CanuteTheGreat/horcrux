//! Declarative cluster configuration: a spec file describes the desired
//! state, `plan` diffs it against the live node, `apply` makes it so and
//! `export` dumps the live state as a spec. See
//! `docs/design/declarative-config.md`.
//!
//! This file is pure (no I/O, no init system, no kernel): spec types,
//! validation, diff and export. `exec.rs` talks to the managers; the same
//! code therefore behaves identically on OpenRC and systemd nodes.
pub mod exec;

use crate::api::sdn_zones::{
    parse_cidr, subnet_id, validate_subnet, validate_vnet, validate_zone, Subnet, VNet, Zone,
};
use horcrux_common::{
    VmArchitecture, VmConfig, VmDisk, VmDisplay, VmHardware, VmHypervisor, VmNic, VmStatus,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const SPEC_VERSION: u32 = 1;

/// The change name of the node-wide guest power defaults (a VM can never be
/// called this: the parentheses are not valid in VM names).
pub const NODE_POWER: &str = "(node defaults)";

fn one() -> u32 {
    SPEC_VERSION
}
fn yes() -> bool {
    true
}
fn default_cpus() -> u32 {
    1
}
fn default_bus() -> String {
    "virtio".into()
}

/// The desired state. A section that is absent is *unmanaged* (never
/// pruned); a present, empty one means "there should be none".
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Spec {
    #[serde(default = "one")]
    pub version: u32,
    /// Delete live resources of managed sections that the spec lacks
    /// (the request can override it).
    #[serde(default)]
    pub prune: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_pools: Option<Vec<PoolSpec>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub networks: Option<NetworksSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vms: Option<Vec<VmSpec>>,
    /// Horcrux Console node settings (`[console]`, design
    /// docs/design/horcrux-console.md section 9). Absent = unmanaged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub console: Option<horcrux_common::console::ConsoleSettings>,
    /// Remote Play node settings (ports, Wake-on-LAN, discovery relay;
    /// docs/design/gaming-vm.md section 16). Absent = unmanaged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_play: Option<horcrux_common::remote_play::RemotePlaySettings>,
    /// Security settings (vulnerability scanning, hardening baseline;
    /// docs/design/security-suite.md). Absent = unmanaged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security: Option<horcrux_common::security::SecuritySettings>,
    /// System log viewer limits and live-mode bounds (docs/SYSTEM-LOGS.md).
    /// Absent = unmanaged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logs: Option<horcrux_common::system_logs::LogSettings>,
    /// Guest provisioning secrets: the NAMES of the secrets (never their
    /// values, which are write-only) and what each VM is provisioned with
    /// (cloud-init with `secret:<name>` references). Absent = unmanaged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guest_secrets: Option<GuestSecretsSpec>,
    /// What happens to guests when the host goes down and restarts: node
    /// defaults plus per-VM overrides (the stop action `host_shutdown_action`
    /// defaults to saving state to encrypted storage).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guest_power: Option<GuestPowerSpec>,
    /// SAN storage (cluster-wide: iSCSI targets, multipath settings,
    /// shared VGs; docs/SAN.md). Needs USE=san. Absent = unmanaged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub san: Option<horcrux_storage::san::SanSpec>,
    /// Scheduled backup jobs (the same schema as `/api/backup-jobs`; the
    /// server-owned run history is ignored). Matched by `id`. Needs
    /// USE=backup. Absent = unmanaged.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "ser_backup_jobs"
    )]
    pub backup_jobs: Option<Vec<BackupJobSpec>>,
    /// Node platform choices (`kernel_line`: default | newest). Absent = unmanaged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<SystemSpec>,
    /// The Ceph release this node runs (`release`: a major version or a
    /// release name). Apply installs or upgrades the packages; creating or
    /// joining a cluster stays an explicit action (Storage > Ceph, `POST
    /// /api/ceph/install`). Absent = unmanaged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ceph: Option<CephSpec>,
    /// Where the web UI / API listens (HTTPS port, HTTP redirect port, extra
    /// HTTPS ports; docs/WEB-LISTENERS.md). Absent = unmanaged. Takes effect
    /// at the next `horcrux-api` restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web: Option<crate::web_settings::WebSettings>,
    /// Cluster-wide settings (`cluster.maintenance.return_policy`). Absent =
    /// unmanaged; needs a server built with USE=cluster.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cluster: Option<ClusterSpec>,
    /// Per-member settings keyed by node name (`nodes.<name>.maintenance`).
    /// Absent = unmanaged; a node not listed is left alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nodes: Option<BTreeMap<String, NodeSpec>>,
    /// The node's management link (NICs, bond, VLAN, address mode) as the
    /// installer recorded it. A change is written for the node's init system
    /// and takes effect at the next boot (it can cut the node off, so apply
    /// never switches it live). Absent = unmanaged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub management_network: Option<crate::api::mgmt_net::MgmtRecord>,
    /// Notification routing matchers (see docs/NOTIFICATIONS.md). Targets
    /// are channel NAMES. Absent = unmanaged; present = exactly these
    /// matchers when pruning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notification_matchers: Option<Vec<horcrux_common::notify::Matcher>>,
    /// Sections reserved for later phases: rejected with a clear message.
    #[serde(flatten, skip_serializing)]
    pub extra: BTreeMap<String, serde_yaml::Value>,
}

/// A backup job in a spec: exactly the API's job object, so a field added
/// to the API (selection, retention, ...) is accepted here at once. Without
/// USE=backup the section is carried as raw values and refused at plan time.
#[cfg(feature = "backup")]
pub type BackupJobSpec = crate::backup::BackupJob;
#[cfg(not(feature = "backup"))]
pub type BackupJobSpec = serde_json::Value;

/// Fields the server owns (run history) are not part of a spec.
const BACKUP_JOB_SERVER_FIELDS: [&str; 4] = ["last_run", "last_status", "last_error", "next_run"];

/// A job as comparable JSON: no server-owned fields, no nulls.
pub fn backup_job_value(j: &BackupJobSpec) -> serde_json::Value {
    fn strip(v: &mut serde_json::Value) {
        if let serde_json::Value::Object(m) = v {
            m.retain(|_, x| !x.is_null());
            m.values_mut().for_each(strip);
        }
    }
    let mut v = serde_json::to_value(j).unwrap_or_default();
    if let Some(m) = v.as_object_mut() {
        for k in BACKUP_JOB_SERVER_FIELDS {
            m.remove(k);
        }
    }
    strip(&mut v);
    v
}

pub fn backup_job_id(j: &BackupJobSpec) -> String {
    backup_job_value(j)["id"].as_str().unwrap_or("").to_string()
}

fn ser_backup_jobs<S: serde::Serializer>(
    v: &Option<Vec<BackupJobSpec>>,
    s: S,
) -> Result<S::Ok, S::Error> {
    let jobs: Vec<serde_json::Value> = v.iter().flatten().map(backup_job_value).collect();
    serde::Serialize::serialize(&jobs, s)
}

/// Node platform choices.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SystemSpec {
    /// `default` (the stable kernel) or `newest` (opt-in; capped by the ZFS
    /// module). Absent = unmanaged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kernel_line: Option<crate::api::system_admin::kernel_line::KernelLine>,
}

/// The Ceph release of this node.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CephSpec {
    /// `21`, `umbrella`, `tentacle`, ...
    pub release: String,
}

/// `guest_secrets:` section (docs/design/security-suite.md).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct GuestSecretsSpec {
    /// Declared secrets (metadata only). A secret that does not exist yet
    /// must get its value through the API/UI: a spec never carries one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secrets: Option<Vec<GuestSecretDecl>>,
    /// Provisioning by VM name; references only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provisioning: Option<BTreeMap<String, horcrux_common::guest_secrets::GuestProvisioning>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GuestSecretDecl {
    pub name: String,
    #[serde(default)]
    pub kind: horcrux_common::guest_secrets::SecretKind,
    #[serde(default)]
    pub description: String,
}

/// Host shutdown / boot behaviour of guests (see docs/SAVE_STATE.md). Every
/// field of `node` is optional (the documented default applies); `vms` are
/// overrides keyed by VM name, with the same fields as the API's power policy.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct GuestPowerSpec {
    #[serde(default)]
    pub node: crate::api::guest_state::NodePolicy,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub vms: BTreeMap<String, crate::api::guest_state::GuestOverride>,
}

/// `cluster:` - settings every member shares.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ClusterSpec {
    #[serde(default)]
    pub maintenance: ClusterMaintenanceSpec,
}

/// `cluster.maintenance`: what leaving maintenance does by default.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ClusterMaintenanceSpec {
    /// `origin` (default): the guests a drain moved away go back to their
    /// node; `rebalance`: the rebalancer evens out the cluster; `none`.
    pub return_policy: ReturnPolicy,
}

/// `nodes.<name>:` - one member.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct NodeSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maintenance: Option<NodeMaintenanceSpec>,
}

/// `nodes.<name>.maintenance`: entering drains the node (every HA guest and
/// every running guest moves to other members; the apply fails if a guest
/// cannot move), leaving applies `return_policy` (default: the cluster's).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct NodeMaintenanceSpec {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub return_policy: Option<ReturnPolicy>,
}

pub use horcrux_cluster::cluster::drain::ReturnPolicy;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct NetworksSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zones: Option<Vec<Zone>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vnets: Option<Vec<VNet>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subnets: Option<Vec<Subnet>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PoolSpec {
    pub name: String,
    #[serde(rename = "type", alias = "storage_type")]
    pub storage_type: String,
    pub path: String,
    #[serde(default = "yes")]
    pub enabled: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Power {
    Running,
    Stopped,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DiskSpec {
    pub size_gb: u64,
    #[serde(default = "default_bus")]
    pub bus: String,
    #[serde(default)]
    pub cache: String,
    /// Storage pool NAME (resolved to the pool id at apply time).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub discard: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ssd: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub iothread: bool,
    /// I/O limits (bytes/s, operations/s).
    #[serde(default, skip_serializing_if = "horcrux_common::DiskThrottle::is_none")]
    pub throttle: horcrux_common::DiskThrottle,
    /// Guest PCI slot of a virtio/scsi disk with a Proxmox `pci_layout`
    /// (`hardware.pci_layout`); unset = the layout's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pci_slot: Option<u8>,
    /// Proxmox PCI bridge `pci.N` of `pci_slot`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pci_bus: Option<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VmSpec {
    /// Identity in the spec (VMs are matched by name).
    pub name: String,
    /// VM id; defaults to the name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default = "default_hv")]
    pub hypervisor: VmHypervisor,
    /// MB; 0/absent with `template` = the template's.
    #[serde(default)]
    pub memory: u64,
    /// Absent = 1 (or the template's with `template`).
    #[serde(default)]
    pub cpus: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub architecture: Option<VmArchitecture>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disks: Vec<DiskSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<VmDisplay>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hardware: Option<VmHardware>,
    /// LXD/Incus VMs: the instance image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// Create the VM from a pentest template of the library (`kali`,
    /// `parrot`, `pentoo`, ...): memory/cpus default to the template's (0 or
    /// absent), the disk is the template's image. The image must be
    /// downloaded (`security.pentest.prefetch`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    /// With `template`: `isolated` (lab bridge, the default) or `lan`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<String>,
    /// Desired power state; absent = leave it alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub power: Option<Power>,
}

fn default_hv() -> VmHypervisor {
    VmHypervisor::Qemu
}

impl VmSpec {
    pub fn vm_id(&self) -> String {
        self.id.clone().unwrap_or_else(|| self.name.clone())
    }
}

// ---------------------------------------------------------------- parsing

/// Parse YAML (or JSON, which is YAML) and validate the spec on its own.
pub fn parse(text: &str) -> Result<Spec, String> {
    let mut spec: Spec = serde_yaml::from_str(text).map_err(|e| format!("spec: {e}"))?;
    normalize(&mut spec)?;
    validate(&spec)?;
    Ok(spec)
}

/// Derived fields: a subnet's id comes from its VNet and CIDR.
fn normalize(spec: &mut Spec) -> Result<(), String> {
    if let Some(n) = spec.networks.as_mut() {
        for s in n.subnets.iter_mut().flatten() {
            let (net, p) = parse_cidr(&s.cidr).map_err(|e| format!("subnet {}: {e}", s.cidr))?;
            s.id = subnet_id(&s.vnet, net, p);
            s.gateway = s.gateway.take().filter(|g| !g.is_empty());
        }
    }
    // A VM from a pentest template takes the template's size unless the
    // spec says otherwise.
    for v in spec.vms.iter_mut().flatten() {
        if let Some(t) = v.template.as_deref() {
            let e = crate::api::security::pentest::find_template(t)
                .ok_or_else(|| format!("vm {}: unknown pentest template {t:?}", v.name))?;
            if v.memory == 0 {
                v.memory = e.hardware.memory_mb;
            }
            if v.cpus == 0 {
                v.cpus = e.hardware.cpus;
            }
        } else {
            if v.network.is_some() {
                return Err(format!("vm {}: network is only used with template", v.name));
            }
            if v.cpus == 0 {
                v.cpus = default_cpus();
            }
        }
    }
    Ok(())
}

fn dup<'a>(kind: &str, names: impl Iterator<Item = &'a str>) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    for n in names {
        if !seen.insert(n) {
            return Err(format!("{kind} {n:?} is listed twice"));
        }
    }
    Ok(())
}

/// Checks that need nothing but the spec itself.
pub fn validate(spec: &Spec) -> Result<(), String> {
    if spec.version != SPEC_VERSION {
        return Err(format!(
            "spec version {} is not supported (this server reads version {SPEC_VERSION})",
            spec.version
        ));
    }
    if let Some(k) = spec.extra.keys().next() {
        return Err(format!(
            "section {k:?} is not supported yet (managed: storage_pools, networks, vms, console, remote_play, guest_power, security, san, backup_jobs, cluster, nodes, guest_secrets)"
        ));
    }
    if let Some(gs) = &spec.guest_secrets {
        if let Some(d) = &gs.secrets {
            dup("guest secret", d.iter().map(|x| x.name.as_str()))?;
            for x in d {
                horcrux_common::guest_secrets::valid_name(&x.name)
                    .map_err(|e| format!("guest_secrets.secrets: {e}"))?;
            }
        }
        for (vm, p) in gs.provisioning.iter().flatten() {
            p.validate()
                .map_err(|e| format!("guest_secrets.provisioning.{vm}: {e}"))?;
        }
    }
    if let Some(gp) = &spec.guest_power {
        gp.node
            .validate()
            .map_err(|e| format!("guest_power.node: {e}"))?;
        for (name, o) in &gp.vms {
            o.validate()
                .map_err(|e| format!("guest_power.vms.{name}: {e}"))?;
        }
    }
    if let Some(jobs) = &spec.backup_jobs {
        let ids: Vec<String> = jobs.iter().map(backup_job_id).collect();
        dup("backup job", ids.iter().map(|s| s.as_str()))?;
        for j in jobs {
            let id = backup_job_id(j);
            if id.trim().is_empty() {
                return Err("backup_jobs: every job needs an id (jobs are matched by id)".into());
            }
            let v = backup_job_value(j);
            if v["schedule"].as_str().unwrap_or("").trim().is_empty() {
                return Err(format!("backup job {id}: schedule is required"));
            }
        }
    }
    if let Some(pools) = &spec.storage_pools {
        dup("storage pool", pools.iter().map(|p| p.name.as_str()))?;
        for p in pools {
            if p.name.trim().is_empty() || p.path.trim().is_empty() {
                return Err("storage pool: name and path are required".into());
            }
            pool_type(&p.storage_type)?;
        }
    }
    if let Some(n) = &spec.networks {
        let zones = n.zones.as_deref().unwrap_or(&[]);
        dup("zone", zones.iter().map(|z| z.id.as_str()))?;
        for z in zones {
            validate_zone(z).map_err(|e| format!("zone {}: {e}", z.id))?;
        }
        let vnets = n.vnets.as_deref().unwrap_or(&[]);
        dup("vnet", vnets.iter().map(|v| v.id.as_str()))?;
        for v in vnets {
            // The zone may be live rather than in the spec: type-specific
            // checks run in `plan` once both are known.
            if !crate::api::sdn_zones::valid_vnet_id(&v.id) {
                return Err(format!(
                    "vnet {}: 1-8 chars, lower-case letters and digits, starting with a letter",
                    v.id
                ));
            }
        }
        let subs = n.subnets.as_deref().unwrap_or(&[]);
        dup("subnet", subs.iter().map(|s| s.id.as_str()))?;
        for s in subs {
            validate_subnet(s, &[]).map_err(|e| format!("subnet {}: {e}", s.cidr))?;
        }
        for (i, a) in subs.iter().enumerate() {
            if let Some(b) = subs[i + 1..]
                .iter()
                .find(|b| crate::api::sdn_zones::subnets_overlap(&a.cidr, &b.cidr))
            {
                return Err(format!("subnets {} and {} overlap", a.cidr, b.cidr));
            }
        }
    }
    if let Some(vms) = &spec.vms {
        dup("vm", vms.iter().map(|v| v.name.as_str()))?;
        dup(
            "vm id",
            vms.iter()
                .map(|v| v.vm_id())
                .collect::<Vec<_>>()
                .iter()
                .map(|s| s.as_str()),
        )?;
        for v in vms {
            horcrux_core::validation::validate_vm_id(&v.vm_id())
                .map_err(|e| format!("vm {}: {e:?}", v.name))?;
            if v.memory == 0 || v.cpus == 0 {
                return Err(format!("vm {}: memory and cpus must be > 0", v.name));
            }
            if let Some(hw) = &v.hardware {
                hw.validate().map_err(|e| format!("vm {}: {e}", v.name))?;
            }
            for (i, d) in v.disks.iter().enumerate() {
                to_disk(d, None)
                    .validate(i)
                    .map_err(|e| format!("vm {}: {e}", v.name))?;
            }
        }
    }
    Ok(())
}

pub fn pool_type(s: &str) -> Result<crate::storage::StorageType, String> {
    use crate::storage::StorageType as T;
    Ok(match s.to_lowercase().as_str() {
        "zfs" => T::Zfs,
        "ceph" => T::Ceph,
        "lvm" => T::Lvm,
        "iscsi" => T::Iscsi,
        "directory" | "dir" => T::Directory,
        "cifs" => T::Cifs,
        "nfs" => T::Nfs,
        "glusterfs" => T::GlusterFs,
        "cephfs" => T::CephFs,
        "btrfs" => T::BtrFs,
        "s3" => T::S3,
        _ => return Err(format!("unknown storage type {s:?}")),
    })
}

pub fn pool_type_name(t: &crate::storage::StorageType) -> String {
    serde_json::to_value(t)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

pub fn to_disk(d: &DiskSpec, pool_id: Option<String>) -> VmDisk {
    VmDisk {
        path: String::new(),
        size_gb: d.size_gb,
        disk_type: d.bus.clone(),
        cache: d.cache.clone(),
        discard: d.discard,
        ssd: d.ssd,
        iothread: d.iothread,
        storage: pool_id,
        throttle: d.throttle,
        pci_slot: d.pci_slot,
        pci_bus: d.pci_bus,
    }
}

// ------------------------------------------------------------------ plan

/// What the node has now.
#[derive(Debug, Clone, Default)]
pub struct Live {
    pub pools: Vec<crate::storage::StoragePool>,
    pub zones: Vec<Zone>,
    pub vnets: Vec<VNet>,
    pub subnets: Vec<Subnet>,
    pub vms: Vec<VmConfig>,
    pub console: horcrux_common::console::ConsoleSettings,
    pub remote_play: horcrux_common::remote_play::RemotePlaySettings,
    pub security: horcrux_common::security::SecuritySettings,
    pub logs: horcrux_common::system_logs::LogSettings,
    /// Secret metadata (never values).
    pub guest_secrets: Vec<horcrux_common::guest_secrets::GuestSecretMeta>,
    /// Provisioning by VM name.
    pub provisioning: BTreeMap<String, horcrux_common::guest_secrets::GuestProvisioning>,
    /// Notification matchers with targets as channel names, and the names of
    /// the channels that exist.
    pub matchers: Vec<horcrux_common::notify::Matcher>,
    pub channel_names: Vec<String>,
    pub power_node: crate::api::guest_state::NodePolicy,
    /// Per-VM power overrides by VM name (only VMs that have one).
    pub power_vms: BTreeMap<String, crate::api::guest_state::GuestOverride>,
    /// The cluster-wide SAN config (empty without USE=san).
    pub san: horcrux_storage::san::SanSpec,
    /// Scheduled backup jobs (empty without USE=backup).
    pub backup_jobs: Vec<BackupJobSpec>,
    pub kernel_line: crate::api::system_admin::kernel_line::KernelLine,
    /// installed Ceph major version (`None`: not installed)
    pub ceph_major: Option<u64>,
    /// the release the Ceph pin holds
    pub ceph_pinned: Option<u64>,
    /// releases the repositories carry for this architecture
    pub ceph_available: Vec<u64>,
    /// The web listener settings stored for the next start.
    pub web: crate::web_settings::WebSettings,
    /// The cluster's maintenance settings (None: built without USE=cluster).
    pub cluster_maintenance: Option<ClusterMaintenanceSpec>,
    /// Every member that answered: its maintenance state.
    pub node_maintenance: BTreeMap<String, NodeMaintenanceSpec>,
    /// Members that could not be asked (offline).
    pub nodes_unreachable: BTreeSet<String>,
    /// Recorded management link (None: not recorded on this node).
    pub management_network: Option<crate::api::mgmt_net::MgmtRecord>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Create,
    Update,
    Delete,
    Start,
    Stop,
    /// Differs, but phase 1 cannot change it in place (details say why).
    Blocked,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Change {
    /// storage_pool | zone | vnet | subnet | vm
    pub kind: String,
    pub name: String,
    pub action: Action,
    pub details: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Plan {
    pub prune: bool,
    pub changes: Vec<Change>,
    /// The spec cannot be applied at all while these stand.
    pub errors: Vec<String>,
}

impl Plan {
    /// Nothing to do and nothing wrong.
    pub fn in_sync(&self) -> bool {
        self.changes.is_empty() && self.errors.is_empty()
    }
}

/// Field-by-field differences of two serializable values (`k: a -> b`).
fn json_diff<T: Serialize>(a: &T, b: &T) -> Vec<String> {
    let a = serde_json::to_value(a).unwrap_or_default();
    let b = serde_json::to_value(b).unwrap_or_default();
    let mut d = Vec::new();
    if let (Some(a), Some(b)) = (a.as_object(), b.as_object()) {
        for (k, bv) in b {
            let av = a.get(k).cloned().unwrap_or_default();
            if av != *bv {
                d.push(format!("{k}: {av} -> {bv}"));
            }
        }
    }
    d
}

/// `key: live -> wanted` for every top-level key of two job objects.
fn job_diff(live: &serde_json::Value, want: &serde_json::Value) -> Vec<String> {
    let empty = serde_json::Map::new();
    let (l, w) = (
        live.as_object().unwrap_or(&empty),
        want.as_object().unwrap_or(&empty),
    );
    let keys: BTreeSet<&String> = l.keys().chain(w.keys()).collect();
    keys.into_iter()
        .filter(|k| l.get(*k) != w.get(*k))
        .map(|k| {
            let show = |v: Option<&serde_json::Value>| {
                v.map(|v| v.to_string()).unwrap_or_else(|| "(unset)".into())
            };
            format!("{k}: {} -> {}", show(l.get(k)), show(w.get(k)))
        })
        .collect()
}

/// Backup jobs by id: create, update (field by field) and, with prune,
/// delete the ones the spec lacks.
fn backup_jobs_plan(
    p: &mut Plan,
    creates: &mut Vec<Change>,
    deletes: &mut Vec<Change>,
    want: &[BackupJobSpec],
    live: &[BackupJobSpec],
    prune: bool,
) {
    if !cfg!(feature = "backup") {
        p.errors.push(
            "backup_jobs: backups are not compiled into this build (rebuild with USE=backup)"
                .into(),
        );
        return;
    }
    let live: BTreeMap<String, serde_json::Value> = live
        .iter()
        .map(|j| (backup_job_id(j), backup_job_value(j)))
        .collect();
    let mut seen = BTreeSet::new();
    for j in want {
        let (id, w) = (backup_job_id(j), backup_job_value(j));
        seen.insert(id.clone());
        match live.get(&id) {
            None => creates.push(ch(
                "backup_job",
                &id,
                Action::Create,
                vec![format!(
                    "{} to {}",
                    w["schedule"].as_str().unwrap_or(""),
                    w["storage"].as_str().unwrap_or("(default storage)")
                )],
            )),
            Some(l) if *l != w => {
                creates.push(ch("backup_job", &id, Action::Update, job_diff(l, &w)))
            }
            _ => {}
        }
    }
    if prune {
        for id in live.keys().filter(|id| !seen.contains(*id)) {
            deletes.push(ch("backup_job", id, Action::Delete, vec![]));
        }
    }
}

fn san_plan(
    p: &mut Plan,
    creates: &mut Vec<Change>,
    deletes: &mut Vec<Change>,
    want: &horcrux_storage::san::SanSpec,
    live: &horcrux_storage::san::SanSpec,
    prune: bool,
) {
    if !cfg!(feature = "san") {
        p.errors
            .push("san: SAN storage is not compiled into this build (rebuild with USE=san)".into());
        return;
    }
    let mut w = want.clone();
    if let Err(e) = w.validate() {
        p.errors.push(format!("san.{e}"));
        return;
    }
    let (w, l) = (w.normalized(), live.normalized());
    if w.settings != l.settings {
        creates.push(ch(
            "san_settings",
            horcrux_storage::san::SETTINGS_ID,
            Action::Update,
            json_diff(&l.settings, &w.settings),
        ));
    }
    for t in &w.targets {
        match l.targets.iter().find(|x| x.id == t.id) {
            None => creates.push(ch("san_target", &t.id, Action::Create, vec![t.iqn.clone()])),
            Some(x) if x != t => {
                creates.push(ch("san_target", &t.id, Action::Update, json_diff(x, t)))
            }
            _ => {}
        }
    }
    for v in &w.shared_lvm {
        match l.shared_lvm.iter().find(|x| x.id == v.id) {
            None => creates.push(ch(
                "san_lvm",
                &v.id,
                Action::Create,
                vec![format!("VG {} on {}", v.vg_name, v.device)],
            )),
            Some(x) if x != v => {
                creates.push(ch("san_lvm", &v.id, Action::Update, json_diff(x, v)))
            }
            _ => {}
        }
    }
    for t in &w.nvme_targets {
        match l.nvme_targets.iter().find(|x| x.id == t.id) {
            None => creates.push(ch(
                "san_nvme_target",
                &t.id,
                Action::Create,
                vec![t.subnqn.clone()],
            )),
            Some(x) if x != t => creates.push(ch(
                "san_nvme_target",
                &t.id,
                Action::Update,
                json_diff(x, t),
            )),
            _ => {}
        }
    }
    if prune {
        for t in l
            .nvme_targets
            .iter()
            .filter(|t| !w.nvme_targets.iter().any(|x| x.id == t.id))
        {
            deletes.push(ch("san_nvme_target", &t.id, Action::Delete, vec![]));
        }
        for t in l
            .targets
            .iter()
            .filter(|t| !w.targets.iter().any(|x| x.id == t.id))
        {
            deletes.push(ch("san_target", &t.id, Action::Delete, vec![]));
        }
        for v in l
            .shared_lvm
            .iter()
            .filter(|v| !w.shared_lvm.iter().any(|x| x.id == v.id))
        {
            deletes.push(ch("san_lvm", &v.id, Action::Delete, vec![]));
        }
    }
}

fn ch(kind: &str, name: &str, action: Action, details: Vec<String>) -> Change {
    Change {
        kind: kind.into(),
        name: name.into(),
        action,
        details,
    }
}

fn diff<T: PartialEq + std::fmt::Debug>(out: &mut Vec<String>, what: &str, live: &T, want: &T) {
    if live != want {
        out.push(format!("{what}: {live:?} -> {want:?}"));
    }
}

pub fn plan(spec: &Spec, live: &Live, prune: bool) -> Plan {
    let mut p = Plan {
        prune,
        ..Default::default()
    };
    let mut creates: Vec<Change> = Vec::new();
    let mut deletes: Vec<Change> = Vec::new();

    // storage pools, by name
    let want_pool_names: BTreeSet<&str> = spec
        .storage_pools
        .iter()
        .flatten()
        .map(|x| x.name.as_str())
        .collect();
    for w in spec.storage_pools.iter().flatten() {
        match live.pools.iter().find(|l| l.name == w.name) {
            None => creates.push(ch(
                "storage_pool",
                &w.name,
                Action::Create,
                vec![format!("{} at {}", w.storage_type, w.path)],
            )),
            Some(l) => {
                let mut d = Vec::new();
                diff(
                    &mut d,
                    "type",
                    &pool_type_name(&l.storage_type),
                    &pool_type_name(&pool_type(&w.storage_type).unwrap_or(l.storage_type.clone())),
                );
                diff(&mut d, "path", &l.path, &w.path);
                diff(&mut d, "enabled", &l.enabled, &w.enabled);
                if !d.is_empty() {
                    d.push("pools can't be edited in place yet: remove and re-add it".into());
                    creates.push(ch("storage_pool", &w.name, Action::Blocked, d));
                }
            }
        }
    }
    if prune && spec.storage_pools.is_some() {
        for l in live
            .pools
            .iter()
            .filter(|l| !want_pool_names.contains(l.name.as_str()))
        {
            deletes.push(ch("storage_pool", &l.name, Action::Delete, vec![]));
        }
    }

    // networks
    if let Some(n) = &spec.networks {
        let want_zones = n.zones.as_deref();
        for w in want_zones.into_iter().flatten() {
            match live.zones.iter().find(|l| l.id == w.id) {
                None => creates.push(ch("zone", &w.id, Action::Create, vec![w.zone_type.clone()])),
                Some(l) if l != w => {
                    let mut d = Vec::new();
                    diff(&mut d, "type", &l.zone_type, &w.zone_type);
                    diff(&mut d, "description", &l.description, &w.description);
                    diff(&mut d, "uplink", &l.uplink, &w.uplink);
                    diff(&mut d, "local_ip", &l.local_ip, &w.local_ip);
                    diff(&mut d, "peers", &l.peers, &w.peers);
                    diff(&mut d, "mtu", &l.mtu, &w.mtu);
                    diff(&mut d, "dst_port", &l.dst_port, &w.dst_port);
                    diff(&mut d, "outer_vlan", &l.outer_vlan, &w.outer_vlan);
                    let blocked =
                        l.zone_type != w.zone_type && live.vnets.iter().any(|v| v.zone == w.id);
                    if blocked {
                        d.push("the zone type can't change while VNets use the zone".into());
                    }
                    creates.push(ch(
                        "zone",
                        &w.id,
                        if blocked {
                            Action::Blocked
                        } else {
                            Action::Update
                        },
                        d,
                    ));
                }
                Some(_) => {}
            }
        }
        for w in n.vnets.iter().flatten() {
            match live.vnets.iter().find(|l| l.id == w.id) {
                None => {
                    let zone = want_zones
                        .into_iter()
                        .flatten()
                        .chain(live.zones.iter())
                        .find(|z| z.id == w.zone);
                    match zone {
                        None => p
                            .errors
                            .push(format!("vnet {}: zone {} does not exist", w.id, w.zone)),
                        Some(z) => {
                            if let Err(e) = validate_vnet(w, z) {
                                p.errors.push(format!("vnet {}: {e}", w.id));
                            }
                        }
                    }
                    creates.push(ch(
                        "vnet",
                        &w.id,
                        Action::Create,
                        vec![format!("zone {}", w.zone)],
                    ));
                }
                Some(l) if l != w => {
                    let mut d = Vec::new();
                    diff(&mut d, "zone", &l.zone, &w.zone);
                    diff(&mut d, "alias", &l.alias, &w.alias);
                    diff(&mut d, "tag", &l.tag, &w.tag);
                    diff(&mut d, "vlan_aware", &l.vlan_aware, &w.vlan_aware);
                    d.push("VNets can't be edited in place yet: delete and re-create it".into());
                    creates.push(ch("vnet", &w.id, Action::Blocked, d));
                }
                Some(_) => {}
            }
        }
        for w in n.subnets.iter().flatten() {
            let vnet_known = n.vnets.iter().flatten().any(|v| v.id == w.vnet)
                || live.vnets.iter().any(|v| v.id == w.vnet);
            if !vnet_known {
                p.errors
                    .push(format!("subnet {}: vnet {} does not exist", w.cidr, w.vnet));
            }
            match live.subnets.iter().find(|l| l.id == w.id) {
                None => creates.push(ch("subnet", &w.id, Action::Create, vec![w.cidr.clone()])),
                Some(l) if l != w => {
                    let mut d = Vec::new();
                    diff(&mut d, "gateway", &l.gateway, &w.gateway);
                    diff(&mut d, "snat", &l.snat, &w.snat);
                    d.push("subnets can't be edited in place yet: delete and re-create it".into());
                    creates.push(ch("subnet", &w.id, Action::Blocked, d));
                }
                Some(_) => {}
            }
        }
        if prune {
            if let Some(w) = &n.subnets {
                for l in live
                    .subnets
                    .iter()
                    .filter(|l| !w.iter().any(|x| x.id == l.id))
                {
                    deletes.push(ch("subnet", &l.id, Action::Delete, vec![l.cidr.clone()]));
                }
            }
            if let Some(w) = &n.vnets {
                for l in live
                    .vnets
                    .iter()
                    .filter(|l| !w.iter().any(|x| x.id == l.id))
                {
                    deletes.push(ch("vnet", &l.id, Action::Delete, vec![]));
                }
            }
            if let Some(w) = &n.zones {
                for l in live
                    .zones
                    .iter()
                    .filter(|l| !w.iter().any(|x| x.id == l.id))
                {
                    deletes.push(ch("zone", &l.id, Action::Delete, vec![]));
                }
            }
        }
    }

    // VMs, by name
    if let Some(vms) = &spec.vms {
        let pool_known =
            |n: &str| want_pool_names.contains(n) || live.pools.iter().any(|l| l.name == n);
        let vnet_ids: BTreeSet<&str> = spec
            .networks
            .iter()
            .flat_map(|n| n.vnets.iter().flatten())
            .map(|v| v.id.as_str())
            .collect();
        for w in vms {
            for d in &w.disks {
                if let Some(s) = d.storage.as_deref() {
                    if !pool_known(s) {
                        p.errors
                            .push(format!("vm {}: storage pool {s} does not exist", w.name));
                    }
                }
            }
            let _ = &vnet_ids; // bridges may also be host bridges: checked at apply time
            match live.vms.iter().find(|l| l.name == w.name) {
                None => {
                    creates.push(ch(
                        "vm",
                        &w.name,
                        Action::Create,
                        vec![format!("{} MB, {} cpu", w.memory, w.cpus)],
                    ));
                    if w.power == Some(Power::Running) {
                        creates.push(ch("vm", &w.name, Action::Start, vec![]));
                    }
                }
                Some(l) => {
                    let d = vm_diff(w, l, &live.pools);
                    if !d.is_empty() {
                        let mut d = d;
                        d.push("VMs can't be reconfigured in place yet".into());
                        creates.push(ch("vm", &w.name, Action::Blocked, d));
                    }
                    match (w.power, &l.status) {
                        (Some(Power::Running), s) if *s != VmStatus::Running => {
                            creates.push(ch("vm", &w.name, Action::Start, vec![]))
                        }
                        (Some(Power::Stopped), VmStatus::Running) => {
                            creates.push(ch("vm", &w.name, Action::Stop, vec![]))
                        }
                        _ => {}
                    }
                }
            }
        }
        if prune {
            for l in live
                .vms
                .iter()
                .filter(|l| !vms.iter().any(|w| w.name == l.name))
            {
                if l.status == VmStatus::Running {
                    deletes.push(ch(
                        "vm",
                        &l.name,
                        Action::Blocked,
                        vec!["prune: the VM is running; stop it first".into()],
                    ));
                } else {
                    deletes.push(ch("vm", &l.name, Action::Delete, vec![]));
                }
            }
        }
    }

    // Horcrux Console settings: one node-wide object.
    if let Some(w) = &spec.console {
        if let Err(e) = w.validate() {
            p.errors.push(format!("console: {e}"));
        } else if *w != live.console {
            creates.push(ch(
                "console",
                "settings",
                Action::Update,
                console_diff(&live.console, w),
            ));
        }
    }

    // Security settings: one node-wide object.
    if let Some(w) = &spec.security {
        if let Err(e) = w.validate() {
            p.errors.push(format!("security: {e}"));
        } else if *w != live.security {
            let mut d = Vec::new();
            let a = serde_json::to_value(&live.security).unwrap_or_default();
            let b = serde_json::to_value(w).unwrap_or_default();
            for sec in [
                "vuln_scan",
                "hardening",
                "detection",
                "detection.brute_force",
                "guest_secrets",
            ] {
                let at =
                    |v: &serde_json::Value| sec.split('.').fold(v.clone(), |acc, k| acc[k].clone());
                let (av_all, bv_all) = (at(&a), at(&b));
                if let (Some(x), Some(y)) = (av_all.as_object(), bv_all.as_object()) {
                    for (k, bv) in y {
                        // `detection.brute_force` is listed key by key below.
                        if sec == "detection" && k == "brute_force" {
                            continue;
                        }
                        let av = x.get(k).cloned().unwrap_or_default();
                        if av != *bv {
                            d.push(format!("{sec}.{k}: {av} -> {bv}"));
                        }
                    }
                }
            }
            creates.push(ch("security", "settings", Action::Update, d));
        }
    }

    // Remote Play node settings: one node-wide object.
    if let Some(w) = &spec.remote_play {
        if let Err(e) = w.validate() {
            p.errors.push(format!("remote_play: {e}"));
        } else if *w != live.remote_play {
            let a = serde_json::to_value(&live.remote_play).unwrap_or_default();
            let b = serde_json::to_value(w).unwrap_or_default();
            let mut d = Vec::new();
            if let (Some(a), Some(b)) = (a.as_object(), b.as_object()) {
                for (k, bv) in b {
                    if a.get(k) != Some(bv) {
                        d.push(format!(
                            "{k}: {} -> {bv}",
                            a.get(k).cloned().unwrap_or_default()
                        ));
                    }
                }
            }
            creates.push(ch("remote_play", "settings", Action::Update, d));
        }
    }

    // System log viewer settings: one node-wide object.
    if let Some(w) = &spec.logs {
        if let Err(e) = w.validate() {
            p.errors.push(format!("logs: {e}"));
        } else if *w != live.logs {
            let a = serde_json::to_value(&live.logs).unwrap_or_default();
            let b = serde_json::to_value(w).unwrap_or_default();
            let mut d = Vec::new();
            if let (Some(a), Some(b)) = (a.as_object(), b.as_object()) {
                for (k, bv) in b {
                    if a.get(k) != Some(bv) {
                        d.push(format!(
                            "{k}: {} -> {bv}",
                            a.get(k).cloned().unwrap_or_default()
                        ));
                    }
                }
            }
            creates.push(ch("logs", "settings", Action::Update, d));
        }
    }

    // guest secrets: declared names + per-VM provisioning (references only)
    if let Some(gs) = &spec.guest_secrets {
        let declared: BTreeSet<&str> = gs
            .secrets
            .iter()
            .flatten()
            .map(|d| d.name.as_str())
            .collect();
        for d in gs.secrets.iter().flatten() {
            match live.guest_secrets.iter().find(|l| l.name == d.name) {
                None => creates.push(ch(
                    "guest_secret",
                    &d.name,
                    Action::Blocked,
                    vec![
                        "declared, but it has no value yet: set it with PUT /api/security/guest-secrets (or Security > Secrets); a spec never carries values"
                            .into(),
                    ],
                )),
                Some(l) if l.kind != d.kind || l.description != d.description => {
                    creates.push(ch(
                        "guest_secret",
                        &d.name,
                        Action::Update,
                        vec![format!(
                            "kind/description: {:?}/{:?} -> {:?}/{:?}",
                            l.kind, l.description, d.kind, d.description
                        )],
                    ))
                }
                Some(_) => {}
            }
        }
        for (vm, w) in gs.provisioning.iter().flatten() {
            let known = live.vms.iter().any(|v| v.name == *vm)
                || spec.vms.iter().flatten().any(|v| v.name == *vm);
            if !known {
                p.errors.push(format!(
                    "guest_secrets.provisioning.{vm}: there is no VM with that name"
                ));
                continue;
            }
            for n in w.secret_refs() {
                if !declared.contains(n.as_str()) && !live.guest_secrets.iter().any(|l| l.name == n)
                {
                    p.errors.push(format!(
                        "guest_secrets.provisioning.{vm}: secret {n:?} is neither declared nor present"
                    ));
                }
            }
            if live.provisioning.get(vm) != Some(w) {
                creates.push(ch(
                    "vm_provisioning",
                    vm,
                    Action::Update,
                    vec![
                        "provisioning references changed (injected at the VM's next first start)"
                            .into(),
                    ],
                ));
            }
        }
        if prune {
            if let Some(m) = &gs.provisioning {
                for vm in live.provisioning.keys().filter(|n| !m.contains_key(*n)) {
                    deletes.push(ch("vm_provisioning", vm, Action::Delete, vec![]));
                }
            }
        }
    }

    // management link: one node-wide object, written for the next boot
    if let Some(w) = &spec.management_network {
        if let Err(e) = crate::api::mgmt_net::validate(w) {
            p.errors.push(format!("management_network: {e}"));
        } else if live.management_network.is_none() {
            p.errors.push(
                "management_network: this node has no recorded management link; set it once with the \
                 console menu (option 12) or PUT /api/network/management"
                    .into(),
            );
        } else if !mgmt_same(live.management_network.as_ref(), w) {
            let a = serde_json::to_value(&live.management_network).unwrap_or_default();
            let b = serde_json::to_value(w).unwrap_or_default();
            let mut d = Vec::new();
            if let (Some(a), Some(b)) = (a.as_object(), b.as_object()) {
                for (k, bv) in b {
                    if k != "stack" && k != "address_interface" && a.get(k) != Some(bv) {
                        d.push(format!(
                            "{k}: {} -> {bv}",
                            a.get(k).cloned().unwrap_or_default()
                        ));
                    }
                }
            }
            d.push("takes effect at the next boot".into());
            creates.push(ch("management_network", "management", Action::Update, d));
        }
    }

    // Notification matchers, by name (targets are channel names).
    if let Some(want) = &spec.notification_matchers {
        let mut seen = BTreeSet::new();
        for w in want {
            if !seen.insert(w.name.clone()) {
                p.errors.push(format!(
                    "notification_matchers: '{}' is listed twice",
                    w.name
                ));
                continue;
            }
            if let Err(e) =
                horcrux_monitoring::notification_matchers::validate(w, &live.channel_names)
            {
                p.errors
                    .push(format!("notification_matchers.{}: {e}", w.name));
                continue;
            }
            let mut norm = w.clone();
            norm.id = String::new();
            match live.matchers.iter().find(|l| l.name == w.name) {
                None => creates.push(ch(
                    "notification_matcher",
                    &w.name,
                    Action::Create,
                    vec![format!(
                        "{} condition(s) -> {}",
                        w.children.len(),
                        if w.all_channels {
                            "every channel".to_string()
                        } else {
                            w.targets.join(", ")
                        }
                    )],
                )),
                Some(l) => {
                    let mut lnorm = l.clone();
                    lnorm.id = String::new();
                    if lnorm != norm {
                        let a = serde_json::to_value(&lnorm).unwrap_or_default();
                        let b = serde_json::to_value(&norm).unwrap_or_default();
                        let mut d = Vec::new();
                        if let (Some(a), Some(b)) = (a.as_object(), b.as_object()) {
                            for (k, bv) in b {
                                if a.get(k) != Some(bv) {
                                    d.push(format!("{k} changed"));
                                }
                            }
                        }
                        creates.push(ch("notification_matcher", &w.name, Action::Update, d));
                    }
                }
            }
        }
        if prune {
            for l in live.matchers.iter().filter(|l| !seen.contains(&l.name)) {
                deletes.push(ch("notification_matcher", &l.name, Action::Delete, vec![]));
            }
        }
    }

    // guest power: node defaults and per-VM overrides (by VM name)
    if let Some(gp) = &spec.guest_power {
        let mut d = Vec::new();
        power_node_diff(&mut d, &live.power_node, &gp.node);
        if !d.is_empty() {
            creates.push(ch("guest_power", NODE_POWER, Action::Update, d));
        }
        let known = |n: &str| {
            live.vms.iter().any(|v| v.name == n) || spec.vms.iter().flatten().any(|v| v.name == n)
        };
        for (name, w) in &gp.vms {
            if !known(name) {
                p.errors.push(format!(
                    "guest_power.vms.{name}: there is no VM with that name"
                ));
                continue;
            }
            let l = live.power_vms.get(name).cloned().unwrap_or_default();
            if l != *w {
                creates.push(ch(
                    "guest_power",
                    name,
                    Action::Update,
                    vec![format!("override: {l:?} -> {w:?}")],
                ));
            }
        }
        if prune {
            for name in live.power_vms.keys().filter(|n| !gp.vms.contains_key(*n)) {
                deletes.push(ch("guest_power", name, Action::Delete, vec![]));
            }
        }
    }

    // SAN (cluster-wide rows): settings, then targets, then shared VGs.
    if let Some(w) = &spec.san {
        san_plan(&mut p, &mut creates, &mut deletes, w, &live.san, prune);
    }

    // Backup jobs reference storage and guests, so they come after both.
    if let Some(w) = &spec.backup_jobs {
        backup_jobs_plan(
            &mut p,
            &mut creates,
            &mut deletes,
            w,
            &live.backup_jobs,
            prune,
        );
    }

    // node platform: the kernel line
    if let Some(want) = spec.system.as_ref().and_then(|s| s.kernel_line) {
        if want != live.kernel_line {
            creates.push(ch(
                "system",
                "kernel_line",
                Action::Update,
                vec![format!(
                    "kernel_line: {} -> {} (the kernel arrives with the next update; reboot when ready)",
                    live.kernel_line.as_str(),
                    want.as_str()
                )],
            ));
        }
    }

    // Ceph release: install / upgrade the packages, never a downgrade
    if let Some(c) = &spec.ceph {
        use crate::api::ceph_install::{parse_release, release_label, MAX_UPGRADE_SPAN};
        match parse_release(&c.release) {
            Err(e) => p.errors.push(format!("ceph.release: {e}")),
            Ok(m) if !live.ceph_available.contains(&m) => p.errors.push(format!(
                "ceph.release: {} is not available for this node's architecture in its repositories",
                release_label(m)
            )),
            Ok(m) => match live.ceph_major {
                None => creates.push(ch(
                    "ceph",
                    "release",
                    Action::Create,
                    vec![format!(
                        "install Ceph {} (packages; create or join a cluster from Storage > Ceph)",
                        release_label(m)
                    )],
                )),
                Some(im) if im > m => p.errors.push(format!(
                    "ceph.release: {} is installed and Ceph cannot be downgraded to {}",
                    release_label(im),
                    release_label(m)
                )),
                Some(im) if m > im + MAX_UPGRADE_SPAN => p.errors.push(format!(
                    "ceph.release: Ceph upgrades at most {MAX_UPGRADE_SPAN} releases at a time ({} is installed)",
                    release_label(im)
                )),
                Some(im) if im < m => creates.push(ch(
                    "ceph",
                    "release",
                    Action::Update,
                    vec![format!(
                        "upgrade Ceph {} -> {} (packages; then restart the daemons in Ceph's order from Storage > Ceph > Upgrade)",
                        release_label(im),
                        release_label(m)
                    )],
                )),
                Some(_) if live.ceph_pinned != Some(m) => creates.push(ch(
                    "ceph",
                    "release",
                    Action::Update,
                    vec![format!("pin the release to {}", release_label(m))],
                )),
                Some(_) => {}
            },
        }
    }

    // Web listener settings: one node-wide object.
    if let Some(w) = &spec.web {
        if let Err(e) = w.validate() {
            p.errors.push(format!("web: {e}"));
        } else if *w != live.web {
            let mut d = Vec::new();
            let l = &live.web;
            diff(&mut d, "host", &l.host, &w.host);
            diff(&mut d, "port", &l.port, &w.port);
            diff(
                &mut d,
                "http_redirect_port",
                &l.http_redirect_port,
                &w.http_redirect_port,
            );
            diff(
                &mut d,
                "extra_https_ports",
                &l.extra_https_ports,
                &w.extra_https_ports,
            );
            creates.push(ch("web", "listeners", Action::Update, d));
        }
    }

    // cluster settings, then members' maintenance (after everything else:
    // a drain moves the guests the spec just created or started).
    if let Some(c) = &spec.cluster {
        match &live.cluster_maintenance {
            None => p
                .errors
                .push("cluster: this server is built without clustering (USE=cluster)".into()),
            Some(l) if *l != c.maintenance => creates.push(ch(
                "cluster",
                "maintenance",
                Action::Update,
                vec![format!(
                    "return_policy: {} -> {}",
                    l.return_policy.as_str(),
                    c.maintenance.return_policy.as_str()
                )],
            )),
            Some(_) => {}
        }
    }
    for (name, n) in spec.nodes.iter().flatten() {
        let Some(want) = &n.maintenance else { continue };
        if live.cluster_maintenance.is_none() {
            p.errors.push(format!(
                "nodes.{name}: this server is built without clustering (USE=cluster)"
            ));
            continue;
        }
        let Some(l) = live.node_maintenance.get(name) else {
            p.errors.push(if live.nodes_unreachable.contains(name) {
                format!("nodes.{name}: {name} does not answer (offline?): its maintenance cannot be changed now")
            } else {
                format!("nodes.{name}: there is no member with that name")
            });
            continue;
        };
        let mut d = Vec::new();
        diff(&mut d, "enabled", &l.enabled, &want.enabled);
        // The return policy belongs to a maintenance: compared while one runs.
        if want.enabled && l.enabled && want.return_policy.is_some() {
            diff(
                &mut d,
                "return_policy",
                &l.return_policy,
                &want.return_policy,
            );
        }
        if !d.is_empty() {
            creates.push(ch("node_maintenance", name, Action::Update, d));
        }
    }

    // Creates/updates run dependency-first (pools, zones, vnets, subnets,
    // VMs, guest power); deletes run in the opposite order (VMs first, pools last).
    let rank = |k: &str| {
        [
            "system",
            "ceph",
            "cluster",
            "console",
            "remote_play",
            "security",
            "san_settings",
            "san_target",
            "san_lvm",
            "logs",
            "web",
            "guest_secret",
            "management_network",
            "storage_pool",
            "zone",
            "vnet",
            "subnet",
            "vm",
            "vm_provisioning",
            "guest_power",
            "backup_job",
            "node_maintenance",
            "notification_matcher",
        ]
        .iter()
        .position(|x| *x == k)
        .unwrap_or(99)
    };
    creates.sort_by_key(|c| rank(&c.kind));
    deletes.sort_by_key(|c| std::cmp::Reverse(rank(&c.kind)));
    p.changes = creates;
    p.changes.extend(deletes);
    p
}

/// Changed console settings, key by key (`desktop.max_fps: 30 -> 60`).
fn console_diff(
    live: &horcrux_common::console::ConsoleSettings,
    want: &horcrux_common::console::ConsoleSettings,
) -> Vec<String> {
    fn walk(prefix: &str, a: &serde_json::Value, b: &serde_json::Value, out: &mut Vec<String>) {
        match (a, b) {
            (serde_json::Value::Object(x), serde_json::Value::Object(y)) => {
                for (k, bv) in y {
                    let key = if prefix.is_empty() {
                        k.clone()
                    } else {
                        format!("{prefix}.{k}")
                    };
                    walk(&key, x.get(k).unwrap_or(&serde_json::Value::Null), bv, out);
                }
            }
            _ if a != b => out.push(format!("{prefix}: {a} -> {b}")),
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(
        "",
        &serde_json::to_value(live).unwrap_or_default(),
        &serde_json::to_value(want).unwrap_or_default(),
        &mut out,
    );
    out
}

fn power_node_diff(
    out: &mut Vec<String>,
    l: &crate::api::guest_state::NodePolicy,
    w: &crate::api::guest_state::NodePolicy,
) {
    diff(out, "host_shutdown_action", &l.stop_action, &w.stop_action);
    diff(out, "start_action", &l.start_action, &w.start_action);
    diff(
        out,
        "start_delay_secs",
        &l.start_delay_secs,
        &w.start_delay_secs,
    );
    diff(out, "save_dir", &l.save_dir, &w.save_dir);
    diff(
        out,
        "save_timeout_secs",
        &l.save_timeout_secs,
        &w.save_timeout_secs,
    );
    diff(
        out,
        "shutdown_timeout_secs",
        &l.shutdown_timeout_secs,
        &w.shutdown_timeout_secs,
    );
    diff(out, "max_parallel", &l.max_parallel, &w.max_parallel);
    diff(
        out,
        "drain_on_shutdown",
        &l.drain_on_shutdown,
        &w.drain_on_shutdown,
    );
    diff(
        out,
        "drain_timeout_secs",
        &l.drain_timeout_secs,
        &w.drain_timeout_secs,
    );
    diff(out, "save_fallback", &l.save_fallback, &w.save_fallback);
    diff(
        out,
        "save_encryption",
        &l.save_encryption,
        &w.save_encryption,
    );
    diff(
        out,
        "resume_stagger_secs",
        &l.resume_stagger_secs,
        &w.resume_stagger_secs,
    );
    diff(
        out,
        "stop_margin_secs",
        &l.stop_margin_secs,
        &w.stop_margin_secs,
    );
    diff(
        out,
        "guest_hibernate",
        &l.guest_hibernate,
        &w.guest_hibernate,
    );
    diff(
        out,
        "hibernate_timeout_secs",
        &l.hibernate_timeout_secs,
        &w.hibernate_timeout_secs,
    );
    diff(
        out,
        "hibernate_probe_secs",
        &l.hibernate_probe_secs,
        &w.hibernate_probe_secs,
    );
    diff(
        out,
        "guest_agent_path_linux",
        &l.guest_agent_path_linux,
        &w.guest_agent_path_linux,
    );
    diff(
        out,
        "guest_agent_path_windows",
        &l.guest_agent_path_windows,
        &w.guest_agent_path_windows,
    );
}

/// Differences between a spec VM and the live one, limited to what the spec
/// states and what Horcrux reports back reliably.
fn vm_diff(w: &VmSpec, l: &VmConfig, pools: &[crate::storage::StoragePool]) -> Vec<String> {
    let mut d = Vec::new();
    diff(&mut d, "hypervisor", &l.hypervisor, &w.hypervisor);
    diff(&mut d, "memory", &l.memory, &w.memory);
    diff(&mut d, "cpus", &l.cpus, &w.cpus);
    if let Some(a) = &w.architecture {
        diff(&mut d, "architecture", &l.architecture, a);
    }
    if !w.disks.is_empty() {
        let live_disks: Vec<DiskSpec> = l.disks.iter().map(|x| disk_of(x, pools)).collect();
        if live_disks.len() != w.disks.len() {
            d.push(format!("disks: {} -> {}", live_disks.len(), w.disks.len()));
        } else {
            for (i, (a, b)) in live_disks.iter().zip(&w.disks).enumerate() {
                diff(&mut d, &format!("disk{i}.size_gb"), &a.size_gb, &b.size_gb);
                diff(&mut d, &format!("disk{i}.bus"), &a.bus, &b.bus);
                if b.pci_slot.is_some() {
                    diff(
                        &mut d,
                        &format!("disk{i}.pci"),
                        &(a.pci_bus.unwrap_or(0), a.pci_slot),
                        &(b.pci_bus.unwrap_or(0), b.pci_slot),
                    );
                }
                diff(&mut d, &format!("disk{i}.storage"), &a.storage, &b.storage);
            }
        }
    }
    if let Some(hw) = &w.hardware {
        type NicComparison = (
            String,
            String,
            Option<u16>,
            Option<String>,
            Option<u8>,
            Option<u8>,
        );
        let nets = |v: &[VmNic], keep_mac: bool| -> Vec<NicComparison> {
            v.iter()
                .map(|n| {
                    (
                        format!("{:?}", n.model),
                        n.bridge.clone(),
                        n.vlan,
                        if keep_mac { n.mac.clone() } else { None },
                        n.pci_slot,
                        n.pci_bus,
                    )
                })
                .collect()
        };
        // A MAC the spec leaves out is generated by the node, and a PCI slot
        // it leaves out is whatever QEMU picks: neither is a difference.
        let want_nets = nets(&hw.nets, true);
        let live_nets: Vec<_> = nets(&l.hardware.nets, true)
            .into_iter()
            .zip(&hw.nets)
            .map(|(mut a, w)| {
                if w.mac.is_none() {
                    a.3 = None;
                }
                if w.pci_slot.is_none() {
                    a.4 = None;
                    a.5 = None;
                }
                a
            })
            .collect();
        if live_nets.len() != want_nets.len() || live_nets != want_nets {
            d.push(format!("nets: {live_nets:?} -> {want_nets:?}"));
        }
        if hw.cdrom.is_some() {
            diff(&mut d, "cdrom", &l.hardware.cdrom, &hw.cdrom);
        }
        diff(&mut d, "pci_layout", &l.hardware.pci_layout, &hw.pci_layout);
    }
    d
}

fn pool_name(pools: &[crate::storage::StoragePool], id: &str) -> String {
    pools
        .iter()
        .find(|p| p.id == id)
        .map(|p| p.name.clone())
        .unwrap_or_else(|| id.to_string())
}

fn disk_of(d: &VmDisk, pools: &[crate::storage::StoragePool]) -> DiskSpec {
    DiskSpec {
        size_gb: d.size_gb,
        bus: d.disk_type.clone(),
        cache: d.cache.clone(),
        storage: d.storage.as_deref().map(|s| pool_name(pools, s)),
        discard: d.discard,
        ssd: d.ssd,
        iothread: d.iothread,
        throttle: d.throttle,
        pci_slot: d.pci_slot,
        pci_bus: d.pci_bus,
    }
}

// ---------------------------------------------------------------- export

/// The live state as a spec (every section present, so `prune` is
/// meaningful on the result). Applying it to the same node is a no-op.
/// Same layout (the derived `address_interface` and the `stack` written by
/// the node are not part of the desired state).
fn mgmt_same(
    live: Option<&crate::api::mgmt_net::MgmtRecord>,
    want: &crate::api::mgmt_net::MgmtRecord,
) -> bool {
    let norm = |r: &crate::api::mgmt_net::MgmtRecord| {
        let mut r = r.clone();
        r.stack = None;
        r.address_interface = String::new();
        r
    };
    live.map(norm) == Some(norm(want))
}

pub fn export(live: &Live) -> Spec {
    let mut pools: Vec<PoolSpec> = live
        .pools
        .iter()
        .map(|p| PoolSpec {
            name: p.name.clone(),
            storage_type: pool_type_name(&p.storage_type),
            path: p.path.clone(),
            enabled: p.enabled,
        })
        .collect();
    pools.sort_by(|a, b| a.name.cmp(&b.name));
    let mut zones = live.zones.clone();
    zones.sort_by(|a, b| a.id.cmp(&b.id));
    let mut vnets = live.vnets.clone();
    vnets.sort_by(|a, b| a.id.cmp(&b.id));
    let mut subnets = live.subnets.clone();
    subnets.sort_by(|a, b| a.id.cmp(&b.id));
    let mut vms: Vec<VmSpec> = live
        .vms
        .iter()
        .map(|v| VmSpec {
            name: v.name.clone(),
            id: Some(v.id.clone()),
            hypervisor: v.hypervisor.clone(),
            memory: v.memory,
            cpus: v.cpus,
            architecture: Some(v.architecture.clone()),
            disks: v.disks.iter().map(|d| disk_of(d, &live.pools)).collect(),
            display: (v.display != VmDisplay::default()).then_some(v.display.clone()),
            hardware: (v.hardware != VmHardware::default()).then(|| v.hardware.clone()),
            image: None,
            template: None,
            network: None,
            power: match v.status {
                VmStatus::Running => Some(Power::Running),
                VmStatus::Stopped => Some(Power::Stopped),
                _ => None,
            },
        })
        .collect();
    vms.sort_by(|a, b| a.name.cmp(&b.name));
    Spec {
        version: SPEC_VERSION,
        prune: false,
        storage_pools: Some(pools),
        networks: Some(NetworksSpec {
            zones: Some(zones),
            vnets: Some(vnets),
            subnets: Some(subnets),
        }),
        vms: Some(vms),
        console: Some(live.console.clone()),
        remote_play: Some(live.remote_play.clone()),
        security: Some(live.security.clone()),
        logs: Some(live.logs.clone()),
        guest_secrets: Some(GuestSecretsSpec {
            secrets: Some(
                live.guest_secrets
                    .iter()
                    .map(|m| GuestSecretDecl {
                        name: m.name.clone(),
                        kind: m.kind,
                        description: m.description.clone(),
                    })
                    .collect(),
            ),
            provisioning: Some(live.provisioning.clone()),
        }),
        notification_matchers: Some(
            live.matchers
                .iter()
                .cloned()
                .map(|mut m| {
                    m.id = String::new();
                    m
                })
                .collect(),
        ),
        guest_power: Some(GuestPowerSpec {
            node: live.power_node.clone(),
            vms: live.power_vms.clone(),
        }),
        san: cfg!(feature = "san").then(|| live.san.normalized()),
        backup_jobs: cfg!(feature = "backup").then(|| {
            let mut j = live.backup_jobs.clone();
            j.sort_by_key(backup_job_id);
            j
        }),
        system: Some(SystemSpec {
            kernel_line: Some(live.kernel_line),
        }),
        ceph: live.ceph_major.map(|m| CephSpec {
            release: crate::api::ceph_install::release_name(m)
                .map(|n| n.to_ascii_lowercase())
                .unwrap_or_else(|| m.to_string()),
        }),
        web: Some(live.web.clone()),
        cluster: live
            .cluster_maintenance
            .clone()
            .map(|m| ClusterSpec { maintenance: m }),
        nodes: (!live.node_maintenance.is_empty()).then(|| {
            live.node_maintenance
                .iter()
                .map(|(n, m)| {
                    (
                        n.clone(),
                        NodeSpec {
                            maintenance: Some(NodeMaintenanceSpec {
                                enabled: m.enabled,
                                return_policy: m.return_policy.filter(|_| m.enabled),
                            }),
                        },
                    )
                })
                .collect()
        }),
        management_network: live.management_network.clone(),
        extra: BTreeMap::new(),
    }
}

#[cfg(test)]
mod tests;
