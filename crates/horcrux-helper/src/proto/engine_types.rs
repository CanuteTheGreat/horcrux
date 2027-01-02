//! Container engine operations (Docker, Podman, Incus, LXD): the typed request and answer values.
//!
//! The helper owns the engine socket (a member of the `docker` or `incus-admin` group is root), and the API account asks for named
//! calls. Every value here is checked when the frame is parsed, and `deny_unknown_fields` is on everywhere: there is **no** field for
//! `privileged`, a host PID/network/IPC namespace, a device, a capability, a security option, a `--volumes-from`, an entry point or a
//! free label, so a request that carries one does not parse. The policy checks (bind mount roots, the `horcrux.managed=1` mark of
//! the container acted on, the audit of an existing container's configuration) come later, in `ops::engine`.
//!
//! The answer types at the bottom are the contract of `horcrux_container::engine`, the typed client the product's container code
//! (and the state group: checkpoint, transfer, volumes, images, stacks) builds on. Adding a field to an answer is compatible
//! (`#[serde(default)]`); renaming or removing one is not.
use super::{clip, AbsPath, ProtoError};
use serde::{Deserialize, Serialize};

/// The engine a call is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineKind {
    Docker,
    Podman,
    Incus,
    Lxd,
}

impl EngineKind {
    pub fn name(self) -> &'static str {
        match self {
            EngineKind::Docker => "docker",
            EngineKind::Podman => "podman",
            EngineKind::Incus => "incus",
            EngineKind::Lxd => "lxd",
        }
    }
    /// Docker and Podman speak the Docker compatible API; Incus and LXD the LXD REST API.
    pub fn is_oci(self) -> bool {
        matches!(self, EngineKind::Docker | EngineKind::Podman)
    }
}

/// The label every container, network and volume the helper creates carries (on Incus and LXD the config key `user.horcrux.managed`).
/// The helper only changes what has it.
pub const MANAGED_LABEL: &str = "horcrux.managed";
/// The label the product has always put on its containers (`horcrux.id=<id>`). A container made before the helper existed has only
/// this one; the policy decides whether it counts as managed (`engine_legacy_label`).
pub const LEGACY_LABEL: &str = "horcrux.id";

pub const MAX_CMD_ARGS: usize = 128;
pub const MAX_CMD_ARG_LEN: usize = 4096;
pub const MAX_ENV: usize = 256;
pub const MAX_PORTS: usize = 64;
pub const MAX_MOUNTS: usize = 64;
pub const MAX_ALIASES: usize = 16;
pub const MAX_LABELS: usize = 16;

fn engine_name(s: &str) -> bool {
    horcrux_common::runtime_socket::plain_name(s)
}

checked_string!(
    /// A container, instance, network, volume or alias name as the engines accept it: `[A-Za-z0-9][A-Za-z0-9_.-]*`, at most 255.
    /// It is also safe inside a request path.
    EngineName,
    engine_name,
    "an engine object name"
);

fn image_ref(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 255
        && !s.starts_with(['-', '/', '.', ':', '@'])
        && !s.contains("..")
        && !s.contains("//")
        && s.bytes().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'/' | b':' | b'@' | b'-' | b'+')
        })
}

checked_string!(
    /// An image reference (`nginx:1.27`, `registry.example/ns/app@sha256:...`, `images:debian/12`): letters, digits and `._/:@-+`, never
    /// a leading `-` (an option), `..` or `//`.
    ImageRef,
    image_ref,
    "an image reference"
);

fn cmd_arg(s: &str) -> bool {
    s.len() <= MAX_CMD_ARG_LEN && !s.contains('\0')
}

checked_string!(
    /// One argument of a container's command or of an exec: up to 4096 bytes, no NUL. It is one element of a JSON array for the
    /// engine; nothing interprets it as a shell word or an option of the engine.
    CmdArg,
    cmd_arg,
    "a command argument"
);

fn env_pair(s: &str) -> bool {
    s.len() <= MAX_CMD_ARG_LEN
        && !s.contains('\0')
        && s.split_once('=').is_some_and(|(k, _)| {
            !k.is_empty()
                && !k.starts_with(|c: char| c.is_ascii_digit())
                && k.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        })
}

checked_string!(
    /// `KEY=value` with a key of letters, digits and `_` that does not start with a digit.
    EnvPair,
    env_pair,
    "an environment entry"
);

