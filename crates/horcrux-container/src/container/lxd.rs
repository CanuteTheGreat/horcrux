//! LXD container integration, through the typed engine client (`super::engine`, the LXD REST API on its unix socket, asked by
//! the helper): no `lxc` command, and no `lxd` group for the API account.
//! LXD can manage both VMs and containers - this module handles containers
use super::engine::Engine;
use super::Container;
use horcrux_common::{ContainerConfig, ContainerRuntime, ContainerStatus, Result};
use tracing::{error, info};

const E: Engine = Engine::LXD;

/// LXD container manager
pub struct LxdContainerManager {}

impl Default for LxdContainerManager {
    fn default() -> Self {
        Self::new()
    }
}

impl LxdContainerManager {
    pub fn new() -> Self {
        Self {}
    }

    /// Create a new LXD container
    pub async fn create_container(&self, config: &ContainerConfig) -> Result<Container> {
        info!(
            "Creating LXD container: {} (ID: {})",
            config.name, config.id
        );

        // The image the user chose in the form (it used to be ignored and
        // every container became Ubuntu 22.04).
        let mut spec = super::engine::spec_from_config(&ContainerConfig {
            rootfs: super::instance_image(&config.rootfs),
            options: Default::default(),
            ..config.clone()
        })?;
        spec.command.clear();
        E.create(spec).await.map_err(|e| {
            error!("lxc init failed: {}", e);
            horcrux_common::Error::System(format!("Failed to create LXD container: {}", e))
        })?;

        info!("LXD container {} created successfully", config.id);

        Ok(Container {
            id: config.id.clone(),
            name: config.name.clone(),
            runtime: ContainerRuntime::Lxd,
            memory: config.memory,
            cpus: config.cpus,
            rootfs: format!("/var/lib/lxd/containers/{}", config.name),
            status: ContainerStatus::Stopped,
            options: config.options.clone(),
            created_at: Some(chrono::Utc::now().to_rfc3339()),
            lxc: None,
        })
    }

    /// Start an LXD container
    pub async fn start_container(&self, container: &Container) -> Result<()> {
        info!(
            "Starting LXD container: {} (ID: {})",
            container.name, container.id
        );

        if container.status == ContainerStatus::Running {
            return Err(horcrux_common::Error::InvalidConfig(format!(
                "Container {} is already running",
                container.id
            )));
        }

        E.start(&container.name).await.map_err(|e| {
            error!("lxc start failed: {}", e);
            horcrux_common::Error::System(format!("Failed to start LXD container: {}", e))
        })?;

        info!("LXD container {} started successfully", container.id);
        Ok(())
    }

    /// Stop an LXD container
    pub async fn stop_container(&self, container: &Container) -> Result<()> {
        info!(
            "Stopping LXD container: {} (ID: {})",
            container.name, container.id
        );

        if container.status == ContainerStatus::Stopped {
            return Err(horcrux_common::Error::InvalidConfig(format!(
                "Container {} is already stopped",
                container.id
            )));
        }

        // Stop = force off; a plain stop waits forever for a guest that ignores it
        E.stop(&container.name, None, true, false)
            .await
            .map_err(|e| {
                error!("lxc stop failed: {}", e);
                horcrux_common::Error::System(format!("Failed to stop LXD container: {}", e))
            })?;

        info!("LXD container {} stopped successfully", container.id);
        Ok(())
    }

    /// Delete an LXD container
    pub async fn delete_container(&self, container: &Container) -> Result<()> {
        info!(
            "Deleting LXD container: {} (ID: {})",
            container.name, container.id
        );

        if container.status == ContainerStatus::Running {
            return Err(horcrux_common::Error::InvalidConfig(format!(
                "Cannot delete running container {}. Stop it first.",
                container.id
            )));
        }

        E.remove(&container.name, false, false).await.map_err(|e| {
            error!("lxc delete failed: {}", e);
            horcrux_common::Error::System(format!("Failed to delete LXD container: {}", e))
        })?;

        info!("LXD container {} deleted successfully", container.id);
        Ok(())
    }

    /// Pause/freeze a container
    pub async fn pause_container(&self, container: &Container) -> Result<()> {
        E.pause(&container.name)
            .await
            .map_err(|e| horcrux_common::Error::System(format!("Failed to pause container: {}", e)))
    }

    /// Resume/unfreeze a container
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
    pub async fn clone_container(&self, source: &str, target: &str, snapshot: bool) -> Result<()> {
        E.copy_instance(source, target, snapshot)
            .await
            .map(drop)
            .map_err(|e| horcrux_common::Error::System(format!("Failed to clone container: {}", e)))
    }
}
