//! Docker container integration, through the typed engine client (`super::engine`): no `docker` command, no engine socket in the API
//! account. The privileged side is the helper's `engine` operation.
use super::engine::{spec_from_config, status_of, Engine};
use super::Container;
use horcrux_common::{ContainerConfig, ContainerRuntime, ContainerStatus, Result};
use tracing::{debug, error, info};

const E: Engine = Engine::DOCKER;

/// Docker container manager
pub struct DockerManager {}

impl Default for DockerManager {
    fn default() -> Self {
        Self::new()
    }
}

impl DockerManager {
    pub fn new() -> Self {
        Self {}
    }

    /// Create a new Docker container
    pub async fn create_container(&self, config: &ContainerConfig) -> Result<Container> {
        info!(
            "Creating Docker container: {} (ID: {})",
            config.name, config.id
        );
        let created = E
            .create_pulling(spec_from_config(config)?)
            .await
            .map_err(|e| {
                error!("docker create failed: {}", e);
                super::runtime_failure(
                    "Docker",
                    "Failed to create Docker container",
                    &e.to_string(),
                )
            })?;
        info!(
            "Docker container {} created successfully (Docker ID: {})",
            config.id, created.id
        );

        Ok(Container {
            id: config.id.clone(),
            name: config.name.clone(),
            runtime: ContainerRuntime::Docker,
            memory: config.memory,
            cpus: config.cpus,
            rootfs: config.rootfs.clone(),
            status: ContainerStatus::Stopped,
            options: config.options.clone(),
            created_at: Some(chrono::Utc::now().to_rfc3339()),
            lxc: None,
        })
    }

    /// Start a Docker container
    pub async fn start_container(&self, container: &Container) -> Result<()> {
        info!(
            "Starting Docker container: {} (ID: {})",
            container.name, container.id
        );

        if container.status == ContainerStatus::Running {
            return Err(horcrux_common::Error::InvalidConfig(format!(
                "Container {} is already running",
                container.id
            )));
        }

        E.start(&container.name).await.map_err(|e| {
            error!("docker start failed: {}", e);
            super::runtime_failure("Docker", "Failed to start Docker container", &e.to_string())
        })?;

        info!("Docker container {} started successfully", container.id);
        Ok(())
    }

    /// Stop a Docker container
    pub async fn stop_container(&self, container: &Container) -> Result<()> {
        info!(
            "Stopping Docker container: {} (ID: {})",
            container.name, container.id
        );

        // The stored status is a cache: a reconcile that listed the runtime
        // just before the container started can write a stale `Stopped` back
        // over the fresh `Running`. Trust "already stopped" only when the
        // runtime agrees, otherwise a running container could never be
        // stopped (a loaded CI run left a stack service running after
        // `POST /stacks/:id/stop` returned).
        if container.status == ContainerStatus::Stopped
            && !matches!(
                self.get_container_status(&container.name).await,
                Ok(ContainerStatus::Running | ContainerStatus::Paused | ContainerStatus::Unknown)
            )
        {
            return Err(horcrux_common::Error::InvalidConfig(format!(
                "Container {} is already stopped",
                container.id
            )));
        }

        E.stop(&container.name, None, false, false)
            .await
            .map_err(|e| {
                error!("docker stop failed: {}", e);
                horcrux_common::Error::System(format!("Failed to stop Docker container: {}", e))
            })?;

        info!("Docker container {} stopped successfully", container.id);
        Ok(())
    }

    /// Delete a Docker container
    pub async fn delete_container(&self, container: &Container) -> Result<()> {
        info!(
            "Deleting Docker container: {} (ID: {})",
            container.name, container.id
        );

        // Docker allows removing running containers with -f, but we'll enforce stopping first
        if container.status == ContainerStatus::Running {
            return Err(horcrux_common::Error::InvalidConfig(format!(
                "Cannot delete running container {}. Stop it first.",
                container.id
            )));
        }

        E.remove(&container.name, false, false).await.map_err(|e| {
            error!("docker rm failed: {}", e);
            horcrux_common::Error::System(format!("Failed to delete Docker container: {}", e))
        })?;

        info!("Docker container {} deleted successfully", container.id);
        Ok(())
    }

    /// Check if Docker is available: does its engine answer (the helper asks the socket)
    pub fn check_docker_available() -> bool {
        E.call_blocking::<super::engine::EngineVersion>(super::engine::EngineCall::Version {})
            .is_ok()
    }

