//! Registration of the network routes (moved verbatim from app/mod.rs).

use crate::app::*;

pub async fn routes(state: &Arc<AppState>) -> anyhow::Result<Router<Arc<AppState>>> {
    let _ = state;
    Ok(network_routes())
}

/// Build firewall routes (CNI networks and network policies: api/sdn_cni.rs)
fn network_routes() -> Router<Arc<AppState>> {
    Router::new()
        // Firewall endpoints
        .route("/api/firewall/rules", get(list_firewall_rules))
        .route("/api/firewall/rules", post(add_firewall_rule))
        .route("/api/firewall/rules/:id", delete(delete_firewall_rule))
        .route("/api/firewall/security-groups", get(list_security_groups))
        .route(
            "/api/firewall/security-groups/:name",
            get(get_security_group),
        )
        .route("/api/firewall/:scope/apply", post(apply_firewall_rules))
}