fn label_key(s: &str) -> bool {
    s.len() <= 64
        && s.strip_prefix("horcrux.").is_some_and(|r| {
            !r.is_empty()
                && r.bytes().all(|c| {
                    c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'.' | b'_' | b'-')
                })
        })
        && s != MANAGED_LABEL
}

checked_string!(
    /// A label key of the product's own namespace (`horcrux.id`, `horcrux.stack`), never the managed mark itself: the helper sets that.
    LabelKey,
    label_key,
    "a horcrux label key"
);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LabelPair {
    pub key: LabelKey,
    /// Printable text, at most 256 bytes.
    pub value: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PortProto {
    Tcp,
    Udp,
    Sctp,
}

impl PortProto {
    pub fn as_str(self) -> &'static str {
        match self {
            PortProto::Tcp => "tcp",
            PortProto::Udp => "udp",
            PortProto::Sctp => "sctp",
        }
    }
}

/// One published port. `host_port` absent = the engine picks one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortMap {
    /// An IPv4 or IPv6 address literal, or none (all addresses).
    #[serde(default)]
    pub host_ip: Option<String>,
    #[serde(default)]
    pub host_port: Option<u16>,
    pub container_port: u16,
    pub proto: PortProto,
}

impl PortMap {
    pub fn check(&self) -> Result<(), ProtoError> {
        if self.container_port == 0 || self.host_port == Some(0) {
            return Err(ProtoError::Refused("port 0".into()));
        }
        if let Some(ip) = &self.host_ip {
            if ip.parse::<std::net::IpAddr>().is_err() {
                return Err(ProtoError::Refused(format!(
                    "not an address: {:?}",
                    clip(ip)
                )));
            }
        }
        Ok(())
    }

    /// The product's port strings: `[host_ip:]host_port:container_port[/proto]` or a bare `container_port[/proto]`.
    pub fn parse(s: &str) -> Result<PortMap, ProtoError> {
        let bad = || ProtoError::Refused(format!("not a port mapping: {:?}", clip(s)));
        let (body, proto) = match s.rsplit_once('/') {
            Some((b, "tcp")) => (b, PortProto::Tcp),
            Some((b, "udp")) => (b, PortProto::Udp),
            Some((b, "sctp")) => (b, PortProto::Sctp),
            Some(_) => return Err(bad()),
            None => (s, PortProto::Tcp),
        };
        let num = |t: &str| t.parse::<u16>().map_err(|_| bad());
        let m = if let Some(v6) = body.strip_prefix('[') {
            // [v6]:host:container
            let (ip, rest) = v6.split_once("]:").ok_or_else(bad)?;
            let (h, c) = rest.split_once(':').ok_or_else(bad)?;
            PortMap {
                host_ip: Some(ip.to_string()),
                host_port: Some(num(h)?),
                container_port: num(c)?,
                proto,
            }
        } else {
            let parts: Vec<&str> = body.split(':').collect();
            match parts.as_slice() {
                [c] => PortMap {
                    host_ip: None,
                    host_port: None,
                    container_port: num(c)?,
                    proto,
                },
                [h, c] => PortMap {
                    host_ip: None,
                    host_port: Some(num(h)?),
                    container_port: num(c)?,
                    proto,
                },
                [ip, h, c] => PortMap {
                    host_ip: Some((*ip).to_string()),
                    host_port: if h.is_empty() { None } else { Some(num(h)?) },
                    container_port: num(c)?,
                    proto,
                },
                _ => return Err(bad()),
            }
        };
        m.check()?;
        Ok(m)
    }
}

/// A mount of a new container: a named volume or a directory of the host. Where a host directory may be is the policy's
/// `engine_bind_roots`; the engine's socket, `/`, `/proc`, `/sys`, `/dev` and the helper's and the API's own state are never.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum EngineMount {
    Volume {
        name: EngineName,
        target: AbsPath,
        #[serde(default)]
        ro: bool,
    },
    Bind {
        source: AbsPath,
        target: AbsPath,
        #[serde(default)]
        ro: bool,
    },
}