    /// Get Docker version
    pub async fn get_docker_version() -> Result<String> {
        let v = E.version().await?;
        Ok(format!("Docker version {}, API {}", v.version, v.api))
    }

    /// Pause a container
    pub async fn pause_container(&self, container: &Container) -> Result<()> {
        E.pause(&container.name)
            .await
            .map_err(|e| horcrux_common::Error::System(format!("Failed to pause container: {}", e)))
    }

    /// Resume a container
    pub async fn resume_container(&self, container: &Container) -> Result<()> {
        E.unpause(&container.name).await.map_err(|e| {
            horcrux_common::Error::System(format!("Failed to resume container: {}", e))
        })
    }

    /// Get container status
    pub async fn get_container_status(&self, name: &str) -> Result<ContainerStatus> {
        E.status(name).await
    }

    /// Execute command in container
    pub async fn exec_command(&self, name: &str, command: &[String]) -> Result<String> {
        E.exec_text(name, command).await
    }

    /// Clone a container
    pub async fn clone_container(&self, source: &str, target: &str, _snapshot: bool) -> Result<()> {
        // Docker doesn't have native clone, so we commit and create new container
        E.commit(source, &format!("{}-image", target.to_lowercase()))
            .await
            .map(drop)
            .map_err(|e| {
                horcrux_common::Error::System(format!("Failed to commit container: {}", e))
            })
    }

    /// List all containers (running or not) on the Docker daemon.
    pub async fn list_containers_api(&self) -> Result<Vec<DockerContainerSummary>> {
        let list = E.list(true).await?;
        let result: Vec<DockerContainerSummary> = list
            .containers
            .into_iter()
            .map(|c| DockerContainerSummary {
                docker_id: c.id,
                name: c.name,
                status: docker_state_to_status(Some(&c.state)),
                image: c.image,
                created_at: (c.created > 0)
                    .then(|| chrono::DateTime::from_timestamp(c.created, 0))
                    .flatten()
                    .map(|t| t.to_rfc3339()),
                horcrux_id: c.horcrux_id,
            })
            .collect();
        debug!("Listed {} containers via the engine client", result.len());
        Ok(result)
    }

    /// Get container statistics
    pub async fn get_container_stats_api(
        &self,
        container_id: &str,
    ) -> Result<DockerContainerStats> {
        let s = E.stats(container_id).await?;
        Ok(DockerContainerStats {
            cpu_usage_percent: s.cpu_percent,
            memory_usage_bytes: s.memory_usage,
            memory_limit_bytes: s.memory_limit,
            network_rx_bytes: s.net_rx,
            network_tx_bytes: s.net_tx,
            block_read_bytes: s.block_read,
            block_write_bytes: s.block_write,
        })
    }

    /// Get container info
    pub async fn inspect_container_api(&self, container_id: &str) -> Result<DockerContainerInfo> {
        let i = E.inspect(container_id).await?;
        Ok(DockerContainerInfo {
            id: i.id,
            name: i.name,
            status: status_of(&i.state),
            image: i.image,
        })
    }
}

pub use super::HORCRUX_ID_LABEL;

/// Map a Docker/Podman state string to a Horcrux status.
pub fn docker_state_to_status(state: Option<&str>) -> ContainerStatus {
    match state {
        Some("running") | Some("restarting") => ContainerStatus::Running,
        Some("paused") => ContainerStatus::Paused,
        Some("exited") | Some("stopped") | Some("created") | Some("dead") => {
            ContainerStatus::Stopped
        }
        _ => ContainerStatus::Unknown,
    }
}

/// One container as reported by the Docker daemon.
#[derive(Debug, Clone)]
pub struct DockerContainerSummary {
    pub docker_id: String,
    pub name: String,
    pub status: ContainerStatus,
    pub image: String,
    pub created_at: Option<String>,
    /// Value of the `horcrux.id` label, if Horcrux created it.
    pub horcrux_id: Option<String>,
}

/// Docker container statistics
#[derive(Debug, Clone)]
pub struct DockerContainerStats {
    pub cpu_usage_percent: f64,
    pub memory_usage_bytes: u64,
    pub memory_limit_bytes: u64,
    pub network_rx_bytes: u64,
    pub network_tx_bytes: u64,
    pub block_read_bytes: u64,
    pub block_write_bytes: u64,
}

/// Docker container information
#[derive(Debug, Clone)]
pub struct DockerContainerInfo {
    pub id: String,
    pub name: String,
    pub status: ContainerStatus,
    pub image: String,
}
