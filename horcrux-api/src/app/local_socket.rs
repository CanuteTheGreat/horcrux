//! The router behind the root-only local admin socket.
//!
//! One source of truth: the socket serves exactly the routes of the HTTPS
//! API (`protected_routes` in `run`), plus the few routes that exist only
//! on the socket. Only the front door differs: instead of a login the
//! caller is root on this host (peer uid 0, socket mode 0600, checked where
//! the connection is accepted) and is known as `root@local-socket` to the
//! audit log, the access log and the task log. A route that this version
//! does not have answers a JSON 404 saying so.
use crate::api;
use crate::middleware::auth::AuthUser;
use crate::middleware::rbac::rbac_middleware;
use crate::AppState;
use axum::extract::{ConnectInfo, Request};
use axum::middleware::{from_fn, from_fn_with_state, Next};
use axum::response::Response;
use axum::Router;
use std::net::SocketAddr;
use std::sync::Arc;

/// Stamp the request as root on this host. Only this layer can produce the
/// identity (it is never read from a header).
async fn local_root_identity(mut request: Request, next: Next) -> Response {
    request.extensions_mut().insert(AuthUser::local_root());
    next.run(request).await
}

async fn unknown_route(request: Request) -> Response {
    crate::static_ui::route_not_found(request.method(), request.uri().path())
}

/// `routes` is the HTTPS API's protected router, before its layers.
pub(crate) fn router(
    routes: Router,
    state: &Arc<AppState>,
    access_log: Arc<api::access_log::AccessLog>,
) -> Router {
    let routes = routes.merge(api::occlumency_policy::local_routes().with_state(state.clone()));
    let layered = routes
        .layer(from_fn(api::tasks::record_guest_actions))
        .layer(from_fn_with_state(state.clone(), super::sandbox_protection))
        .layer(from_fn_with_state(state.clone(), super::domain_protection))
        .layer(from_fn_with_state(
            state.clone(),
            rbac_middleware::<AppState>,
        ))
        .layer(from_fn(api::access_log::identify))
        .layer(from_fn(local_root_identity))
        .layer(from_fn(move |conn_info, req, next| {
            api::access_log::record_middleware(access_log.clone(), conn_info, req, next)
        }))
        // A unix socket has no peer address; the access log wants one.
        .layer(axum::Extension(ConnectInfo(SocketAddr::from((
            [127, 0, 0, 1],
            0,
        )))));
    // The API description is public on HTTPS too (`horcrux api` reads it).
    // What the running service is: the CLI asks it after a request an older service does not know
    // (`GET /api/version`, and the uptime in `/api/health/detailed` for a service too old to say).
    let public_status = Router::new()
        .route(
            "/api/version",
            axum::routing::get(api::system_admin::versions::public_version),
        )
        .route(
            "/api/health/detailed",
            axum::routing::get(super::health_detailed),
        )
        .with_state(state.clone());
    Router::new()
        .merge(layered)
        .merge(public_status)
        .merge(crate::openapi::openapi_routes())
        .fallback(unknown_route)
}
