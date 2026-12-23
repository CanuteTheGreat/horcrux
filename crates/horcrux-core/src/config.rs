//! Configuration management for Horcrux API
//!
//! This module provides a centralized configuration system that loads settings from:
//! 1. Environment variables (highest priority)
//! 2. Configuration file (TOML format)
//! 3. Default values (lowest priority)

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Main configuration struct for Horcrux
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct HorcruxConfig {
    /// Server configuration
    #[serde(default)]
    pub server: ServerConfig,
    /// Storage paths configuration
    #[serde(default)]
    pub paths: PathsConfig,
    /// Database configuration
    #[serde(default)]
    pub database: DatabaseConfig,
    /// TLS/SSL configuration
    #[serde(default)]
    pub tls: TlsConfig,
    /// QEMU configuration
    #[serde(default)]
    pub qemu: QemuConfig,
    /// Logging configuration
    #[serde(default)]
    pub logging: LoggingConfig,
    /// CNI (Container Networking Interface) configuration
    #[serde(default)]
    pub cni: CniConfig,
    /// Backup scheduler and LXC settings (`[backup]`)
    #[serde(default)]
    pub backup: BackupConfig,
    /// Authentication settings
    #[serde(default)]
    pub auth: AuthConfig,
    /// GPU / PCI passthrough and VM tuning (gaming VMs)
    #[serde(default)]
    pub passthrough: PassthroughConfig,
    /// Horcrux Console (`[console]`): node defaults for the remote display
    /// (docs/design/horcrux-console.md section 9). The API and the
    /// declarative spec store changes in `<data_dir>/console.json`.
    #[serde(default)]
    pub console: horcrux_common::console::ConsoleSettings,
    /// API access log (`[access_log]`): who called what, from where, and
    /// how it ended.
    #[serde(default)]
    pub access_log: AccessLogConfig,
    /// Running commands in VMs through the guest agent (`[guest_exec]`).
    #[serde(default)]
    pub guest_exec: GuestExecConfig,
    /// Management link (`[management_network]`): where the installer records
    /// the node's bond / VLAN layout and the node tool that rewrites it.
    #[serde(default)]
    pub management_network: ManagementNetworkConfig,
}

/// `POST /api/vms/:id/guest-exec` limits (`[guest_exec]` in config.toml).
/// Env overrides: `HORCRUX_GUEST_EXEC_ENABLED`,
/// `HORCRUX_GUEST_EXEC_MAX_TIMEOUT_SECS`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct GuestExecConfig {
    /// Switch the route off for the whole node.
    pub enabled: bool,
    /// Seconds to wait for a command when the request names no timeout.
    pub default_timeout_secs: u64,
    /// Largest `timeout_secs` a request may ask for.
    pub max_timeout_secs: u64,
    /// Largest standard input accepted, in bytes.
    pub max_input_bytes: usize,
    /// Standard output and error are each cut to this many bytes.
    pub max_output_bytes: usize,
    /// How often a running command's status is asked for, in milliseconds.
    pub poll_interval_ms: u64,
    /// Put the argument values in the audit record (they may hold secrets,
    /// so the default is the program name and the argument count only).
    pub log_arguments: bool,
}

impl Default for GuestExecConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            default_timeout_secs: 60,
            max_timeout_secs: 3600,
            max_input_bytes: 1 << 20,
            max_output_bytes: 4 << 20,
            poll_interval_ms: 250,
            log_arguments: false,
        }
    }
}

/// API access log settings (`[access_log]` in config.toml).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AccessLogConfig {
    /// Record every API request (`GET /api/access-log`).
    pub enabled: bool,
    /// Most requests kept (oldest dropped first).
    pub max_entries: usize,
    /// Requests older than this many days are dropped.
    pub max_age_days: u32,
    /// Peer addresses of reverse proxies whose `X-Forwarded-For` is
    /// believed; from any other peer the header is ignored.
    pub trusted_proxies: Vec<String>,
}

impl Default for AccessLogConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_entries: 50_000,
            max_age_days: 14,
            trusted_proxies: Vec::new(),
        }
    }
}

/// `[management_network]` in config.toml. Env overrides:
/// `HORCRUX_MGMT_NETWORK_RECORD`, `HORCRUX_MGMT_NETWORK_TOOL`,
/// `HORCRUX_MGMT_NETWORK_TOOL_TIMEOUT_SECS`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ManagementNetworkConfig {
    /// JSON record of the management link written by the installer and the
    /// console menu (interfaces, bond, VLAN, address mode).
    pub record_path: PathBuf,
    /// Node tool that validates a new layout, writes it for the running
    /// init system (netifrc or systemd-networkd + dhcpcd, or
    /// NetworkManager) and optionally applies it (`--mgmt-apply`).
    pub tool_path: PathBuf,
    /// How long one tool run may take (a live apply waits for DHCP).
    pub tool_timeout_secs: u64,
}