impl EngineMount {
    /// The product's volume strings: `source:target[:ro|rw]`; a source that starts with `/` is a host directory, anything else a
    /// volume name.
    pub fn parse(s: &str) -> Result<EngineMount, ProtoError> {
        let bad = |why: &str| ProtoError::Refused(format!("volume {:?}: {why}", clip(s)));
        let parts: Vec<&str> = s.split(':').collect();
        let (src, dst, opt) = match parts.as_slice() {
            [a, b] => (*a, *b, None),
            [a, b, c] => (*a, *b, Some(*c)),
            _ => return Err(bad("expected source:target[:ro|rw]")),
        };
        let ro = match opt {
            None | Some("rw") => false,
            Some("ro") => true,
            Some(_) => return Err(bad("only ro and rw are accepted")),
        };
        let target = AbsPath::new(dst)?;
        if src.starts_with('/') {
            Ok(EngineMount::Bind {
                source: AbsPath::new(src)?,
                target,
                ro,
            })
        } else {
            Ok(EngineMount::Volume {
                name: EngineName::new(src)?,
                target,
                ro,
            })
        }
    }
}

/// A new container. What the product can ask for, and nothing else.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContainerSpec {
    pub name: EngineName,
    pub image: ImageRef,
    /// Memory limit in MiB (0 = none).
    #[serde(default)]
    pub memory_mb: u32,
    /// CPU limit in whole CPUs (0 = none).
    #[serde(default)]
    pub cpus: u32,
    #[serde(default)]
    pub labels: Vec<LabelPair>,
    #[serde(default)]
    pub env: Vec<EnvPair>,
    #[serde(default)]
    pub ports: Vec<PortMap>,
    #[serde(default)]
    pub mounts: Vec<EngineMount>,
    #[serde(default)]
    pub network: Option<EngineName>,
    #[serde(default)]
    pub aliases: Vec<EngineName>,
    /// Overrides the image's command (its entry point stays).
    #[serde(default)]
    pub command: Vec<CmdArg>,
}

impl ContainerSpec {
    pub fn check(&self) -> Result<(), ProtoError> {
        let too = |what: &str| ProtoError::Refused(format!("too many {what}"));
        if self.memory_mb > 4_194_304 || self.cpus > 1024 {
            return Err(ProtoError::Refused("resource limit out of range".into()));
        }
        if self.env.len() > MAX_ENV {
            return Err(too("environment entries"));
        }
        if self.ports.len() > MAX_PORTS {
            return Err(too("ports"));
        }
        if self.mounts.len() > MAX_MOUNTS {
            return Err(too("mounts"));
        }
        if self.aliases.len() > MAX_ALIASES {
            return Err(too("aliases"));
        }
        if self.labels.len() > MAX_LABELS {
            return Err(too("labels"));
        }
        if self.command.len() > MAX_CMD_ARGS {
            return Err(too("command arguments"));
        }
        if !self.aliases.is_empty() && self.network.is_none() {
            return Err(ProtoError::Refused("aliases need a network".into()));
        }
        for l in &self.labels {
            if l.value.len() > 256 || l.value.chars().any(|c| c.is_control()) {
                return Err(ProtoError::Refused("label value".into()));
            }
        }
        for p in &self.ports {
            p.check()?;
        }
        Ok(())
    }
}

/// A user network. Only the default (bridge) driver: no `host`, `macvlan` or `overlay`, and no driver options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkSpec {
    pub name: EngineName,
    /// CIDR, e.g. `172.30.0.0/24`.
    #[serde(default)]
    pub subnet: Option<String>,
    #[serde(default)]
    pub gateway: Option<String>,
    #[serde(default)]
    pub internal: bool,
    #[serde(default)]
    pub labels: Vec<LabelPair>,
}

impl NetworkSpec {
    pub fn check(&self) -> Result<(), ProtoError> {
        if let Some(g) = &self.gateway {
            if g.parse::<std::net::IpAddr>().is_err() {
                return Err(ProtoError::Refused("gateway is not an address".into()));
            }
        }
        if let Some(s) = &self.subnet {
            let ok = s.split_once('/').is_some_and(|(a, p)| {
                a.parse::<std::net::IpAddr>().is_ok() && p.parse::<u8>().is_ok_and(|p| p <= 128)
            });
            if !ok {
                return Err(ProtoError::Refused("subnet is not a CIDR".into()));
            }
        }
        if self.labels.len() > MAX_LABELS {
            return Err(ProtoError::Refused("too many labels".into()));
        }
        Ok(())
    }
}

