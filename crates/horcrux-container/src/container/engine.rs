//! The typed engine client: one object per engine (Docker, Podman, Incus, LXD), every method one typed call of the helper's `engine`
//! operation (`horcrux_helper::proto::EngineCall`). There is no command line client and no shell behind it, and the API account needs
//! no engine socket: with `HORCRUX_HELPER=on` the root helper owns the socket and applies its policy (marked containers only, no
//! privileged, no host namespaces, no devices or capabilities, host bind mounts below the policy roots); with the switch off the same
//! calls run in this process (a root API) against the engine's socket without the policy checks.
//!
//! This is the API the other container code builds on (`savestate`, `transfer`, `volume`, `image`, `stack`). It is stable: a method is
//! added, not changed. The answer types are in `horcrux_helper::proto` (`ContainerSummary`, `ContainerInfo`, ...), re-exported here.
use horcrux_common::{ContainerConfig, Error, Result};
use horcrux_helper::client::{backend, HelperError};
pub use horcrux_helper::proto::{
    CmdArg, ContainerInfo, ContainerList, ContainerSpec, ContainerStats, Created, EngineCall,
    EngineEvent, EngineKind, EngineMount, EngineName, EngineVersion, EnvPair, ExecResult, ImageRef,
    ImageSummary, LabelKey, LabelPair, LogText, NetworkSpec, NetworkSummary, PortMap,
    VolumeSummary,
};
use horcrux_helper::proto::{Code, Op, LEGACY_LABEL as HORCRUX_ID_LABEL_KEY};
use serde::de::DeserializeOwned;

/// One engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Engine(pub EngineKind);

/// A helper answer as the product's error type. A refusal of the policy is a validation error that names the policy; a 404 of the
/// engine is `ContainerNotFound`-like (`Error::NotFound`), everything else a system error.
pub fn map_error(e: HelperError) -> Error {
    if e.unreachable {
        return Error::System(e.message);
    }
    match e.code {
        Code::Refused | Code::NeedsRoot | Code::Malformed => {
            Error::Validation(format!("refused by the helper policy: {}", e.message))
        }
        _ if e.message.contains("HTTP 404") => Error::NotFound(e.message),
        _ => Error::System(e.message),
    }
}

/// `true` for the "no such container/network/volume/image" answer of an engine.
pub fn is_not_found(e: &Error) -> bool {
    matches!(e, Error::NotFound(_) | Error::ContainerNotFound(_))
}

impl Engine {
    pub const DOCKER: Engine = Engine(EngineKind::Docker);
    pub const PODMAN: Engine = Engine(EngineKind::Podman);
    pub const INCUS: Engine = Engine(EngineKind::Incus);
    pub const LXD: Engine = Engine(EngineKind::Lxd);

    /// The blocking call (for code that is not async: the helper round trip is a socket read).
    pub fn call_blocking<T: DeserializeOwned>(self, call: EngineCall) -> Result<T> {
        let v = backend()
            .call(Op::Engine {
                engine: self.0,
                call,
            })
            .map_err(map_error)?;
        serde_json::from_value(v).map_err(|e| Error::System(format!("engine answer: {e}")))
    }