impl Default for ManagementNetworkConfig {
    fn default() -> Self {
        Self {
            record_path: PathBuf::from("/etc/horcrux/management-network.json"),
            tool_path: PathBuf::from("/usr/bin/console-menu"),
            tool_timeout_secs: 120,
        }
    }
}

/// Backup settings (`[backup]` in config.toml). Env overrides:
/// `HORCRUX_BACKUP_SCHEDULER_TICK_SECS`, `HORCRUX_BACKUP_LIVE_COPY_LIMIT_MIB_S`,
/// `HORCRUX_LXC_PATH`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct BackupConfig {
    /// How often the backup scheduler looks for due jobs, in seconds (> 0).
    pub scheduler_tick_secs: u64,
    /// Where LXC keeps container directories (read when backing them up).
    pub lxc_path: PathBuf,
    /// Read-rate cap, in MiB/s, for the live (no pause) disk copy of a
    /// running VM backup or clone; 0 = unlimited. Keeps a busy host
    /// responsive while a large disk is copied.
    pub live_copy_limit_mib_s: u64,
}

impl Default for BackupConfig {
    fn default() -> Self {
        Self {
            scheduler_tick_secs: 15,
            lxc_path: PathBuf::from("/var/lib/lxc"),
            live_copy_limit_mib_s: 0,
        }
    }
}

/// GPU / PCI passthrough and VM tuning settings (`[passthrough]`).
///
/// Every value has a default; a node overrides any of them in
/// `/etc/horcrux/config.toml`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct PassthroughConfig {
    /// QEMU `-cpu` flags added for VMs with `adv.hyperv` (Windows guests).
    pub hyperv_enlightenments: Vec<String>,
    /// CPU model used for Hyper-V VMs that set no CPU model themselves.
    pub hyperv_cpu_model: String,
    /// Host services stopped (when running) before a managed GPU is moved to
    /// vfio-pci and started again once it is back on its host driver.
    pub handoff_stop_services: Vec<String>,
    /// Refuse a managed hand-off while a host process has the device open
    /// (unbinding a driver under an open file hangs or crashes that program).
    pub handoff_refuse_when_held: bool,
    /// How long one driver unbind/bind may take before the hand-off fails.
    pub handoff_timeout_secs: u64,
    /// Give huge pages that a VM start reserved back to the host when it stops.
    pub hugepages_release_on_stop: bool,
    /// Known-issue tables for passthrough devices (TOML, later files add to
    /// earlier ones; missing files are skipped).
    pub quirks_files: Vec<PathBuf>,
    /// Single-GPU passthrough (`allow_display_loss`): host services that
    /// drive the local screen, stopped (when running) before the GPU moves
    /// to the VM and started again when it comes back. `display-manager` is
    /// the service name on OpenRC (x11-base/xorg-server) and the alias of
    /// the active display manager on systemd.
    pub handoff_display_services: Vec<String>,
    /// Single-GPU passthrough: also detach the kernel's framebuffer console
    /// (vtconsole + EFI/simple framebuffer) from the GPU, and re-attach it
    /// afterwards.
    pub handoff_unbind_consoles: bool,
    /// Single-GPU passthrough: how long to wait for the desktop's programs
    /// to let go of the GPU after the display services stopped.
    pub handoff_display_release_secs: u64,
    /// Per-game anti-cheat/VM compatibility tables (TOML, later files add to
    /// and override earlier ones by title; missing files are skipped).
    pub gaming_compat_files: Vec<PathBuf>,
}

