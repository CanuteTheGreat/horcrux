//! Registration of the oci routes (moved verbatim from app/mod.rs).
//! registry-cfg: any(feature = "docker", feature = "podman")

use crate::app::*;

pub async fn routes(state: &Arc<AppState>) -> anyhow::Result<Router<Arc<AppState>>> {
    let _ = state;
    Ok(oci_routes())
}

/// Image management routes (Docker + Podman) - see container/image.rs.
/// Runtime is selected via `?runtime=docker|podman` query param, defaulting
/// to docker, consistent with Portainer's per-environment image view.
#[cfg(any(feature = "docker", feature = "podman"))]
fn image_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/images", get(list_images))
        .route("/api/images/pull", post(pull_image))
        .route("/api/images/:id", get(inspect_image))
        .route("/api/images/:id", delete(remove_image))
        .route("/api/images/:id/tag", post(tag_image))
}

/// Volume management routes - see container/volume.rs.
#[cfg(any(feature = "docker", feature = "podman"))]
fn volume_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/volumes", get(list_volumes))
        .route("/api/volumes", post(create_container_volume))
        .route("/api/volumes/:name", get(inspect_volume))
        .route("/api/volumes/:name", delete(remove_volume))
}

/// Container-runtime network routes (docker/podman bridge networks - not
/// Horcrux's own SDN/CNI, see container/cnetwork.rs).
#[cfg(any(feature = "docker", feature = "podman"))]
fn container_network_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/container-networks", get(list_container_networks))
        .route("/api/container-networks", post(create_container_network))
        .route(
            "/api/container-networks/:id",
            get(inspect_container_network),
        )
        .route(
            "/api/container-networks/:id",
            delete(remove_container_network),
        )
        .route(
            "/api/container-networks/:id/connect",
            post(connect_container_network),
        )
        .route(
            "/api/container-networks/:id/disconnect",
            post(disconnect_container_network),
        )
}

/// Compose/stack deployment routes - see container/stack.rs.
#[cfg(any(feature = "docker", feature = "podman"))]
fn stack_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/stacks", get(list_stacks))
        .route("/api/stacks", post(deploy_stack))
        .route("/api/stacks/:id", get(get_stack))
        .route("/api/stacks/:id", delete(remove_stack).put(update_stack))
        .route("/api/stacks/:id/start", post(start_stack))
        .route("/api/stacks/:id/stop", post(stop_stack))
}

/// Docker/Podman-only route groups (images, volumes, runtime networks,
/// stacks), behind the gate that refuses a `runtime` this build was
/// compiled without.
#[cfg(any(feature = "docker", feature = "podman"))]
fn oci_routes() -> Router<Arc<AppState>> {
    Router::new()
        .merge(image_routes())
        .merge(volume_routes())
        .merge(container_network_routes())
        .merge(stack_routes())
        .layer(axum_middleware::from_fn(features::oci_runtime_gate))
}
