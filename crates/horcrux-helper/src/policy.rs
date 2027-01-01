//! What the helper may touch: a root-owned allow list.
//!
//! `/etc/horcrux/helper/policy.toml` is read when the daemon starts. It must belong to root and be writable by nobody else
//! (so must its directory); otherwise the daemon refuses to start. The API account cannot change it, and the API's own
//! configuration is never consulted: a taken-over API cannot widen what it may ask for.
use serde::Deserialize;
use std::path::{Path, PathBuf};

pub const DEFAULT_POLICY_FILE: &str = "/etc/horcrux/helper/policy.toml";
pub const DEFAULT_SOCKET: &str = "/run/horcrux-helper/helper.sock";

/// Container engines (`[engine]` table of the policy file): what the helper's `engine` operations may do on the engines it owns the
/// socket of. Nothing here can make a container privileged; the wire has no field for it.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnginePolicy {
    /// Host directories a new container may mount (the path must resolve below one of these, symlinks included). A named volume
    /// needs no entry. Never `/` itself, the engine's socket directory, `/proc`, `/sys`, `/dev`, `/etc` or the helper's state.
    #[serde(default = "d_engine_bind_roots")]
    pub bind_roots: Vec<PathBuf>,
    /// A Docker or Podman container that has only the product's older `horcrux.id` label (made before the helper owned the engine)
    /// counts as managed. Its configuration is audited before every start and exec all the same. Networks and volumes of that time
    /// carry no label and are not managed.
    #[serde(default = "d_true")]
    pub legacy_label: bool,
    /// Incus and LXD instances (names, `*` within a name) the helper may start, stop, freeze and set `migration.stateful` on although
    /// they do not carry the mark: instances an administrator made. Empty = only marked ones.
    #[serde(default)]
    pub instances: Vec<String>,
    /// Socket paths instead of the engines' defaults (`docker`, `podman`, `incus`, `lxd`).
    #[serde(default)]
    pub docker_socket: Option<PathBuf>,
    #[serde(default)]
    pub podman_socket: Option<PathBuf>,
    #[serde(default)]
    pub incus_socket: Option<PathBuf>,
    #[serde(default)]
    pub lxd_socket: Option<PathBuf>,
    /// No Podman socket on the host: the helper starts `podman system service` itself (socket in a root-only directory below
    /// `run_dir`, ends by itself after `podman_idle_secs` without a request), as the command line client worked without a service.
    #[serde(default = "d_true")]
    pub podman_on_demand: bool,
    #[serde(default = "d_podman_idle")]
    pub podman_idle_secs: u32,
    /// The podman program (default: `podman` from the helper's PATH).
    #[serde(default)]
    pub podman_program: Option<PathBuf>,
}

fn d_podman_idle() -> u32 {
    120
}

fn d_engine_bind_roots() -> Vec<PathBuf> {
    [
        "/srv",
        "/mnt",
        "/var/lib/horcrux/container-data",
        "/var/lib/horcrux/volumes",
    ]
    .iter()
    .map(PathBuf::from)
    .collect()
}