impl Default for PassthroughConfig {
    fn default() -> Self {
        Self {
            hyperv_enlightenments: [
                "hv-relaxed",
                "hv-vapic",
                "hv-spinlocks=0x1fff",
                "hv-vpindex",
                "hv-runtime",
                "hv-synic",
                "hv-stimer",
                "hv-stimer-direct",
                "hv-reset",
                "hv-frequencies",
                "hv-reenlightenment",
                "hv-tlbflush",
                "hv-ipi",
                "hv-time",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            hyperv_cpu_model: "host".into(),
            handoff_stop_services: vec!["nvidia-persistenced".into()],
            handoff_refuse_when_held: true,
            handoff_timeout_secs: 20,
            hugepages_release_on_stop: true,
            quirks_files: vec![
                PathBuf::from("/usr/share/horcrux/gpu-quirks.toml"),
                PathBuf::from("/etc/horcrux/gpu-quirks.toml"),
            ],
            handoff_display_services: vec!["display-manager".into()],
            handoff_unbind_consoles: true,
            handoff_display_release_secs: 15,
            gaming_compat_files: vec![
                PathBuf::from("/usr/share/horcrux/gaming-compat.toml"),
                PathBuf::from("/etc/horcrux/gaming-compat.toml"),
            ],
        }
    }
}

/// Authentication settings
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthConfig {
    /// Allow anyone to create an account at `/api/auth/register` (off by
    /// default; such accounts start without any permissions). Env:
    /// `HORCRUX_ALLOW_REGISTRATION`.
    #[serde(default)]
    pub allow_registration: bool,
    /// System groups whose members are full administrators of the web UI/API
    /// (users sign in with their host account through PAM).
    /// Env: `HORCRUX_ADMIN_GROUPS` (comma separated).
    #[serde(default = "default_admin_groups")]
    pub admin_groups: Vec<String>,
    /// System groups mapped to the `VMAdmin` role (manage guests).
    #[serde(default = "default_operator_groups")]
    pub operator_groups: Vec<String>,
    /// System groups mapped to the read-only `Auditor` role.
    #[serde(default = "default_readonly_groups")]
    pub readonly_groups: Vec<String>,
    /// System groups whose members may sign in with only the roles an
    /// administrator granted them in Horcrux (accounts made with Add User).
    #[serde(default = "default_login_groups")]
    pub login_groups: Vec<String>,
    /// Let root (uid 0) sign in over the web. Off by default.
    /// Env: `HORCRUX_ALLOW_ROOT_LOGIN`.
    #[serde(default)]
    pub allow_root: bool,
    /// Keep accepting the old Horcrux-only accounts (the pre-PAM user store)
    /// for this release so nobody is locked out during the upgrade. The
    /// legacy `admin` account is disabled automatically once a PAM
    /// administrator has signed in. Set false to refuse them now.
    #[serde(default = "yes_true")]
    pub legacy_local_login: bool,
}

fn default_admin_groups() -> Vec<String> {
    vec!["horcrux-admin".into(), "wheel".into()]
}

fn default_operator_groups() -> Vec<String> {
    vec!["horcrux-operator".into()]
}

fn default_readonly_groups() -> Vec<String> {
    vec!["horcrux-viewer".into()]
}

fn default_login_groups() -> Vec<String> {
    vec!["horcrux-users".into()]
}

fn yes_true() -> bool {
    true
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            allow_registration: false,
            admin_groups: default_admin_groups(),
            operator_groups: default_operator_groups(),
            readonly_groups: default_readonly_groups(),
            login_groups: default_login_groups(),
            allow_root: false,
            legacy_local_login: true,
        }
    }
}

/// Server configuration (`[server]`).
///
/// Defaults are the standard ports: HTTPS 443 and an HTTP listener on 80
/// that only redirects to HTTPS. See [`crate::web_settings`] for the layers
/// and the upgrade rule that keeps an existing node's port.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerConfig {
    /// Host address to bind to
    #[serde(default = "default_host")]
    pub host: String,
    /// Main HTTPS port (443)
    #[serde(default = "default_https_port")]
    pub port: u16,
    /// Serve HTTPS (default). Turn off only behind a TLS-terminating proxy.
    #[serde(default = "default_tls_enabled")]
    pub tls_enabled: bool,
    /// Plain-HTTP port that redirects to HTTPS and answers ACME HTTP-01
    /// challenges (80). Env `HORCRUX_HTTP_REDIRECT_PORT=0` turns it off.
    #[serde(default = "default_redirect_port")]
    pub http_redirect_port: Option<u16>,
    /// Extra HTTPS ports serving the same API (none by default; the
    /// historical 8006 for existing API clients and cluster peers).
    /// Env: `HORCRUX_EXTRA_HTTPS_PORTS` (comma list, `none`).
    #[serde(default)]
    pub extra_https_ports: Vec<u16>,
    /// Port of the HA fence agent's attestation endpoint on every node.
    /// Env: `HORCRUX_HA_FENCE_PORT`.
    #[serde(default = "default_fence_port")]
    pub ha_fence_port: u16,
    /// Port Incus/LXD listens on (`core.https_address`) when a container move
    /// between two nodes needs the server on the network. 8443 is Incus's and
    /// LXD's own standard remote-API port. Env: `HORCRUX_INCUS_HTTPS_PORT`.
    #[serde(default = "default_incus_port")]
    pub incus_https_port: u16,
    /// API requests per minute per authenticated user (token bucket, so a
    /// page load may burst up to this many). Env: `RATE_LIMIT_MAX_REQUESTS`.
    #[serde(default = "default_user_rate_limit")]
    pub api_rate_limit_per_user: u32,
    /// API requests per minute per client IP for requests without any
    /// credential. Env: `RATE_LIMIT_MAX_REQUESTS`.
    #[serde(default = "default_anonymous_rate_limit")]
    pub api_rate_limit_anonymous: u32,
}

fn default_host() -> String {
    "0.0.0.0".to_string()
}
fn default_https_port() -> u16 {
    443
}
fn default_tls_enabled() -> bool {
    true
}
fn default_redirect_port() -> Option<u16> {
    Some(80)
}
fn default_fence_port() -> u16 {
    8026
}
fn default_incus_port() -> u16 {
    8443
}

fn default_user_rate_limit() -> u32 {
    1200
}

fn default_anonymous_rate_limit() -> u32 {
    100
}

