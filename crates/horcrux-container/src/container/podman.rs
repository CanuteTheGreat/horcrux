//! Podman container integration, through the typed engine client (`super::engine`): no `podman` command. Podman's API socket belongs
//! to the helper, like Docker's.
use super::engine::{spec_from_config, status_of, Engine};
use super::Container;
use horcrux_common::{ContainerConfig, ContainerRuntime, ContainerStatus, Result};
use tracing::{error, info};

const E: Engine = Engine::PODMAN;

/// A container as `podman ps` lists it.
#[derive(Debug, Clone)]
pub struct PodmanSummary {
    pub name: String,
    pub status: ContainerStatus,
    pub image: String,
    pub created_at: Option<String>,
    pub horcrux_id: Option<String>,
}

/// Podman container manager
pub struct PodmanManager {}

impl Default for PodmanManager {
    fn default() -> Self {
        Self::new()
    }
}

impl PodmanManager {
    pub fn new() -> Self {
        Self {}
    }

    /// Every container `podman` knows (running or not), for reconciling the
    /// API's map after a restart. Err when podman is not usable here.
    pub async fn list_live(&self) -> Result<Vec<PodmanSummary>> {
        Ok(E.list(true)
            .await?
            .containers
            .into_iter()
            .map(|c| PodmanSummary {
                status: status_of(&c.state),
                image: c.image,
                created_at: (c.created > 0)
                    .then(|| chrono::DateTime::from_timestamp(c.created, 0))
                    .flatten()
                    .map(|t| t.to_rfc3339()),
                horcrux_id: c.horcrux_id,
                name: c.name,
            })
            .collect())
    }

    /// Create a new Podman container
    pub async fn create_container(&self, config: &ContainerConfig) -> Result<Container> {
        info!(
            "Creating Podman container: {} (ID: {})",
            config.name, config.id
        );
        let created = E
            .create_pulling(spec_from_config(config)?)
            .await
            .map_err(|e| {
                error!("podman create failed: {}", e);
                super::runtime_failure(
                    "Podman",
                    "Failed to create Podman container",
                    &e.to_string(),
                )
            })?;
        info!(
            "Podman container {} created successfully (Podman ID: {})",
            config.id, created.id
        );

        Ok(Container {
            id: config.id.clone(),
            name: config.name.clone(),
            runtime: ContainerRuntime::Podman,
            memory: config.memory,
            cpus: config.cpus,
            rootfs: config.rootfs.clone(),
            status: ContainerStatus::Stopped,
            options: config.options.clone(),
            created_at: Some(chrono::Utc::now().to_rfc3339()),
            lxc: None,
        })
    }

    /// Start a Podman container
    pub async fn start_container(&self, container: &Container) -> Result<()> {
        info!(
            "Starting Podman container: {} (ID: {})",
            container.name, container.id
        );

        if container.status == ContainerStatus::Running {
            return Err(horcrux_common::Error::InvalidConfig(format!(
                "Container {} is already running",
                container.id
            )));
        }

        E.start(&container.name).await.map_err(|e| {
            error!("podman start failed: {}", e);
            super::runtime_failure("Podman", "Failed to start Podman container", &e.to_string())
        })?;

        info!("Podman container {} started successfully", container.id);
        Ok(())
    }

    /// Stop a Podman container
    pub async fn stop_container(&self, container: &Container) -> Result<()> {
        info!(
            "Stopping Podman container: {} (ID: {})",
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
                error!("podman stop failed: {}", e);
                horcrux_common::Error::System(format!("Failed to stop Podman container: {}", e))
            })?;

        info!("Podman container {} stopped successfully", container.id);
        Ok(())
    }

    /// Delete a Podman container
    pub async fn delete_container(&self, container: &Container) -> Result<()> {
        info!(
            "Deleting Podman container: {} (ID: {})",
            container.name, container.id
        );

        // Podman allows removing running containers with -f, but we'll enforce stopping first
        if container.status == ContainerStatus::Running {
            return Err(horcrux_common::Error::InvalidConfig(format!(
                "Cannot delete running container {}. Stop it first.",
                container.id
            )));
        }

        E.remove(&container.name, false, false).await.map_err(|e| {
            error!("podman rm failed: {}", e);
            horcrux_common::Error::System(format!("Failed to delete Podman container: {}", e))
        })?;

        info!("Podman container {} deleted successfully", container.id);
        Ok(())
    }

    /// Check if Podman is available: does its engine answer (the helper asks the socket)
    pub fn check_podman_available() -> bool {
        E.call_blocking::<super::engine::EngineVersion>(super::engine::EngineCall::Version {})
            .is_ok()
    }

    /// Get Podman version
    pub async fn get_podman_version() -> Result<String> {
        let v = E.version().await?;
        Ok(format!("podman version {}", v.version))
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
        // Podman doesn't have native clone, so we commit and create new container
        E.commit(source, &format!("{}-image", target.to_lowercase()))
            .await
            .map(drop)
            .map_err(|e| {
                horcrux_common::Error::System(format!("Failed to commit container: {}", e))
            })
    }
}
