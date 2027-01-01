//! Docker/Podman **container-runtime** network management.
//!
//! This is scoped strictly to `docker network ...` / `podman network ...`
//! style bridge networks that containers attach to - it is unrelated to
//! Horcrux's own SDN/CNI networking (`src/sdn/cni`, wired into
//! `/api/cni/*` in `main.rs`), which manages VM/container network
//! namespaces at the host level. Do not merge these two concerns.
//!
//! Every call is a typed call of the engine client (`super::engine`); the helper only changes networks that carry the
//! `horcrux.managed=1` label, creates only default-driver bridge networks and refuses the host network.
use super::engine::{Engine, NetworkSpec};
use horcrux_common::{Error, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetworkInfo {
    pub id: String,
    pub name: String,
    pub driver: String,
    pub scope: String,
}

async fn list(e: Engine) -> Result<Vec<NetworkInfo>> {
    Ok(e.networks()
        .await?
        .into_iter()
        .map(|n| NetworkInfo {
            id: n.id,
            name: n.name,
            driver: n.driver,
            scope: "local".to_string(),
        })
        .collect())
}

async fn create(e: Engine, name: &str, driver: Option<&str>) -> Result<String> {
    if driver.is_some_and(|d| d != "bridge") {
        return Err(Error::Validation(format!(
            "network driver {:?} is not available: container networks are bridge networks",
            driver.unwrap_or_default()
        )));
    }
    let spec = NetworkSpec {
        name: super::engine::EngineName::new(name).map_err(|e| Error::Validation(e.to_string()))?,
        subnet: None,
        gateway: None,
        internal: false,
        labels: vec![],
    };
    e.network_create(spec)
        .await
        .map(|c| c.id)
        .map_err(|x| Error::System(format!("network create failed: {x}")))
}

async fn inspect(e: Engine, id: &str) -> Result<serde_json::Value> {
    let n = e.network_inspect(id).await?;
    Ok(serde_json::json!({
        "Id": n.id,
        "Name": n.name,
        "Driver": n.driver,
        "Scope": "local",
        "Internal": n.internal,
        "IPAM": {"Config": n.subnets.iter().map(|s| serde_json::json!({"Subnet": s})).collect::<Vec<_>>()},
        "Containers": n.containers,
        "Managed": n.managed,
    }))
}

macro_rules! manager {
    ($(#[$m:meta])* $name:ident, $engine:expr) => {
        $(#[$m])*
        pub struct $name;

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl $name {
            pub fn new() -> Self {
                Self
            }
            pub async fn list_networks(&self) -> Result<Vec<NetworkInfo>> {
                list($engine).await
            }
            pub async fn create_network(&self, name: &str, driver: Option<&str>) -> Result<String> {
                create($engine, name, driver).await
            }
            pub async fn remove_network(&self, id: &str) -> Result<()> {
                $engine.network_remove(id).await
            }
            pub async fn inspect_network(&self, id: &str) -> Result<serde_json::Value> {
                inspect($engine, id).await
            }
            pub async fn connect_container(&self, network_id: &str, container_id: &str) -> Result<()> {
                $engine.network_connect(network_id, container_id, &[]).await
            }
            pub async fn disconnect_container(
                &self,
                network_id: &str,
                container_id: &str,
                force: bool,
            ) -> Result<()> {
                $engine.network_disconnect(network_id, container_id, force).await
            }
        }
    };
}

manager!(DockerNetworkManager, Engine::DOCKER);
manager!(
    /// Podman container networks (the compatible API of Podman's socket, as Docker's).
    PodmanNetworkManager,
    Engine::PODMAN
);

pub struct ContainerNetworkManager {
    pub docker: DockerNetworkManager,
    pub podman: PodmanNetworkManager,
}

impl Default for ContainerNetworkManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ContainerNetworkManager {
    pub fn new() -> Self {
        Self {
            docker: DockerNetworkManager::new(),
            podman: PodmanNetworkManager::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_info_round_trips_through_json() {
        let n = NetworkInfo {
            id: "abc123".to_string(),
            name: "mynet".to_string(),
            driver: "bridge".to_string(),
            scope: "local".to_string(),
        };
        let json = serde_json::to_string(&n).unwrap();
        let back: NetworkInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(back.name, n.name);
        assert_eq!(back.driver, n.driver);
    }

    #[test]
    fn container_network_manager_constructs_both_backends() {
        let _ = ContainerNetworkManager::new();
    }

    #[tokio::test]
    async fn only_the_bridge_driver_is_created() {
        let e = create(Engine::DOCKER, "n1", Some("macvlan"))
            .await
            .unwrap_err();
        assert!(matches!(e, Error::Validation(_)));
    }
}