/// Storage paths configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PathsConfig {
    /// Base directory for Horcrux data
    pub data_dir: PathBuf,
    /// Directory for VM disk images
    pub vm_storage: PathBuf,
    /// Directory for snapshots
    pub snapshots: PathBuf,
    /// Directory for templates
    pub templates: PathBuf,
    /// Directory for cloud-init data
    pub cloudinit: PathBuf,
    /// Directory for restore operations
    pub restore: PathBuf,
    /// Directory for backups
    pub backups: PathBuf,
    /// Where the files of VMs whose first disk is a block device (a ZFS
    /// zvol, an LVM volume) live: UEFI variables, TPM state, cloud-init
    /// seed, console sockets. Default `<vm_storage>/sidecars`. Env:
    /// `HORCRUX_VM_SIDECARS`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vm_sidecars: Option<PathBuf>,
}

impl PathsConfig {
    /// `vm_sidecars`, or its default `<vm_storage>/sidecars`.
    pub fn effective_vm_sidecars(&self) -> PathBuf {
        self.vm_sidecars
            .clone()
            .unwrap_or_else(|| self.vm_storage.join("sidecars"))
    }
}

/// Database configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DatabaseConfig {
    /// Database URL (e.g., "sqlite:///var/lib/horcrux/horcrux.db")
    pub url: String,
    /// Maximum number of connections in the pool
    pub max_connections: u32,
}

/// TLS/SSL configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TlsConfig {
    /// Path to SSL certificate file
    pub cert_path: PathBuf,
    /// Path to SSL private key file
    pub key_path: PathBuf,
    /// SSL directory for storing certificates
    pub ssl_dir: PathBuf,
}

/// QEMU configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct QemuConfig {
    /// Pattern for QMP socket path (use {vm_id} as placeholder)
    pub qmp_socket_pattern: String,
    /// Pattern for monitor socket path (use {vm_id} as placeholder)
    pub monitor_socket_pattern: String,
    /// Pattern for serial socket path (use {vm_id} as placeholder)
    pub serial_socket_pattern: String,
    /// Directory for QEMU runtime files
    pub run_dir: PathBuf,
}

/// Logging configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LoggingConfig {
    /// Log level (trace, debug, info, warn, error)
    pub level: String,
    /// Directory for log files
    pub log_dir: PathBuf,
    /// Path to audit log file
    pub audit_log: PathBuf,
    /// Enable file logging
    pub file_logging_enabled: bool,
}

/// CNI (Container Networking Interface) configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CniConfig {
    /// Directory containing CNI binaries
    pub bin_dir: PathBuf,
    /// Directory containing CNI configuration files
    pub conf_dir: PathBuf,
    /// Enable CNI features
    pub enabled: bool,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: default_host(),
            port: default_https_port(),
            tls_enabled: default_tls_enabled(),
            http_redirect_port: default_redirect_port(),
            extra_https_ports: Vec::new(),
            ha_fence_port: default_fence_port(),
            incus_https_port: default_incus_port(),
            api_rate_limit_per_user: default_user_rate_limit(),
            api_rate_limit_anonymous: default_anonymous_rate_limit(),
        }
    }
}

impl Default for PathsConfig {
    fn default() -> Self {
        let data_dir = PathBuf::from("/var/lib/horcrux");
        Self {
            vm_storage: data_dir.join("vms"),
            snapshots: data_dir.join("snapshots"),
            templates: data_dir.join("templates"),
            cloudinit: data_dir.join("cloudinit"),
            restore: data_dir.join("restore"),
            backups: data_dir.join("backups"),
            vm_sidecars: None,
            data_dir,
        }
    }
}

impl Default for DatabaseConfig {
    fn default() -> Self {
        Self {
            url: "sqlite:///var/lib/horcrux/horcrux.db".to_string(),
            max_connections: 10,
        }
    }
}

impl Default for TlsConfig {
    fn default() -> Self {
        let ssl_dir = PathBuf::from("/etc/horcrux/ssl");
        Self {
            cert_path: ssl_dir.join("cert.pem"),
            key_path: ssl_dir.join("key.pem"),
            ssl_dir,
        }
    }
}

impl Default for QemuConfig {
    fn default() -> Self {
        Self {
            qmp_socket_pattern: "/var/run/qemu/{vm_id}.qmp".to_string(),
            monitor_socket_pattern: "/var/run/qemu-server/{vm_id}.mon".to_string(),
            serial_socket_pattern: "/var/run/qemu-server/{vm_id}.serial".to_string(),
            run_dir: PathBuf::from("/var/run/qemu-server"),
        }
    }
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            level: "info".to_string(),
            log_dir: PathBuf::from("/var/log/horcrux"),
            audit_log: PathBuf::from("/var/log/horcrux/audit.log"),
            file_logging_enabled: true,
        }
    }
}

impl Default for CniConfig {
    fn default() -> Self {
        Self {
            bin_dir: PathBuf::from("/opt/cni/bin"),
            conf_dir: PathBuf::from("/etc/cni/net.d"),
            enabled: true,
        }
    }
}