impl Default for EnginePolicy {
    fn default() -> Self {
        EnginePolicy {
            bind_roots: d_engine_bind_roots(),
            legacy_label: true,
            instances: vec![],
            docker_socket: None,
            podman_socket: None,
            incus_socket: None,
            lxd_socket: None,
            podman_on_demand: true,
            podman_idle_secs: d_podman_idle(),
            podman_program: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyFile {
    #[serde(default)]
    pub engine: EnginePolicy,
    #[serde(default)]
    pub interface_addresses: Vec<String>,
    #[serde(default)]
    pub scan_roots: Vec<PathBuf>,
    #[serde(default)]
    pub services: Vec<crate::proto::ServiceUnit>,
    #[serde(default)]
    pub allow_reboot: bool,
    /// May the helper load and delete Horcrux's Linux audit rules (`audit_load`, `audit_delete`)? Queries are always allowed.
    #[serde(default = "d_true")]
    pub audit: bool,
    /// May the helper change boot environments (snapshot, rollback, activate, pin, destroy)? Listing is always allowed.
    #[serde(default = "d_true")]
    pub boot_environments: bool,
    /// May the helper rotate and empty the systemd journal (`host_admin` `journal_rotate`, `journal_vacuum_all`)? Reading is always allowed.
    #[serde(default = "d_true")]
    pub log_maintenance: bool,
    /// The one directory of the file integrity baseline (root-owned and closed to the API account; created by the helper).
    #[serde(default = "d_integrity_dir")]
    pub integrity_dir: PathBuf,
    /// May the helper start `horcrux role migrate` (a host role conversion)? Off by default, also after an upgrade.
    #[serde(default)]
    pub allow_role_migrate: bool,
    /// May the helper remove the definition of a shut-off libvirt domain (`libvirt_undefine`, the import cleanup)?
    #[serde(default = "d_true")]
    pub libvirt_cleanup: bool,
    /// May the helper start S.M.A.R.T. self-tests and switch S.M.A.R.T. on or off? Reading is always allowed.
    #[serde(default = "d_true")]
    pub smart_control: bool,
    /// Directory domains (realms, DNS names, compared without case) this host may join with `net ads join`. Empty = no join, no leave.
    #[serde(default)]
    pub directory_domains: Vec<String>,
    /// The account horcrux-api runs as. Only this account (and root) may talk to the helper; the socket belongs to its group.
    pub api_user: String,
    #[serde(default = "d_socket")]
    pub socket: PathBuf,
    /// The node's sidecar directory (`paths.vm_sidecars` of the API); the helper keeps its ledgers in `<dir>/.isolation`.
    #[serde(default = "d_sidecar")]
    pub sidecar_dir: PathBuf,
    /// Where pidfiles and QEMU logs of VMs live.
    #[serde(default = "d_run_dir")]
    pub run_dir: PathBuf,
    /// Directories VM disks and state live in (read-write for a VM's account).
    #[serde(default = "d_rw_roots")]
    pub rw_roots: Vec<PathBuf>,
    /// Directories a VM may read from (ISOs, firmware, kernels), besides `rw_roots`.
    #[serde(default = "d_ro_roots")]
    pub ro_roots: Vec<PathBuf>,
    /// Directories whose Unix sockets the helper may create for QEMU (QMP, serial, guest agent, guest tools).
    #[serde(default = "d_socket_roots")]
    pub socket_roots: Vec<PathBuf>,
    /// Device nodes a VM account may be given. `*` matches within one path component, `**` any number of components.
    #[serde(default = "d_devices")]
    pub devices: Vec<String>,
    #[serde(default = "d_qemu")]
    pub qemu_binaries: Vec<PathBuf>,
    /// nftables tables the helper may change (`*` = any characters). Other products' tables are never touched.
    #[serde(default = "d_nft")]
    pub nft_tables: Vec<String>,
    /// Kernel modules the helper may load.
    #[serde(default = "d_modules")]
    pub modules: Vec<String>,
    /// ZFS datasets Horcrux may create below and destroy (`tank/horcrux`, or a pool name `tank`: its children). Empty by default:
    /// without an entry every ZFS change is refused. The helper only destroys, rolls back or overwrites what carries its own mark
    /// (`horcrux:managed`, set locally by the helper at creation or by `horcrux-helperd adopt`) below one of these.
    #[serde(default)]
    pub zfs_roots: Vec<String>,
    /// Datasets a Proxmox VE node created that `zfs_adopt` may clone or rename into a `zfs_roots` name (each entry is a root: its
    /// datasets are the sources). Empty (the default): nothing is adopted.
    #[serde(default)]
    pub adopt_sources: Vec<String>,
    /// What the helper does with a read-write disk that has no owner record when a VM starts on it: `claim` (the first VM that starts
    /// on it becomes its owner; the default, for nodes upgraded from a version that kept no record) or `require` (refuse it: every
    /// disk must have been created for its VM through the helper).
    #[serde(default)]
    pub disk_owner: DiskOwnerMode,
    /// Ceph pools Horcrux may create, change and remove RBD images in (names, exact). Empty by default: every RBD change is refused.
    /// The helper only removes, rolls back or resizes images that carry its own mark (image metadata `horcrux.managed`).
    #[serde(default)]
    pub ceph_pools: Vec<String>,
    /// cephx identity the helper uses, all from root-owned files named here, never from a request: `--conf`, `--id`, `--keyring`.
    #[serde(default)]
    pub ceph_conf: Option<PathBuf>,
    #[serde(default)]
    pub ceph_id: Option<String>,
    #[serde(default)]
    pub ceph_keyring: Option<PathBuf>,
    /// May the helper administer the Ceph cluster (flags, OSD in/out/purge, recovery throttles, CRUSH rules, pools in `ceph_pools`) and the
    /// OSDs of this node (stop, start, remove)? Off by default. Reads are always allowed.
    #[serde(default)]
    pub ceph_admin: bool,
    /// Whole disks of this node that may become an OSD (`ceph-volume lvm create`); `*` matches within one path component. Empty: none.
    /// The disk guard still applies to each.
    #[serde(default)]
    pub ceph_osd_devices: Vec<String>,
    /// Directories network file systems may be mounted below (one new directory per mount, made by the helper).
    #[serde(default = "d_mount_roots")]
    pub mount_roots: Vec<PathBuf>,
    /// Open vSwitch bridges Horcrux may create and change (`*` matches within a name). Empty by default: every OVS change is refused.
    /// The helper only deletes a bridge, port or flow set it made itself (`external_ids:horcrux-managed`).
    #[serde(default)]
    pub ovs_bridges: Vec<String>,
    /// Physical devices a VXLAN link may be bound to (`*` matches within a name).
    #[serde(default = "d_vxlan_devices")]
    pub vxlan_devices: Vec<String>,
    /// Bridges of the SDN zones (`*` matches within a name). Empty by default. A VXLAN carrier is made only for one of them, an address
    /// may be put on one without a line in `interface_addresses`, and `disable_ipv6` / `ip_forward` are switched only for a node that lists some.
    #[serde(default)]
    pub sdn_bridges: Vec<String>,
    /// Directories the API account fills itself and the helper may read one verified qcow2 from (`image_ingest`, the pentest template
    /// library). Not closed to the API, so the file is copied to a private one and checked before anything uses it.
    #[serde(default = "d_ingest_roots")]
    pub ingest_roots: Vec<PathBuf>,
    /// `-P` directories of `lxc_init_pid` (the LXC container store).
    #[serde(default = "d_lxc_paths")]
    pub lxc_paths: Vec<PathBuf>,
    /// Directories backup archives live in (closed to the API: root-owned, not writable by others). The helper writes new archives
    /// and removes old ones only there, and makes its scratch directories (`.stage-*`, `.unpack-*`) directly below them.
    #[serde(default = "d_backup_roots")]
    pub backup_roots: Vec<PathBuf>,
    /// LVM volume groups Horcrux may create logical volumes in (names). Empty by default: every LVM change is refused. The helper
    /// only changes, snapshots, merges or removes a logical volume that carries its own tag `horcrux` (set at creation, or by
    /// `horcrux-helperd adopt --lvm-vg VG` for volumes older versions made) in one of these groups.
    #[serde(default)]
    pub lvm_vgs: Vec<String>,
    /// Servers (host names or addresses, exact) NFS, CIFS and GlusterFS may be mounted from; `*` = any. Empty by default: no mount.
    #[serde(default)]
    pub mount_servers: Vec<String>,
    /// iSCSI portals the initiator may talk to (`host`, or `host:port`; `*` = any). Empty = none.
    #[serde(default)]
    pub iscsi_portals: Vec<String>,
    /// iSCSI target names the initiator may log in to (exact, or a prefix ending in `*`; `*` = any). Empty = none.
    #[serde(default)]
    pub iscsi_iqns: Vec<String>,
    /// Target names (local `targetcli`) whose file-backed LUNs the helper manages. Empty = none.
    #[serde(default)]
    pub iscsi_targets: Vec<String>,
    /// Directories the file images of local iSCSI LUNs go below.
    #[serde(default = "d_target_roots")]
    pub iscsi_target_roots: Vec<PathBuf>,
    /// NVMe-oF hosts (addresses) and subsystem names that may be connected. Empty = none.
    #[serde(default)]
    pub nvme_hosts: Vec<String>,
    #[serde(default)]
    pub nvme_subsystems: Vec<String>,
    /// May the helper tell multipathd about WWIDs and paths (`multipath -a`, `multipathd add ...`)?
    #[serde(default)]
    pub san_multipath: bool,
    /// Volume groups of shared LVM on SAN storage the helper locks, activates and scrubs in. Empty = none.
    #[serde(default)]
    pub san_vgs: Vec<String>,
    /// Devices (globs, as `devices`) a shared VG may be created on. Empty = none.
    #[serde(default)]
    pub san_devices: Vec<String>,
    /// Whole disks a NAS pool may be created on (`zpool_create`) and a helper-made signature wiped from (`disk_wipe`): globs as
    /// `devices`, matched against the path given and the path it resolves to. Empty = none. Every use passes `own::disk_guard`.
    #[serde(default)]
    pub pool_devices: Vec<String>,
    /// Directories the DHCP/DNS servers of Horcrux networks keep their configuration, pid and lease files in (root-owned, closed to
    /// the API). The helper renders the configuration itself and starts `dnsmasq` only from here.
    #[serde(default = "d_dhcp_roots")]
    pub dhcp_roots: Vec<PathBuf>,
    /// The management link tool (`--mgmt-apply`) and the rollback timer tool. Fixed paths of the root policy; the API's own
    /// configuration never names a program.
    #[serde(default = "d_mgmt_tool")]
    pub mgmt_tool: PathBuf,
    #[serde(default = "d_netguard_tool")]
    pub netguard_tool: PathBuf,
    /// Programs the runtime sensor may be started from (exact files; each must belong to root, not be writable by others, in a directory closed to the API).
    #[serde(default = "d_falco_binaries")]
    pub falco_binaries: Vec<PathBuf>,
    /// Directories Falco's container plug-in (`libcontainer.so`) may be loaded from (closed to the API).
    #[serde(default = "d_falco_plugin_dirs")]
    pub falco_plugin_dirs: Vec<PathBuf>,
    /// Directories extra Falco rule files may be read from (closed to the API).
    #[serde(default = "d_falco_rules_dirs")]
    pub falco_rules_dirs: Vec<PathBuf>,
    /// The sensor's own directory: rendered configuration, curated rules, pid record and the output file (root-owned, closed to the API; the output file is readable by the API group).
    #[serde(default = "d_falco_dir")]
    pub falco_dir: PathBuf,
    /// Directories container move bundles are staged in (`tar_extract`, `tar_create`; root-owned, closed to the API). The API's tar files live in its scratch directories directly below them.
    #[serde(default = "d_move_roots")]
    pub move_roots: Vec<PathBuf>,
    /// Directories new LUKS volume files are created in (root-owned, closed to the API).
    #[serde(default = "d_crypt_roots")]
    pub crypt_roots: Vec<PathBuf>,
    /// The exact directories an encrypted volume may be mounted at.
    #[serde(default = "d_crypt_mountpoints")]
    pub crypt_mountpoints: Vec<PathBuf>,
    /// Encrypted ZFS datasets the helper may create and unlock (`*` matches within one name component).
    #[serde(default = "d_crypt_datasets")]
    pub crypt_datasets: Vec<String>,
    /// Key files of encrypted volumes. The first existing one is used; a new key is made at the first. Root-owned 0400, made by the helper.
    #[serde(default = "d_crypt_key_files")]
    pub crypt_key_files: Vec<PathBuf>,
    /// The NAS operations (`nas_user`, `path_acl`, `config_install`): see [`crate::nas_policy::NasPolicy`].
    #[serde(default)]
    pub nas: crate::nas_policy::NasPolicy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiskOwnerMode {
    #[default]
    Claim,
    Require,
}

fn d_falco_binaries() -> Vec<PathBuf> {
    ["/usr/bin/falco", "/usr/local/bin/falco", "/usr/sbin/falco"]
        .iter()
        .map(PathBuf::from)
        .collect()
}
fn d_falco_plugin_dirs() -> Vec<PathBuf> {
    vec!["/usr/share/falco/plugins".into()]
}
fn d_falco_rules_dirs() -> Vec<PathBuf> {
    vec!["/etc/falco".into(), "/etc/horcrux/falco".into()]
}
fn d_falco_dir() -> PathBuf {
    "/var/lib/horcrux/security/falco".into()
}
fn d_move_roots() -> Vec<PathBuf> {
    vec!["/var/lib/lxc/.horcrux-move".into()]
}
fn d_crypt_roots() -> Vec<PathBuf> {
    vec!["/var/lib/horcrux/saved-state/vault".into()]
}
fn d_crypt_mountpoints() -> Vec<PathBuf> {
    vec!["/var/lib/horcrux/saved-state/data".into()]
}
fn d_crypt_datasets() -> Vec<String> {
    vec!["*/horcrux/saved-state".into()]
}
fn d_crypt_key_files() -> Vec<PathBuf> {
    vec![
        "/etc/horcrux/helper/saved-state.key".into(),
        "/etc/horcrux/saved-state.key".into(),
    ]
}
fn d_dhcp_roots() -> Vec<PathBuf> {
    vec!["/var/lib/horcrux/dhcp".into()]
}
fn d_mgmt_tool() -> PathBuf {
    "/usr/bin/console-menu".into()
}
fn d_netguard_tool() -> PathBuf {
    "/usr/sbin/horcrux-netguard".into()
}
fn d_modules() -> Vec<String> {
    vec!["vhost_vsock".into(), "vhost_net".into(), "tun".into()]
}
fn d_socket() -> PathBuf {
    DEFAULT_SOCKET.into()
}
fn d_sidecar() -> PathBuf {
    "/var/lib/horcrux/vms/sidecars".into()
}
fn d_run_dir() -> PathBuf {
    "/var/run".into()
}
fn d_mount_roots() -> Vec<PathBuf> {
    vec!["/var/lib/horcrux/mnt".into()]
}
fn d_target_roots() -> Vec<PathBuf> {
    vec!["/var/lib/iscsi".into()]
}
fn d_backup_roots() -> Vec<PathBuf> {
    vec!["/var/lib/horcrux/backups".into()]
}
fn d_rw_roots() -> Vec<PathBuf> {
    vec![
        "/var/lib/horcrux/vms".into(),
        "/var/lib/horcrux/storage".into(),
        "/var/lib/horcrux/mnt".into(),
    ]
}
fn d_ro_roots() -> Vec<PathBuf> {
    vec![
        "/var/lib/horcrux/iso".into(),
        "/var/lib/horcrux/images".into(),
        "/usr/share/qemu".into(),
        "/usr/share/OVMF".into(),
        "/usr/share/edk2".into(),
        "/usr/share/AAVMF".into(),
        "/usr/share/seabios".into(),
        "/usr/share/horcrux".into(),
    ]
}
fn d_socket_roots() -> Vec<PathBuf> {
    vec![
        "/var/lib/horcrux/vms".into(),
        "/run/horcrux".into(),
        "/var/run/horcrux".into(),
    ]
}
fn d_devices() -> Vec<String> {
    [
        "/dev/kvm",
        "/dev/net/tun",
        "/dev/vhost-net",
        "/dev/vfio/*",
        "/dev/vhost-vsock",
        "/dev/zvol/**",
        "/dev/mapper/*",
        "/dev/bus/usb/*/*",
        "/dev/dri/*",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}
fn d_ingest_roots() -> Vec<PathBuf> {
    vec!["/var/lib/horcrux/pentest-images".into()]
}
fn d_lxc_paths() -> Vec<PathBuf> {
    vec!["/var/lib/lxc".into()]
}
fn d_vxlan_devices() -> Vec<String> {
    vec!["*".into()]
}
fn d_integrity_dir() -> PathBuf {
    PathBuf::from("/var/lib/horcrux/security/aide")
}
fn d_true() -> bool {
    true
}
fn d_nft() -> Vec<String> {
    vec!["horcrux".into(), "horcrux_*".into(), "hx_policy".into()]
}
fn d_qemu() -> Vec<PathBuf> {
    ["x86_64", "aarch64", "riscv64", "ppc64", "s390x", "i386"]
        .iter()
        .map(|a| PathBuf::from(format!("/usr/bin/qemu-system-{a}")))
        .collect()
}

/// The checked policy plus the facts about the accounts it names.
#[derive(Debug, Clone)]
pub struct Policy {
    pub engine: EnginePolicy,
    pub interface_addresses: Vec<String>,
    pub scan_roots: Vec<PathBuf>,
    pub services: Vec<crate::proto::ServiceUnit>,
    pub allow_reboot: bool,
    pub audit: bool,
    pub boot_environments: bool,
    pub log_maintenance: bool,
    pub integrity_dir: PathBuf,
    pub allow_role_migrate: bool,
    pub libvirt_cleanup: bool,
    pub smart_control: bool,
    pub directory_domains: Vec<String>,
    pub socket: PathBuf,
    pub sidecar_dir: PathBuf,
    pub run_dir: PathBuf,
    pub rw_roots: Vec<PathBuf>,
    pub ro_roots: Vec<PathBuf>,
    pub socket_roots: Vec<PathBuf>,
    pub devices: Vec<String>,
    pub qemu_binaries: Vec<PathBuf>,
    pub nft_tables: Vec<String>,
    pub modules: Vec<String>,
    pub zfs_roots: Vec<String>,
    pub adopt_sources: Vec<String>,
    pub ceph_pools: Vec<String>,
    pub ceph_conf: Option<PathBuf>,
    pub ceph_id: Option<String>,
    pub ceph_keyring: Option<PathBuf>,
    pub ceph_admin: bool,
    pub ceph_osd_devices: Vec<String>,
    pub disk_owner: DiskOwnerMode,
    pub mount_roots: Vec<PathBuf>,
    pub mount_servers: Vec<String>,
    pub lvm_vgs: Vec<String>,
    pub iscsi_portals: Vec<String>,
    pub iscsi_iqns: Vec<String>,
    pub iscsi_targets: Vec<String>,
    pub iscsi_target_roots: Vec<PathBuf>,
    pub nvme_hosts: Vec<String>,
    pub nvme_subsystems: Vec<String>,
    pub san_multipath: bool,
    pub san_vgs: Vec<String>,
    pub san_devices: Vec<String>,
    pub pool_devices: Vec<String>,
    pub ovs_bridges: Vec<String>,
    pub vxlan_devices: Vec<String>,
    pub sdn_bridges: Vec<String>,
    pub ingest_roots: Vec<PathBuf>,
    pub lxc_paths: Vec<PathBuf>,
    pub backup_roots: Vec<PathBuf>,
    pub dhcp_roots: Vec<PathBuf>,
    pub mgmt_tool: PathBuf,
    pub netguard_tool: PathBuf,
    pub falco_binaries: Vec<PathBuf>,
    pub falco_plugin_dirs: Vec<PathBuf>,
    pub falco_rules_dirs: Vec<PathBuf>,
    pub falco_dir: PathBuf,
    pub move_roots: Vec<PathBuf>,
    pub crypt_roots: Vec<PathBuf>,
    pub crypt_mountpoints: Vec<PathBuf>,
    pub crypt_datasets: Vec<String>,
    pub crypt_key_files: Vec<PathBuf>,
    pub nas: crate::nas_policy::NasPolicy,
    /// uids that may connect (the API account, and root).
    pub callers: Vec<u32>,
    /// uid and gid sockets and logs handed to the API belong to.
    pub api: Option<(u32, u32)>,
    /// Accounts whose write access to a directory makes a path unsafe (a rename between check and use).
    pub untrusted: Vec<u32>,
}

#[derive(Debug)]
pub struct PolicyError(pub String);
impl std::fmt::Display for PolicyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for PolicyError {}

fn secure_file(p: &Path, trusted: u32) -> Result<(), PolicyError> {
    use std::os::unix::fs::MetadataExt;
    for q in [p, p.parent().unwrap_or(Path::new("/"))] {
        let m = std::fs::symlink_metadata(q)
            .map_err(|e| PolicyError(format!("{}: {e}", q.display())))?;
        if m.uid() != trusted || m.mode() & 0o022 != 0 {
            return Err(PolicyError(format!(
                "{} must belong to uid {trusted} and not be writable by group or others",
                q.display()
            )));
        }
    }
    Ok(())
}

impl Policy {
    /// Load and check the file. `trusted_uid` is the uid the file must belong to: 0 in production.
    pub fn load(path: &Path, trusted_uid: u32) -> Result<Policy, PolicyError> {
        secure_file(path, trusted_uid)?;
        let text = std::fs::read_to_string(path)
            .map_err(|e| PolicyError(format!("{}: {e}", path.display())))?;
        let f: PolicyFile =
            toml::from_str(&text).map_err(|e| PolicyError(format!("{}: {e}", path.display())))?;
        let user = nix::unistd::User::from_name(&f.api_user)
            .map_err(|e| PolicyError(format!("api_user: {e}")))?
            .ok_or_else(|| PolicyError(format!("api_user {:?} does not exist", f.api_user)))?;
        let api = (user.uid.as_raw(), user.gid.as_raw());
        let mut p = Policy::from_file(f);
        p.callers = vec![api.0, 0];
        p.untrusted = vec![api.0];
        p.api = Some(api);
        for c in &p.ceph_pools {
            if crate::proto::RbdPoolPath::new(c).is_err() || c.contains('/') {
                return Err(PolicyError(format!("ceph_pools: {c:?} is not a pool name")));
            }
        }
        for f in p.ceph_conf.iter().chain(&p.ceph_keyring) {
            if !f.is_absolute()
                || f.components()
                    .any(|c| matches!(c, std::path::Component::ParentDir))
            {
                return Err(PolicyError(format!(
                    "{} is not a plain absolute path",
                    f.display()
                )));
            }
        }
        if let Some(i) = &p.ceph_id {
            if crate::proto::RbdName::new(i).is_err() {
                return Err(PolicyError(format!("ceph_id: {i:?} is not a cephx id")));
            }
        }
        for r in &p.zfs_roots {
            if !crate::proto::zfs_name_ok(r) {
                return Err(PolicyError(format!(
                    "zfs_roots: {r:?} is not a dataset name"
                )));
            }
        }
        for r in &p.adopt_sources {
            if !crate::proto::zfs_name_ok(r) {
                return Err(PolicyError(format!(
                    "adopt_sources: {r:?} is not a dataset name"
                )));
            }
        }
        for v in &p.lvm_vgs {
            if crate::proto::VgName::new(v).is_err() {
                return Err(PolicyError(format!(
                    "lvm_vgs: {v:?} is not a volume group name"
                )));
            }
        }
        for r in &p.nas.roots {
            if let Some(why) = crate::nas_policy::NasPolicy::bad_root(r) {
                return Err(PolicyError(format!("nas.roots: {why}")));
            }
        }
        // a root-owned allow list that names a missing directory is a typo, not a reason to start without it
        for r in p
            .rw_roots
            .iter()
            .chain(&p.ro_roots)
            .chain(&p.socket_roots)
            .chain(&p.scan_roots)
            .chain(&p.mount_roots)
            .chain(&p.iscsi_target_roots)
            .chain(&p.backup_roots)
            .chain(&p.dhcp_roots)
            .chain(&p.falco_binaries)
            .chain(&p.falco_plugin_dirs)
            .chain(&p.falco_rules_dirs)
            .chain(&p.move_roots)
            .chain(&p.crypt_roots)
            .chain(&p.crypt_mountpoints)
            .chain(&p.crypt_key_files)
            .chain(std::iter::once(&p.falco_dir))
            .chain([&p.mgmt_tool, &p.netguard_tool])
            .chain(std::iter::once(&p.integrity_dir))
        {
            if !r.is_absolute()
                || r.components()
                    .any(|c| matches!(c, std::path::Component::ParentDir))
            {
                return Err(PolicyError(format!(
                    "root {} is not a plain absolute path",
                    r.display()
                )));
            }
        }
        Ok(p)
    }

    fn from_file(f: PolicyFile) -> Policy {
        Policy {
            engine: f.engine,
            socket: f.socket,
            sidecar_dir: f.sidecar_dir,
            run_dir: f.run_dir,
            rw_roots: f.rw_roots,
            ro_roots: f.ro_roots,
            socket_roots: f.socket_roots,
            devices: f.devices,
            qemu_binaries: f.qemu_binaries,
            nft_tables: f.nft_tables,
            modules: f.modules,
            zfs_roots: f.zfs_roots,
            adopt_sources: f.adopt_sources,
            ceph_pools: f.ceph_pools,
            ceph_conf: f.ceph_conf,
            ceph_id: f.ceph_id,
            ceph_keyring: f.ceph_keyring,
            ceph_admin: f.ceph_admin,
            ceph_osd_devices: f.ceph_osd_devices,
            disk_owner: f.disk_owner,
            mount_roots: f.mount_roots,
            mount_servers: f.mount_servers,
            lvm_vgs: f.lvm_vgs,
            iscsi_portals: f.iscsi_portals,
            iscsi_iqns: f.iscsi_iqns,
            iscsi_targets: f.iscsi_targets,
            iscsi_target_roots: f.iscsi_target_roots,
            nvme_hosts: f.nvme_hosts,
            nvme_subsystems: f.nvme_subsystems,
            san_multipath: f.san_multipath,
            san_vgs: f.san_vgs,
            san_devices: f.san_devices,
            pool_devices: f.pool_devices,
            scan_roots: f.scan_roots,
            interface_addresses: f.interface_addresses,
            services: f.services,
            allow_reboot: f.allow_reboot,
            audit: f.audit,
            boot_environments: f.boot_environments,
            log_maintenance: f.log_maintenance,
            integrity_dir: f.integrity_dir,
            allow_role_migrate: f.allow_role_migrate,
            libvirt_cleanup: f.libvirt_cleanup,
            smart_control: f.smart_control,
            directory_domains: f.directory_domains,
            ovs_bridges: f.ovs_bridges,
            vxlan_devices: f.vxlan_devices,
            sdn_bridges: f.sdn_bridges,
            ingest_roots: f.ingest_roots,
            lxc_paths: f.lxc_paths,
            backup_roots: f.backup_roots,
            dhcp_roots: f.dhcp_roots,
            mgmt_tool: f.mgmt_tool,
            netguard_tool: f.netguard_tool,
            falco_binaries: f.falco_binaries,
            falco_plugin_dirs: f.falco_plugin_dirs,
            falco_rules_dirs: f.falco_rules_dirs,
            falco_dir: f.falco_dir,
            move_roots: f.move_roots,
            crypt_roots: f.crypt_roots,
            crypt_mountpoints: f.crypt_mountpoints,
            crypt_datasets: f.crypt_datasets,
            crypt_key_files: f.crypt_key_files,
            nas: f.nas,
            callers: vec![0],
            api: None,
            untrusted: vec![],
        }
    }

    /// For the in-process (direct) mode of a root API and for tests: the node's own defaults, no caller check.
    pub fn builtin() -> Policy {
        let f: PolicyFile = toml::from_str("api_user = \"root\"").expect("defaults parse");
        Policy::from_file(f)
    }
}

/// `*` within a component, `**` for any number of components.
pub fn glob_match(pattern: &str, path: &str) -> bool {
    fn go(p: &[&str], s: &[&str]) -> bool {
        match (p.first(), s.first()) {
            (None, None) => true,
            (Some(&"**"), _) => (1..=s.len()).any(|k| go(&p[1..], &s[k..])),
            (Some(a), Some(b)) => comp(a, b) && go(&p[1..], &s[1..]),
            _ => false,
        }
    }
    fn comp(p: &str, s: &str) -> bool {
        match p.split_once('*') {
            None => p == s,
            Some((pre, post)) => {
                s.len() >= pre.len() + post.len() && s.starts_with(pre) && s.ends_with(post)
            }
        }
    }
    let p: Vec<&str> = pattern.split('/').collect();
    let s: Vec<&str> = path.split('/').collect();
    go(&p, &s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs() {
        assert!(glob_match("/dev/kvm", "/dev/kvm"));
        assert!(!glob_match("/dev/kvm", "/dev/kvm2"));
        assert!(glob_match("/dev/vfio/*", "/dev/vfio/12"));
        assert!(!glob_match("/dev/vfio/*", "/dev/vfio/12/x"));
        assert!(!glob_match("/dev/vfio/*", "/dev/vfio"));
        assert!(glob_match("/dev/zvol/**", "/dev/zvol/tank/hx/vm-1-disk0"));
        assert!(glob_match("/dev/zvol/**", "/dev/zvol/tank"));
        assert!(!glob_match("/dev/zvol/**", "/dev/zvol"));
        assert!(!glob_match("/dev/zvol/**", "/dev/sda"));
        assert!(glob_match("/dev/bus/usb/*/*", "/dev/bus/usb/001/004"));
        assert!(!glob_match("/dev/bus/usb/*/*", "/dev/bus/usb/001"));
    }

    #[test]
    fn the_policy_file_must_be_root_owned_and_closed() {
        let d = tempfile::tempdir().unwrap();
        let me = nix::unistd::geteuid().as_raw();
        let f = d.path().join("policy.toml");
        std::fs::write(&f, "api_user = \"root\"\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(Policy::load(&f, me).is_ok());
        // wrong owner
        assert!(Policy::load(&f, me + 1).is_err());
        // group-writable file
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o664)).unwrap();
        assert!(Policy::load(&f, me).is_err());
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o644)).unwrap();
        // world-writable directory
        std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(Policy::load(&f, me).is_err());
        std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        // unknown key
        std::fs::write(&f, "api_user = \"root\"\nrun_everything = true\n").unwrap();
        assert!(Policy::load(&f, me).is_err());
        // unknown account
        std::fs::write(&f, "api_user = \"no-such-account-hx\"\n").unwrap();
        assert!(Policy::load(&f, me).is_err());
    }
}
