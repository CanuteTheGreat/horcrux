//! Container volume management (Docker + Podman), through the typed engine client (`super::engine::Engine`): no engine command line and
//! no engine socket in the API account. Volumes are created with the helper's `horcrux.managed` label and only those are removed.
use super::engine::Engine;
use horcrux_common::{Error, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VolumeInfo {
    pub name: String,
    pub driver: String,
    pub mountpoint: String,
}

/// The volumes of one engine.
pub struct EngineVolumeManager {
    engine: Engine,
}

impl EngineVolumeManager {
    pub fn new(engine: Engine) -> Self {
        Self { engine }
    }

    pub async fn list_volumes(&self) -> Result<Vec<VolumeInfo>> {
        Ok(self
            .engine
            .volumes()
            .await?
            .into_iter()
            .map(|v| VolumeInfo {
                name: v.name,
                driver: v.driver,
                mountpoint: v.mountpoint,
            })
            .collect())
    }

    /// Only the `local` driver: a volume plugin is a program of its own that runs as root, so it is not named through the API.
    pub async fn create_volume(&self, name: &str, driver: Option<&str>) -> Result<VolumeInfo> {
        if let Some(d) = driver.filter(|d| !d.is_empty() && *d != "local") {
            return Err(Error::Validation(format!(
                "volume driver '{d}' is not available: only the local driver is"
            )));
        }
        self.engine.volume_create(name).await?;
        let v = self.engine.volume_inspect(name).await.ok();
        Ok(VolumeInfo {
            name: name.to_string(),
            driver: "local".to_string(),
            mountpoint: v
                .and_then(|v| v["Mountpoint"].as_str().map(str::to_string))
                .unwrap_or_default(),
        })
    }

    /// `force` is not passed on: the engine refuses a volume that is in use, and so does the helper.
    pub async fn remove_volume(&self, name: &str, _force: bool) -> Result<()> {
        self.engine.volume_remove(name).await
    }

    pub async fn inspect_volume(&self, name: &str) -> Result<serde_json::Value> {
        self.engine.volume_inspect(name).await
    }
}

pub struct VolumeManager {
    pub docker: EngineVolumeManager,
    pub podman: EngineVolumeManager,
}

impl Default for VolumeManager {
    fn default() -> Self {
        Self::new()
    }
}

impl VolumeManager {
    pub fn new() -> Self {
        Self {
            docker: EngineVolumeManager::new(Engine::DOCKER),
            podman: EngineVolumeManager::new(Engine::PODMAN),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_info_round_trips_through_json() {
        let v = VolumeInfo {
            name: "myvol".to_string(),
            driver: "local".to_string(),
            mountpoint: "/var/lib/docker/volumes/myvol/_data".to_string(),
        };
        let json = serde_json::to_string(&v).unwrap();
        let back: VolumeInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(back.name, v.name);
        assert_eq!(back.driver, v.driver);
    }

    #[test]
    fn volume_manager_constructs_both_backends() {
        let _ = VolumeManager::new();
    }
}