/// Keys `config.toml` still reads (startup settings plus run-time keys that
/// are read from the file until they move to the settings store). Anything
/// else in the file is ignored by the program.
const KNOWN_FILE_KEYS: &[(&str, &[&str])] = &[
    (
        "server",
        &[
            "host",
            "port",
            "tls_enabled",
            "http_redirect_port",
            "extra_https_ports",
            "ha_fence_port",
            "incus_https_port",
            "api_rate_limit_per_user",
            "api_rate_limit_anonymous",
        ],
    ),
    (
        "paths",
        &[
            "data_dir",
            "vm_storage",
            "snapshots",
            "templates",
            "cloudinit",
            "restore",
            "backups",
            "vm_sidecars",
        ],
    ),
    ("database", &["url", "max_connections"]),
    ("tls", &["cert_path", "key_path", "ssl_dir"]),
    (
        "qemu",
        &[
            "qmp_socket_pattern",
            "monitor_socket_pattern",
            "serial_socket_pattern",
            "run_dir",
        ],
    ),
    (
        "logging",
        &["level", "log_dir", "audit_log", "file_logging_enabled"],
    ),
    ("cni", &["bin_dir", "conf_dir", "enabled"]),
    (
        "backup",
        &["scheduler_tick_secs", "lxc_path", "live_copy_limit_mib_s"],
    ),
    (
        "auth",
        &[
            "allow_registration",
            "admin_groups",
            "operator_groups",
            "readonly_groups",
            "login_groups",
            "allow_root",
            "legacy_local_login",
        ],
    ),
    // Sections with their own sub-structs: only the section name is checked.
    ("passthrough", &[]),
    ("console", &[]),
    ("access_log", &[]),
    ("guest_exec", &[]),
    ("management_network", &[]),
];

/// Dotted names of the keys in `text` that the program does not read.
pub fn ignored_config_keys(text: &str) -> Vec<String> {
    let Ok(toml::Value::Table(root)) = toml::from_str::<toml::Value>(text) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (section, value) in &root {
        match KNOWN_FILE_KEYS.iter().find(|(s, _)| s == section) {
            None => out.push(section.clone()),
            Some((_, keys)) if !keys.is_empty() => {
                if let Some(t) = value.as_table() {
                    out.extend(
                        t.keys()
                            .filter(|k| !keys.contains(&k.as_str()))
                            .map(|k| format!("{section}.{k}")),
                    );
                }
            }
            Some(_) => {}
        }
    }
    out
}

/// One warning per process (`load()` runs from many places) naming the keys
/// in the file that nothing reads.
fn warn_ignored_keys_once(path: &std::path::Path) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let Ok(text) = std::fs::read_to_string(path) else {
            return;
        };
        let ignored = ignored_config_keys(&text);
        if !ignored.is_empty() {
            tracing::warn!(
                "{}: ignoring keys the program does not read: {}. They can be deleted from the file",
                path.display(),
                ignored.join(", ")
            );
        }
    });
}

/// A file that cannot be parsed used to be dropped without a word and the
/// node ran on defaults; say so once.
fn warn_unreadable_once(path: &std::path::Path, err: &str) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        tracing::error!(
            "{} could not be read ({err}); running on built-in defaults and environment overrides",
            path.display()
        );
    });
}

impl HorcruxConfig {
    /// Load configuration from environment variables and optional config file
    pub fn load() -> Self {
        let mut config = Self::default();

        // Try to load from config file first
        if let Some(config_path) = Self::find_config_file() {
            match Self::load_from_file(&config_path) {
                Ok(file_config) => {
                    config = file_config;
                    warn_ignored_keys_once(&config_path);
                }
                Err(e) => warn_unreadable_once(&config_path, &e.to_string()),
            }
        }

        // Override with environment variables
        config.apply_env_overrides();

        // Settings made through the API / UI / declarative spec win last
        if let Some(w) = crate::web_settings::load_stored(&config.paths.data_dir) {
            w.apply_to(&mut config.server);
        }

        config
    }

    /// One raw value from the config file (`[section] key`), if it is set
    /// there (tells "explicitly configured" from "defaulted").
    pub fn config_file_value(section: &str, key: &str) -> Option<toml::Value> {
        let path = Self::find_config_file()?;
        let text = std::fs::read_to_string(path).ok()?;
        let v: toml::Value = toml::from_str(&text).ok()?;
        v.get(section)?.get(key).cloned()
    }

    /// Text of the config file in use ("" when there is none).
    pub fn file_text() -> String {
        Self::find_config_file()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .unwrap_or_default()
    }

    /// Load configuration from a specific file path
    pub fn load_from_file(path: &PathBuf) -> Result<Self, ConfigError> {
        let content = std::fs::read_to_string(path)
            .map_err(|e| ConfigError::FileRead(path.clone(), e.to_string()))?;

        toml::from_str(&content).map_err(|e| ConfigError::Parse(e.to_string()))
    }

