//! Incus container integration, through the typed engine client (`super::engine`, the Incus REST API on its unix socket, asked by
//! the helper): no `incus` command, and no `incus-admin` group for the API account.
//! Incus can manage both VMs and containers - this module handles containers
//!
//! Note: this module is future-ready but not yet integrated into the main API.
//! It will be activated when Incus container management is added to the platform.
use super::engine::Engine;
use super::Container;
use horcrux_common::{ContainerConfig, ContainerRuntime, ContainerStatus, Result};
use tracing::{error, info};

const E: Engine = Engine::INCUS;

/// Incus container manager
#[allow(dead_code)]
pub struct IncusContainerManager {}

#[allow(dead_code)]
impl Default for IncusContainerManager {
    fn default() -> Self {
        Self::new()
    }
}

#[allow(dead_code)]
impl IncusContainerManager {
    pub fn new() -> Self {
        Self {}
    }

    /// Create a new Incus container
    pub async fn create_container(&self, config: &ContainerConfig) -> Result<Container> {
        info!(
            "Creating Incus container: {} (ID: {})",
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
            error!("incus init failed: {}", e);
            horcrux_common::Error::System(format!("Failed to create Incus container: {}", e))
        })?;

        info!("Incus container {} created successfully", config.id);

        Ok(Container {
            id: config.id.clone(),
            name: config.name.clone(),
            runtime: ContainerRuntime::Incus,
            memory: config.memory,
            cpus: config.cpus,
            rootfs: format!("/var/lib/incus/containers/{}", config.name),
            status: ContainerStatus::Stopped,
            options: config.options.clone(),
            created_at: Some(chrono::Utc::now().to_rfc3339()),
            lxc: None,
        })
    }

    /// Start an Incus container
    pub async fn start_container(&self, container: &Container) -> Result<()> {
        info!(
            "Starting Incus container: {} (ID: {})",
            container.name, container.id
        );

        if container.status == ContainerStatus::Running {
            return Err(horcrux_common::Error::InvalidConfig(format!(
                "Container {} is already running",
                container.id
            )));
        }

        E.start(&container.name).await.map_err(|e| {
            error!("incus start failed: {}", e);
            horcrux_common::Error::System(format!("Failed to start Incus container: {}", e))
        })?;

        info!("Incus container {} started successfully", container.id);
        Ok(())
    }

    /// Stop an Incus container
    pub async fn stop_container(&self, container: &Container) -> Result<()> {
        info!(
            "Stopping Incus container: {} (ID: {})",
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
                error!("incus stop failed: {}", e);
                horcrux_common::Error::System(format!("Failed to stop Incus container: {}", e))
            })?;

        info!("Incus container {} stopped successfully", container.id);
        Ok(())
    }

    /// Delete an Incus container
    pub async fn delete_container(&self, container: &Container) -> Result<()> {
        info!(
            "Deleting Incus container: {} (ID: {})",
            container.name, container.id
        );

        if container.status == ContainerStatus::Running {
            return Err(horcrux_common::Error::InvalidConfig(format!(
                "Cannot delete running container {}. Stop it first.",
                container.id
            )));
        }

        E.remove(&container.name, false, false).await.map_err(|e| {
            error!("incus delete failed: {}", e);
            horcrux_common::Error::System(format!("Failed to delete Incus container: {}", e))
        })?;

        info!("Incus container {} deleted successfully", container.id);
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
