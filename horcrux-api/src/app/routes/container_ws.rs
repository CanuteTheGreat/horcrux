//! Registration of the container ws routes (moved verbatim from app/mod.rs).
//! registry-cfg: any(feature = "docker", feature = "podman", feature = "lxc", feature = "lxd", feature = "incus")

use crate::app::*;

pub async fn routes(state: &Arc<AppState>) -> anyhow::Result<Router<Arc<AppState>>> {
    let _ = state;
    Ok(container_ws_routes())
}

/// Ticket-issuing routes for the container WebSocket endpoints (logs,
/// interactive exec, events feed). The actual WebSocket upgrade endpoints
/// are registered directly on the app router (public, ticket-authenticated
/// - see console's `/api/console/*/ws/:ticket` for the exact same pattern).
#[cfg(any(
    feature = "docker",
    feature = "podman",
    feature = "lxc",
    feature = "lxd",
    feature = "incus"
))]
fn container_ws_ticket_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/api/containers/:id/logs-ticket",
            post(create_container_logs_ticket),
        )
        .route(
            "/api/containers/:id/exec-ticket",
            post(create_container_exec_ticket),
        )
        .route(
            "/api/containers/events-ticket",
            post(create_container_events_ticket),
        )
        .route(
            "/api/containers/:id/console-ticket",
            post(create_container_console_ticket),
        )
}

/// Container log/exec/console WebSockets and their tickets: Docker/Podman
/// and (lane J) LXC consoles, so they must exist in an lxc-only build too.
#[cfg(any(
    feature = "docker",
    feature = "podman",
    feature = "lxc",
    feature = "lxd",
    feature = "incus"
))]
fn container_ws_routes() -> Router<Arc<AppState>> {
    Router::new()
        .merge(container_ws_ticket_routes())
        // Container logs/exec/events WebSocket endpoints (ticket-authenticated,
        // same pattern as the VNC/serial console WebSockets).
        .route(
            "/api/containers/ws/logs/:ticket_id",
            get(container_logs_websocket_handler),
        )
        .route(
            "/api/containers/ws/exec/:ticket_id",
            get(container_exec_websocket_handler),
        )
        .route(
            "/api/containers/ws/events/:ticket_id",
            get(container_events_websocket_handler),
        )
        .route(
            "/api/containers/ws/console/:ticket_id",
            get(container_console_websocket_handler),
        )
        .layer(axum_middleware::from_fn(features::oci_runtime_gate))
}