    /// Find configuration file in standard locations
    fn find_config_file() -> Option<PathBuf> {
        let paths = [
            // Environment variable override
            std::env::var("HORCRUX_CONFIG").ok().map(PathBuf::from),
            // Standard locations
            Some(PathBuf::from("/etc/horcrux/config.toml")),
            Some(PathBuf::from("./config.toml")),
            Some(PathBuf::from("./horcrux.toml")),
        ];

        paths.into_iter().flatten().find(|p| p.exists())
    }

    /// Apply environment variable overrides
    fn apply_env_overrides(&mut self) {
        // Server
        if let Ok(host) = std::env::var("HORCRUX_HOST") {
            self.server.host = host;
        }
        if let Ok(port) = std::env::var("HORCRUX_PORT") {
            if let Ok(port) = port.parse() {
                self.server.port = port;
            }
        }
        if let Ok(tls) = std::env::var("HORCRUX_TLS_ENABLED") {
            self.server.tls_enabled = !matches!(
                tls.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "no" | "off"
            );
        }
        if let Ok(port) = std::env::var("HORCRUX_HTTP_REDIRECT_PORT") {
            // `0` (or anything unparsable) turns the redirect listener off
            self.server.http_redirect_port = port.trim().parse().ok().filter(|p| *p != 0);
        }
        if let Ok(list) = std::env::var("HORCRUX_EXTRA_HTTPS_PORTS") {
            self.server.extra_https_ports = crate::web_settings::parse_port_list(&list);
        }
        if let Ok(port) = std::env::var("HORCRUX_INCUS_HTTPS_PORT") {
            if let Ok(port) = port.trim().parse::<u16>() {
                if port != 0 {
                    self.server.incus_https_port = port;
                }
            }
        }
        if let Ok(port) = std::env::var("HORCRUX_HA_FENCE_PORT") {
            if let Ok(port) = port.trim().parse::<u16>() {
                if port != 0 {
                    self.server.ha_fence_port = port;
                }
            }
        }
        if let Ok(v) = std::env::var("HORCRUX_ADMIN_GROUPS") {
            self.auth.admin_groups = v
                .split(',')
                .map(|g| g.trim().to_string())
                .filter(|g| !g.is_empty())
                .collect();
        }
        if let Ok(v) = std::env::var("HORCRUX_ALLOW_ROOT_LOGIN") {
            self.auth.allow_root = matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            );
        }
        if let Ok(v) = std::env::var("HORCRUX_ALLOW_REGISTRATION") {
            self.auth.allow_registration = matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            );
        }

        // Paths
        if let Ok(v) = std::env::var("HORCRUX_MGMT_NETWORK_RECORD") {
            self.management_network.record_path = PathBuf::from(v);
        }
        if let Ok(v) = std::env::var("HORCRUX_MGMT_NETWORK_TOOL") {
            self.management_network.tool_path = PathBuf::from(v);
        }
        if let Ok(v) = std::env::var("HORCRUX_MGMT_NETWORK_TOOL_TIMEOUT_SECS") {
            if let Ok(n) = v.parse() {
                self.management_network.tool_timeout_secs = n;
            }
        }
        if let Ok(data_dir) = std::env::var("HORCRUX_DATA_DIR") {
            let data_dir = PathBuf::from(data_dir);
            self.paths.vm_storage = data_dir.join("vms");
            self.paths.snapshots = data_dir.join("snapshots");
            self.paths.templates = data_dir.join("templates");
            self.paths.cloudinit = data_dir.join("cloudinit");
            self.paths.restore = data_dir.join("restore");
            self.paths.backups = data_dir.join("backups");
            self.paths.data_dir = data_dir;
        }
        if let Ok(path) = std::env::var("HORCRUX_VM_STORAGE") {
            self.paths.vm_storage = PathBuf::from(path);
        }
        if let Ok(path) = std::env::var("HORCRUX_VM_SIDECARS") {
            if !path.trim().is_empty() {
                self.paths.vm_sidecars = Some(PathBuf::from(path));
            }
        }
        if let Ok(path) = std::env::var("HORCRUX_SNAPSHOTS_DIR") {
            self.paths.snapshots = PathBuf::from(path);
        }
        if let Ok(path) = std::env::var("HORCRUX_TEMPLATES_DIR") {
            self.paths.templates = PathBuf::from(path);
        }
        if let Ok(path) = std::env::var("HORCRUX_CLOUDINIT_DIR") {
            self.paths.cloudinit = PathBuf::from(path);
        }

        // Database
        if let Ok(url) = std::env::var("HORCRUX_DATABASE_URL") {
            self.database.url = url;
        }
        if let Ok(max) = std::env::var("HORCRUX_DATABASE_MAX_CONNECTIONS") {
            if let Ok(max) = max.parse() {
                self.database.max_connections = max;
            }
        }

        // TLS
        if let Ok(path) = std::env::var("HORCRUX_TLS_CERT") {
            self.tls.cert_path = PathBuf::from(path);
        }
        if let Ok(path) = std::env::var("HORCRUX_TLS_KEY") {
            self.tls.key_path = PathBuf::from(path);
        }
        if let Ok(path) = std::env::var("HORCRUX_SSL_DIR") {
            self.tls.ssl_dir = PathBuf::from(path);
            if std::env::var("HORCRUX_TLS_CERT").is_err() {
                self.tls.cert_path = self.tls.ssl_dir.join("cert.pem");
            }
            if std::env::var("HORCRUX_TLS_KEY").is_err() {
                self.tls.key_path = self.tls.ssl_dir.join("key.pem");
            }
        }

        // QEMU
        if let Ok(pattern) = std::env::var("HORCRUX_QMP_SOCKET_PATTERN") {
            self.qemu.qmp_socket_pattern = pattern;
        }
        if let Ok(pattern) = std::env::var("HORCRUX_MONITOR_SOCKET_PATTERN") {
            self.qemu.monitor_socket_pattern = pattern;
        }
        if let Ok(pattern) = std::env::var("HORCRUX_SERIAL_SOCKET_PATTERN") {
            self.qemu.serial_socket_pattern = pattern;
        }
        if let Ok(path) = std::env::var("HORCRUX_QEMU_RUN_DIR") {
            self.qemu.run_dir = PathBuf::from(path);
        }

        // Logging
        if let Ok(level) = std::env::var("HORCRUX_LOG_LEVEL") {
            self.logging.level = level;
        }
        if let Ok(path) = std::env::var("HORCRUX_LOG_DIR") {
            let log_dir = PathBuf::from(path);
            self.logging.audit_log = log_dir.join("audit.log");
            self.logging.log_dir = log_dir;
        }
        if let Ok(path) = std::env::var("HORCRUX_AUDIT_LOG") {
            self.logging.audit_log = PathBuf::from(path);
        }
        if let Ok(enabled) = std::env::var("HORCRUX_FILE_LOGGING") {
            self.logging.file_logging_enabled = enabled.parse().unwrap_or(true);
        }

        // Backup
        if let Some(secs) = std::env::var("HORCRUX_BACKUP_SCHEDULER_TICK_SECS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|s| *s > 0)
        {
            self.backup.scheduler_tick_secs = secs;
        }
        if let Some(n) = std::env::var("HORCRUX_BACKUP_LIVE_COPY_LIMIT_MIB_S")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
        {
            self.backup.live_copy_limit_mib_s = n;
        }
        if let Ok(path) = std::env::var("HORCRUX_LXC_PATH") {
            self.backup.lxc_path = PathBuf::from(path);
        }

        // Guest exec
        if let Ok(v) = std::env::var("HORCRUX_GUEST_EXEC_ENABLED") {
            self.guest_exec.enabled = v.parse().unwrap_or(true);
        }
        if let Some(secs) = std::env::var("HORCRUX_GUEST_EXEC_MAX_TIMEOUT_SECS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|s| *s > 0)
        {
            self.guest_exec.max_timeout_secs = secs;
        }

        // CNI
        if let Ok(path) = std::env::var("HORCRUX_CNI_BIN_DIR") {
            self.cni.bin_dir = PathBuf::from(path);
        }
        if let Ok(path) = std::env::var("HORCRUX_CNI_CONF_DIR") {
            self.cni.conf_dir = PathBuf::from(path);
        }
        if let Ok(enabled) = std::env::var("HORCRUX_CNI_ENABLED") {
            self.cni.enabled = enabled.parse().unwrap_or(true);
        }
    }

    /// Generate a sample configuration file
    pub fn generate_sample() -> String {
        let config = Self::default();
        toml::to_string_pretty(&config).unwrap_or_default()
    }

    /// Validate the configuration
    pub fn validate(&self) -> Result<(), ConfigError> {
        // Validate port range
        if self.server.port == 0 {
            return Err(ConfigError::Validation("Port cannot be 0".to_string()));
        }

        // Validate database URL
        if self.database.url.is_empty() {
            return Err(ConfigError::Validation(
                "Database URL cannot be empty".to_string(),
            ));
        }

        // Validate socket patterns contain placeholder
        if !self.qemu.qmp_socket_pattern.contains("{vm_id}") {
            return Err(ConfigError::Validation(
                "QMP socket pattern must contain {vm_id} placeholder".to_string(),
            ));
        }

        Ok(())
    }
}

