//! Registration of the container routes (moved verbatim from app/mod.rs).

use crate::app::*;

pub async fn routes(state: &Arc<AppState>) -> anyhow::Result<Router<Arc<AppState>>> {
    let _ = state;
    Ok(container_routes())
}

/// Build container-related routes
fn container_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/containers", get(list_containers))
        .route("/api/containers", post(create_container))
        .route("/api/containers/:id", get(get_container))
        .route("/api/containers/:id", delete(delete_container))
        .route("/api/containers/:id/start", post(start_container))
        .route("/api/containers/:id/stop", post(stop_container))
        .route("/api/containers/:id/pause", post(pause_container))
        .route("/api/containers/:id/resume", post(resume_container))
        .route("/api/containers/:id/status", get(get_container_status))
        .route("/api/containers/:id/power", get(get_container_power))
        .route("/api/containers/:id/exec", post(exec_container_command))
        .route("/api/containers/:id/clone", post(clone_container))
}