/// The calls. `verb` is the name on the wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verb", rename_all = "snake_case", deny_unknown_fields)]
pub enum EngineCall {
    /// The engine's version (is it there, and which).
    Version {},
    List {
        #[serde(default)]
        all: bool,
    },
    Inspect {
        name: EngineName,
    },
    /// Create a stopped container; the helper adds the managed mark. Incus and LXD: an instance from the image, limits from
    /// `memory_mb` and `cpus` (the other fields are refused there).
    Create {
        spec: ContainerSpec,
    },
    Start {
        name: EngineName,
    },
    /// `timeout_secs` is the grace before the engine kills (default 10, at most 600). `force` and `stateful` are for Incus and LXD
    /// (force off, or stop with a state dump).
    Stop {
        name: EngineName,
        #[serde(default)]
        timeout_secs: Option<u32>,
        #[serde(default)]
        force: bool,
        #[serde(default)]
        stateful: bool,
    },
    Restart {
        name: EngineName,
        #[serde(default)]
        timeout_secs: Option<u32>,
    },
    Pause {
        name: EngineName,
    },
    Unpause {
        name: EngineName,
    },
    Remove {
        name: EngineName,
        #[serde(default)]
        force: bool,
        /// Also remove the anonymous volumes of the container.
        #[serde(default)]
        volumes: bool,
    },
    /// The end of the log, at most `tail` lines (default 200, at most 5000), not older than `since` (Unix seconds).
    Logs {
        name: EngineName,
        #[serde(default)]
        tail: Option<u32>,
        #[serde(default)]
        since: Option<u64>,
        /// Prefix every line with its RFC 3339 time (nanoseconds, fixed width).
        #[serde(default)]
        timestamps: bool,
    },
    /// Run a command in a running container, no terminal, no input, as the container's own user; the answer has its exit code and the
    /// end of its output.
    Exec {
        name: EngineName,
        argv: Vec<CmdArg>,
        #[serde(default)]
        timeout_secs: Option<u32>,
    },
    Stats {
        name: EngineName,
    },
    /// Turn a container into an image (`docker commit`).
    Commit {
        name: EngineName,
        image: ImageRef,
    },
    /// Incus and LXD: a copy of an instance (`instance_only` without its snapshots).
    Copy {
        name: EngineName,
        target: EngineName,
        #[serde(default)]
        instance_only: bool,
    },
    /// Incus and LXD: `migration.stateful` of an instance (what a stateful stop and a live migration need).
    InstanceStateful {
        name: EngineName,
        on: bool,
    },
    /// Docker and Podman: give the host side of the container's interfaces their stable names (`vc<hash>i<n>` from `ct_id`), so the
    /// container's firewall rules match its traffic. Only a runtime-made `veth*` port is renamed; answers the names now in place.
    NicNames {
        name: EngineName,
        ct_id: EngineName,
    },
    /// Incus and LXD: the host-side name of the instance's `eth0` (`host_name` device option), set before the instance starts.
    InstanceHostName {
        name: EngineName,
        host_name: super::IfName,
    },
    ImageList {},
    ImagePull {
        image: ImageRef,
    },
    ImageRemove {
        image: ImageRef,
        #[serde(default)]
        force: bool,
    },
    ImageTag {
        image: ImageRef,
        target: ImageRef,
    },
    /// Read only: a bounded subset of what the engine knows about one image (id, tags, digests, size, architecture, config).
    ImageInspect {
        image: ImageRef,
    },
    NetworkList {},
    NetworkInspect {
        name: EngineName,
    },
    NetworkCreate {
        spec: NetworkSpec,
    },
    NetworkRemove {
        name: EngineName,
    },
    NetworkConnect {
        network: EngineName,
        container: EngineName,
        #[serde(default)]
        aliases: Vec<EngineName>,
    },
    NetworkDisconnect {
        network: EngineName,
        container: EngineName,
        #[serde(default)]
        force: bool,
    },
    VolumeList {},
    VolumeCreate {
        name: EngineName,
    },
    VolumeRemove {
        name: EngineName,
    },
    /// Read only: name, driver, mount point, scope, labels of one volume.
    VolumeInspect {
        name: EngineName,
    },
    /// Engine events in a window of at most 300 seconds that ends now (`since` in Unix seconds).
    Events {
        since: u64,
    },
}