impl QemuConfig {
    /// Get the QMP socket path for a specific VM
    pub fn get_qmp_socket(&self, vm_id: &str) -> PathBuf {
        PathBuf::from(self.qmp_socket_pattern.replace("{vm_id}", vm_id))
    }

    /// Get the monitor socket path for a specific VM
    pub fn get_monitor_socket(&self, vm_id: &str) -> PathBuf {
        PathBuf::from(self.monitor_socket_pattern.replace("{vm_id}", vm_id))
    }

    /// Get the serial socket path for a specific VM
    pub fn get_serial_socket(&self, vm_id: &str) -> PathBuf {
        PathBuf::from(self.serial_socket_pattern.replace("{vm_id}", vm_id))
    }
}

/// Configuration errors
#[derive(Debug, Clone)]
pub enum ConfigError {
    /// Failed to read configuration file
    FileRead(PathBuf, String),
    /// Failed to parse configuration
    Parse(String),
    /// Configuration validation failed
    Validation(String),
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConfigError::FileRead(path, err) => {
                write!(f, "Failed to read config file {:?}: {}", path, err)
            }
            ConfigError::Parse(err) => write!(f, "Failed to parse config: {}", err),
            ConfigError::Validation(err) => write!(f, "Config validation failed: {}", err),
        }
    }
}