    pub async fn call<T: DeserializeOwned + Send + 'static>(self, call: EngineCall) -> Result<T> {
        tokio::task::spawn_blocking(move || self.call_blocking(call))
            .await
            .map_err(|e| Error::System(e.to_string()))?
    }

    fn name(n: &str) -> Result<EngineName> {
        EngineName::new(n).map_err(|e| Error::Validation(e.to_string()))
    }

    fn image(n: &str) -> Result<ImageRef> {
        ImageRef::new(n).map_err(|e| Error::Validation(e.to_string()))
    }

    /// `docker --version`: is there an engine, and which.
    pub async fn version(self) -> Result<EngineVersion> {
        self.call(EngineCall::Version {}).await
    }
    pub async fn list(self, all: bool) -> Result<ContainerList> {
        self.call(EngineCall::List { all }).await
    }
    pub async fn inspect(self, name: &str) -> Result<ContainerInfo> {
        self.call(EngineCall::Inspect {
            name: Self::name(name)?,
        })
        .await
    }
    pub async fn create(self, spec: ContainerSpec) -> Result<Created> {
        self.call(EngineCall::Create { spec }).await
    }
    pub async fn start(self, name: &str) -> Result<()> {
        self.call::<serde_json::Value>(EngineCall::Start {
            name: Self::name(name)?,
        })
        .await
        .map(drop)
    }
    /// Docker and Podman: a stop with `timeout_secs` of grace. Incus and LXD: `force` powers off, `stateful` dumps the state.
    pub async fn stop(
        self,
        name: &str,
        timeout_secs: Option<u32>,
        force: bool,
        stateful: bool,
    ) -> Result<()> {
        self.call::<serde_json::Value>(EngineCall::Stop {
            name: Self::name(name)?,
            timeout_secs,
            force,
            stateful,
        })
        .await
        .map(drop)
    }
    pub async fn restart(self, name: &str, timeout_secs: Option<u32>) -> Result<()> {
        self.call::<serde_json::Value>(EngineCall::Restart {
            name: Self::name(name)?,
            timeout_secs,
        })
        .await
        .map(drop)
    }
    pub async fn pause(self, name: &str) -> Result<()> {
        self.call::<serde_json::Value>(EngineCall::Pause {
            name: Self::name(name)?,
        })
        .await
        .map(drop)
    }
    pub async fn unpause(self, name: &str) -> Result<()> {
        self.call::<serde_json::Value>(EngineCall::Unpause {
            name: Self::name(name)?,
        })
        .await
        .map(drop)
    }
    pub async fn remove(self, name: &str, force: bool, volumes: bool) -> Result<()> {
        self.call::<serde_json::Value>(EngineCall::Remove {
            name: Self::name(name)?,
            force,
            volumes,
        })
        .await
        .map(drop)
    }
    pub async fn logs(self, name: &str, tail: Option<u32>, since: Option<u64>) -> Result<LogText> {
        self.call(EngineCall::Logs {
            name: Self::name(name)?,
            tail,
            since,
        })
        .await
    }
    /// A command in a running container: no terminal, no input; exit code and the end of the output come back.
    pub async fn exec(
        self,
        name: &str,
        argv: &[String],
        timeout_secs: Option<u32>,
    ) -> Result<ExecResult> {
        let argv = argv
            .iter()
            .map(|a| CmdArg::new(a).map_err(|e| Error::Validation(e.to_string())))
            .collect::<Result<Vec<_>>>()?;
        self.call(EngineCall::Exec {
            name: Self::name(name)?,
            argv,
            timeout_secs,
        })
        .await
    }
    pub async fn stats(self, name: &str) -> Result<ContainerStats> {
        self.call(EngineCall::Stats {
            name: Self::name(name)?,
        })
        .await
    }
    pub async fn commit(self, name: &str, image: &str) -> Result<Created> {
        self.call(EngineCall::Commit {
            name: Self::name(name)?,
            image: Self::image(image)?,
        })
        .await
    }
    pub async fn copy_instance(
        self,
        name: &str,
        target: &str,
        instance_only: bool,
    ) -> Result<Created> {
        self.call(EngineCall::Copy {
            name: Self::name(name)?,
            target: Self::name(target)?,
            instance_only,
        })
        .await
    }
    pub async fn set_stateful(self, name: &str, on: bool) -> Result<()> {
        self.call::<serde_json::Value>(EngineCall::InstanceStateful {
            name: Self::name(name)?,
            on,
        })
        .await
        .map(drop)
    }
    pub async fn images(self) -> Result<Vec<ImageSummary>> {
        #[derive(serde::Deserialize)]
        struct L {
            images: Vec<ImageSummary>,
        }
        Ok(self.call::<L>(EngineCall::ImageList {}).await?.images)
    }
    pub async fn pull(self, image: &str) -> Result<()> {
        self.call::<serde_json::Value>(EngineCall::ImagePull {
            image: Self::image(image)?,
        })
        .await
        .map(drop)
    }
    pub async fn remove_image(self, image: &str, force: bool) -> Result<()> {
        self.call::<serde_json::Value>(EngineCall::ImageRemove {
            image: Self::image(image)?,
            force,
        })
        .await
        .map(drop)
    }
    pub async fn tag_image(self, image: &str, target: &str) -> Result<()> {
        self.call::<serde_json::Value>(EngineCall::ImageTag {
            image: Self::image(image)?,
            target: Self::image(target)?,
        })
        .await
        .map(drop)
    }
    pub async fn networks(self) -> Result<Vec<NetworkSummary>> {
        #[derive(serde::Deserialize)]
        struct L {
            networks: Vec<NetworkSummary>,
        }
        Ok(self.call::<L>(EngineCall::NetworkList {}).await?.networks)
    }
    pub async fn network_inspect(self, name: &str) -> Result<NetworkSummary> {
        self.call(EngineCall::NetworkInspect {
            name: Self::name(name)?,
        })
        .await
    }
    pub async fn network_create(self, spec: NetworkSpec) -> Result<Created> {
        self.call(EngineCall::NetworkCreate { spec }).await
    }
    pub async fn network_remove(self, name: &str) -> Result<()> {
        self.call::<serde_json::Value>(EngineCall::NetworkRemove {
            name: Self::name(name)?,
        })
        .await
        .map(drop)
    }
    pub async fn network_connect(
        self,
        network: &str,
        container: &str,
        aliases: &[String],
    ) -> Result<()> {
        let aliases = aliases
            .iter()
            .map(|a| Self::name(a))
            .collect::<Result<Vec<_>>>()?;
        self.call::<serde_json::Value>(EngineCall::NetworkConnect {
            network: Self::name(network)?,
            container: Self::name(container)?,
            aliases,
        })
        .await
        .map(drop)
    }
    pub async fn network_disconnect(
        self,
        network: &str,
        container: &str,
        force: bool,
    ) -> Result<()> {
        self.call::<serde_json::Value>(EngineCall::NetworkDisconnect {
            network: Self::name(network)?,
            container: Self::name(container)?,
            force,
        })
        .await
        .map(drop)
    }
    pub async fn volumes(self) -> Result<Vec<VolumeSummary>> {
        #[derive(serde::Deserialize)]
        struct L {
            volumes: Vec<VolumeSummary>,
        }
        Ok(self.call::<L>(EngineCall::VolumeList {}).await?.volumes)
    }
    pub async fn volume_create(self, name: &str) -> Result<()> {
        self.call::<serde_json::Value>(EngineCall::VolumeCreate {
            name: Self::name(name)?,
        })
        .await
        .map(drop)
    }
    pub async fn volume_remove(self, name: &str) -> Result<()> {
        self.call::<serde_json::Value>(EngineCall::VolumeRemove {
            name: Self::name(name)?,
        })
        .await
        .map(drop)
    }
    pub async fn events(self, since: u64) -> Result<Vec<EngineEvent>> {
        #[derive(serde::Deserialize)]
        struct L {
            events: Vec<EngineEvent>,
        }
        Ok(self.call::<L>(EngineCall::Events { since }).await?.events)
    }
}