impl EngineCall {
    pub fn name(&self) -> &'static str {
        match self {
            EngineCall::Version {} => "version",
            EngineCall::List { .. } => "list",
            EngineCall::Inspect { .. } => "inspect",
            EngineCall::Create { .. } => "create",
            EngineCall::Start { .. } => "start",
            EngineCall::Stop { .. } => "stop",
            EngineCall::Restart { .. } => "restart",
            EngineCall::Pause { .. } => "pause",
            EngineCall::Unpause { .. } => "unpause",
            EngineCall::Remove { .. } => "remove",
            EngineCall::Logs { .. } => "logs",
            EngineCall::Exec { .. } => "exec",
            EngineCall::Stats { .. } => "stats",
            EngineCall::Commit { .. } => "commit",
            EngineCall::Copy { .. } => "copy",
            EngineCall::InstanceStateful { .. } => "instance_stateful",
            EngineCall::NicNames { .. } => "nic_names",
            EngineCall::InstanceHostName { .. } => "instance_host_name",
            EngineCall::ImageList {} => "image_list",
            EngineCall::ImagePull { .. } => "image_pull",
            EngineCall::ImageRemove { .. } => "image_remove",
            EngineCall::ImageTag { .. } => "image_tag",
            EngineCall::ImageInspect { .. } => "image_inspect",
            EngineCall::NetworkList {} => "network_list",
            EngineCall::NetworkInspect { .. } => "network_inspect",
            EngineCall::NetworkCreate { .. } => "network_create",
            EngineCall::NetworkRemove { .. } => "network_remove",
            EngineCall::NetworkConnect { .. } => "network_connect",
            EngineCall::NetworkDisconnect { .. } => "network_disconnect",
            EngineCall::VolumeList {} => "volume_list",
            EngineCall::VolumeCreate { .. } => "volume_create",
            EngineCall::VolumeRemove { .. } => "volume_remove",
            EngineCall::VolumeInspect { .. } => "volume_inspect",
            EngineCall::Events { .. } => "events",
        }
    }

    /// Calls that change one container (or instance) never run at the same time as another one on it.
    pub fn lock_name(&self) -> Option<&str> {
        match self {
            EngineCall::Create { spec } => Some(spec.name.as_str()),
            EngineCall::Start { name }
            | EngineCall::Stop { name, .. }
            | EngineCall::Restart { name, .. }
            | EngineCall::Pause { name }
            | EngineCall::Unpause { name }
            | EngineCall::Remove { name, .. }
            | EngineCall::Commit { name, .. }
            | EngineCall::Copy { name, .. }
            | EngineCall::NicNames { name, .. }
            | EngineCall::InstanceHostName { name, .. }
            | EngineCall::InstanceStateful { name, .. } => Some(name.as_str()),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------------
// Answers (the contract of horcrux_container::engine)
// ---------------------------------------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineVersion {
    pub engine: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub api: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerSummary {
    /// The 12 character id (Docker, Podman) or the name (Incus, LXD).
    pub id: String,
    pub name: String,
    /// `running`, `exited`, `created`, `paused`, `restarting`, `dead`, or `stopped` (Incus, LXD).
    pub state: String,
    #[serde(default)]
    pub image: String,
    /// Unix seconds, 0 when unknown.
    #[serde(default)]
    pub created: i64,
    /// Carries the managed mark (or, when the policy allows it, the legacy id label).
    #[serde(default)]
    pub managed: bool,
    /// The value of the `horcrux.id` label.
    #[serde(default)]
    pub horcrux_id: Option<String>,
    /// Host ports that are published.
    #[serde(default)]
    pub host_ports: Vec<u16>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerList {
    pub containers: Vec<ContainerSummary>,
    /// The list was cut to fit the answer.
    #[serde(default)]
    pub truncated: bool,
}

/// One mount of a container as the engine reports it (read only facts, not a request).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountFact {
    /// `volume`, `bind`, `tmpfs`, ...
    pub kind: String,
    /// The volume name (volumes only).
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub source: String,
    pub destination: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerInfo {
    pub id: String,
    /// The engine's full id (64 hex characters for Docker and Podman; what a CRIU checkpoint names); empty for Incus and LXD.
    #[serde(default)]
    pub full_id: String,
    /// What the container has mounted (volumes and host binds), as the engine reports them.
    #[serde(default)]
    pub mounts: Vec<MountFact>,
    pub name: String,
    pub state: String,
    #[serde(default)]
    pub running: bool,
    #[serde(default)]
    pub paused: bool,
    /// The init process of a running container, 0 otherwise.
    #[serde(default)]
    pub pid: u32,
    #[serde(default)]
    pub exit_code: i64,
    #[serde(default)]
    pub image: String,
    #[serde(default)]
    pub created: i64,
    #[serde(default)]
    pub managed: bool,
    #[serde(default)]
    pub horcrux_id: Option<String>,
    /// The first address of the container on any network.
    #[serde(default)]
    pub ip: Option<String>,
    #[serde(default)]
    pub networks: Vec<String>,
    #[serde(default)]
    pub started_at: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ContainerStats {
    pub cpu_percent: f64,
    pub memory_usage: u64,
    pub memory_limit: u64,
    pub net_rx: u64,
    pub net_tx: u64,
    pub block_read: u64,
    pub block_write: u64,
    #[serde(default)]
    pub pids: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogText {
    pub text: String,
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecResult {
    pub exit_code: i64,
    pub stdout: String,
    pub stderr: String,
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageSummary {
    /// The 12 character id.
    pub id: String,
    /// `repository:tag` entries (empty for an untagged image).
    pub tags: Vec<String>,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub created: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkSummary {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub driver: String,
    #[serde(default)]
    pub managed: bool,
    #[serde(default)]
    pub internal: bool,
    #[serde(default)]
    pub subnets: Vec<String>,
    /// Names of the attached containers (inspect only).
    #[serde(default)]
    pub containers: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeSummary {
    pub name: String,
    #[serde(default)]
    pub driver: String,
    #[serde(default)]
    pub mountpoint: String,
    #[serde(default)]
    pub managed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineEvent {
    pub time: i64,
    /// `container`, `network`, `volume`, `image`.
    pub kind: String,
    pub action: String,
    pub id: String,
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Created {
    pub id: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_strings() {
        let p = PortMap::parse("8080:80").unwrap();
        assert_eq!((p.host_port, p.container_port), (Some(8080), 80));
        assert_eq!(PortMap::parse("53/udp").unwrap().proto, PortProto::Udp);
        let p = PortMap::parse("127.0.0.1:8080:80/tcp").unwrap();
        assert_eq!(p.host_ip.as_deref(), Some("127.0.0.1"));
        let p = PortMap::parse("[::1]:8080:80").unwrap();
        assert_eq!(p.host_ip.as_deref(), Some("::1"));
        for bad in ["eighty", "0", "80:0", "1:2:3:4", "80/icmp", "x:80:80", ""] {
            assert!(PortMap::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn volume_strings() {
        assert!(matches!(
            EngineMount::parse("data:/data:ro").unwrap(),
            EngineMount::Volume { ro: true, .. }
        ));
        assert!(matches!(
            EngineMount::parse("/srv/x:/x").unwrap(),
            EngineMount::Bind { ro: false, .. }
        ));
        for bad in ["/only", "a:b", "a:/b:z", "a:/b:ro:x", "-x:/b", "/a/../b:/c"] {
            assert!(EngineMount::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn no_field_for_privilege_exists() {
        for extra in [
            r#""privileged":true"#,
            r#""cap_add":["SYS_ADMIN"]"#,
            r#""devices":["/dev/sda"]"#,
            r#""pid_mode":"host""#,
            r#""network_mode":"host""#,
            r#""security_opt":["seccomp=unconfined"]"#,
            r#""volumes_from":["x"]"#,
            r#""entrypoint":["sh"]"#,
        ] {
            let j = format!(r#"{{"name":"a","image":"busybox",{extra}}}"#);
            assert!(
                serde_json::from_str::<ContainerSpec>(&j).is_err(),
                "{extra}"
            );
        }
        assert!(serde_json::from_str::<ContainerSpec>(r#"{"name":"a","image":"busybox"}"#).is_ok());
    }

    #[test]
    fn names_and_refs() {
        for bad in ["", "-x", "a b", "a/b", "..", "a:b", "a\n"] {
            assert!(EngineName::new(bad).is_err(), "{bad:?}");
        }
        for bad in ["", "-x", "a b", "/x", "a..b", "a//b", "x;y", "x\n"] {
            assert!(ImageRef::new(bad).is_err(), "{bad:?}");
        }
        assert!(ImageRef::new("registry.example:5000/ns/app@sha256:ab").is_ok());
        assert!(ImageRef::new("images:debian/12").is_ok());
        assert!(LabelKey::new("horcrux.managed").is_err());
        assert!(LabelKey::new("com.docker.x").is_err());
        assert!(LabelKey::new("horcrux.id").is_ok());
        assert!(EnvPair::new("A=1").is_ok());
        assert!(EnvPair::new("1A=1").is_err());
        assert!(EnvPair::new("A B=1").is_err());
        assert!(EnvPair::new("noequals").is_err());
    }
}