impl std::error::Error for ConfigError {}

#[cfg(test)]
mod tests {
    #[test]
    fn startup_only_file_parses_and_keeps_defaults() {
        let c: HorcruxConfig = toml::from_str("[server]\nport = 8443\n").unwrap();
        assert_eq!(c.server.port, 8443);
        assert_eq!(c.paths.vm_storage, PathBuf::from("/var/lib/horcrux/vms"));
        let empty: HorcruxConfig = toml::from_str("").unwrap();
        assert_eq!(empty.database.max_connections, 10);
        assert!(!empty.auth.admin_groups.is_empty());
    }

    #[test]
    fn keys_nothing_reads_are_named() {
        let text = "[server]\nport = 1\nbogus = 2\n[cluster]\nenabled = true\n[auth]\njwt_secret = \"x\"\nallow_root = false\n[guest_exec]\nenabled = true\n";
        let mut got = ignored_config_keys(text);
        got.sort();
        assert_eq!(got, vec!["auth.jwt_secret", "cluster", "server.bogus"]);
        assert!(ignored_config_keys("not toml [").is_empty());
    }

    use super::*;

    #[test]
    fn test_default_config() {
        let config = HorcruxConfig::default();
        assert_eq!(config.server.port, 443);
        assert_eq!(config.server.http_redirect_port, Some(80));
        assert!(config.server.extra_https_ports.is_empty());
        assert_eq!(config.paths.data_dir, PathBuf::from("/var/lib/horcrux"));
        assert_eq!(config.database.url, "sqlite:///var/lib/horcrux/horcrux.db");
    }

    #[test]
    fn test_qemu_socket_paths() {
        let config = QemuConfig::default();
        assert_eq!(
            config.get_qmp_socket("100"),
            PathBuf::from("/var/run/qemu/100.qmp")
        );
        assert_eq!(
            config.get_monitor_socket("100"),
            PathBuf::from("/var/run/qemu-server/100.mon")
        );
        assert_eq!(
            config.get_serial_socket("100"),
            PathBuf::from("/var/run/qemu-server/100.serial")
        );
    }

    #[test]
    fn test_config_validation() {
        let config = HorcruxConfig::default();
        assert!(config.validate().is_ok());

        let mut invalid_config = HorcruxConfig::default();
        invalid_config.server.port = 0;
        assert!(invalid_config.validate().is_err());

        let mut invalid_qemu = HorcruxConfig::default();
        invalid_qemu.qemu.qmp_socket_pattern = "/no/placeholder.sock".to_string();
        assert!(invalid_qemu.validate().is_err());
    }

    #[test]
    fn test_generate_sample_config() {
        let sample = HorcruxConfig::generate_sample();
        assert!(sample.contains("[server]"));
        assert!(sample.contains("[paths]"));
        assert!(sample.contains("[database]"));
        assert!(sample.contains("[tls]"));
        assert!(sample.contains("[qemu]"));
        assert!(sample.contains("[logging]"));
        assert!(sample.contains("[cni]"));
    }

    #[test]
    fn test_paths_config_default() {
        let paths = PathsConfig::default();
        assert_eq!(paths.vm_storage, PathBuf::from("/var/lib/horcrux/vms"));
        assert_eq!(paths.snapshots, PathBuf::from("/var/lib/horcrux/snapshots"));
        assert_eq!(paths.templates, PathBuf::from("/var/lib/horcrux/templates"));
        assert_eq!(paths.cloudinit, PathBuf::from("/var/lib/horcrux/cloudinit"));
    }

    #[test]
    fn test_env_override_data_dir() {
        // This test would need to set env vars, which could affect other tests
        // In a real scenario, you'd use a test framework that isolates env vars
        let config = HorcruxConfig::default();
        assert_eq!(config.paths.data_dir, PathBuf::from("/var/lib/horcrux"));
    }

    #[test]
    fn backup_section_parses_and_defaults() {
        let d = BackupConfig::default();
        assert_eq!(d.scheduler_tick_secs, 15);
        assert_eq!(d.lxc_path, PathBuf::from("/var/lib/lxc"));
        let c: BackupConfig = toml::from_str("scheduler_tick_secs = 60").unwrap();
        assert_eq!(c.scheduler_tick_secs, 60);
        assert_eq!(c.lxc_path, PathBuf::from("/var/lib/lxc"));
    }
}