/// The create request for a product container (`ContainerConfig`): its options in typed form, the `horcrux.id` label set.
pub fn spec_from_config(config: &ContainerConfig) -> Result<ContainerSpec> {
    let bad = |e: horcrux_helper::proto::ProtoError| Error::Validation(e.to_string());
    let o = &config.options;
    Ok(ContainerSpec {
        name: EngineName::new(&config.name).map_err(bad)?,
        image: ImageRef::new(&config.rootfs).map_err(bad)?,
        memory_mb: u32::try_from(config.memory).unwrap_or(u32::MAX),
        cpus: config.cpus,
        labels: vec![LabelPair {
            key: LabelKey::new(HORCRUX_ID_LABEL_KEY).map_err(bad)?,
            value: config.id.clone(),
        }],
        env: o
            .env
            .iter()
            .map(|e| EnvPair::new(e).map_err(bad))
            .collect::<Result<_>>()?,
        ports: o
            .ports
            .iter()
            .map(|p| PortMap::parse(p).map_err(bad))
            .collect::<Result<_>>()?,
        mounts: o
            .volumes
            .iter()
            .map(|v| EngineMount::parse(v).map_err(bad))
            .collect::<Result<_>>()?,
        network: o
            .network
            .as_deref()
            .map(|n| EngineName::new(n).map_err(bad))
            .transpose()?,
        aliases: o
            .network_aliases
            .iter()
            .map(|a| EngineName::new(a).map_err(bad))
            .collect::<Result<_>>()?,
        command: o
            .command
            .iter()
            .map(|c| CmdArg::new(c).map_err(bad))
            .collect::<Result<_>>()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use horcrux_common::{ContainerOptions, ContainerRuntime};

    #[test]
    fn a_product_container_becomes_a_typed_spec() {
        let c = ContainerConfig {
            id: "ct-1".into(),
            name: "web".into(),
            runtime: ContainerRuntime::Docker,
            memory: 128,
            cpus: 2,
            rootfs: "nginx:1.27".into(),
            options: ContainerOptions {
                env: vec!["A=1".into()],
                ports: vec!["8080:80".into()],
                volumes: vec!["data:/data:ro".into(), "/srv/x:/x".into()],
                command: vec!["nginx".into()],
                network: Some("app".into()),
                network_aliases: vec!["web".into()],
            },
            ..Default::default()
        };
        let s = spec_from_config(&c).unwrap();
        assert_eq!(s.labels[0].value, "ct-1");
        assert_eq!(s.mounts.len(), 2);
        assert_eq!(s.ports[0].container_port, 80);
        let mut bad = c.clone();
        bad.options.ports = vec!["eighty".into()];
        assert!(spec_from_config(&bad).is_err());
        bad = c;
        bad.rootfs = "--privileged".into();
        assert!(spec_from_config(&bad).is_err());
    }
}
