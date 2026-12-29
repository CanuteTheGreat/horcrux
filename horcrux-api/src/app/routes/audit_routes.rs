//! Registration of the audit routes routes (moved verbatim from app/mod.rs).

use crate::app::*;

pub async fn routes(state: &Arc<AppState>) -> anyhow::Result<Router<Arc<AppState>>> {
    let _ = state;
    Ok(auth_protected_routes())
}

/// Audit log routes (users, roles, sessions and the rest of access control
/// live in `api::auth`).
fn auth_protected_routes() -> Router<Arc<AppState>> {
    Router::new()
        // Audit log endpoints
        .route("/api/audit/events", get(query_audit_events))
        .route("/api/audit/stats", get(get_audit_stats))
        .route("/api/audit/security-events", get(get_security_events))
        .route("/api/audit/failed-logins", get(get_failed_logins))
        .route("/api/audit/brute-force", get(detect_brute_force_attempts))
}
