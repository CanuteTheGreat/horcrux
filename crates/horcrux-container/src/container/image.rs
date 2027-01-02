//! Container image management (Docker + Podman), through the typed engine client (`super::engine::Engine`): no engine command line, no
//! engine socket in the API account. With `HORCRUX_HELPER=on` the helper owns the socket and applies its policy; with the switch off the
//! same calls run in this process against the engine's socket.
use super::engine::Engine;
use horcrux_common::Result;
use serde::{Deserialize, Serialize};
use tracing::info;

/// Runtime-agnostic image summary returned to the API/UI layer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageInfo {
    pub id: String,
    pub repo_tags: Vec<String>,
    pub size: i64,
    pub created: i64,
}

/// A line of progress while pulling an image. The engine call answers when the pull is done, so the lines are the start and the end.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PullProgress {
    pub status: String,
    pub id: Option<String>,
    pub progress: Option<String>,
}

/// The images of one engine.
pub struct EngineImageManager {
    engine: Engine,
}

impl EngineImageManager {
    pub fn new(engine: Engine) -> Self {
        Self { engine }
    }

    pub async fn list_images(&self) -> Result<Vec<ImageInfo>> {
        Ok(self
            .engine
            .images()
            .await?
            .into_iter()
            .map(|i| ImageInfo {
                id: i.id,
                repo_tags: i.tags,
                size: i.size as i64,
                created: i.created,
            })
            .collect())
    }

    pub async fn pull_image<F>(&self, name: &str, tag: &str, mut on_progress: F) -> Result<()>
    where
        F: FnMut(PullProgress) + Send,
    {
        let image = format!("{name}:{tag}");
        on_progress(PullProgress {
            status: format!("Pulling {image}"),
            id: None,
            progress: None,
        });
        self.engine.pull(&image).await?;
        on_progress(PullProgress {
            status: format!("Pulled {image}"),
            id: None,
            progress: None,
        });
        info!("Pulled image {image}");
        Ok(())
    }

    pub async fn remove_image(&self, id: &str, force: bool) -> Result<()> {
        self.engine.remove_image(id, force).await
    }

    pub async fn inspect_image(&self, id: &str) -> Result<serde_json::Value> {
        self.engine.image_inspect(id).await
    }

    pub async fn tag_image(&self, id: &str, repo: &str, tag: &str) -> Result<()> {
        self.engine.tag_image(id, &format!("{repo}:{tag}")).await
    }
}

pub struct ImageManager {
    pub docker: EngineImageManager,
    pub podman: EngineImageManager,
}

impl Default for ImageManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ImageManager {
    pub fn new() -> Self {
        Self {
            docker: EngineImageManager::new(Engine::DOCKER),
            podman: EngineImageManager::new(Engine::PODMAN),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_info_round_trips_through_json() {
        let info = ImageInfo {
            id: "sha256:abc".to_string(),
            repo_tags: vec!["nginx:latest".to_string()],
            size: 12345,
            created: 1700000000,
        };
        let json = serde_json::to_string(&info).unwrap();
        let back: ImageInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(back.id, info.id);
        assert_eq!(back.repo_tags, info.repo_tags);
    }

    #[test]
    fn image_manager_constructs_both_backends() {
        let _ = ImageManager::new();
    }
}
