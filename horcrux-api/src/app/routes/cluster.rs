//! Registration of the cluster routes (moved verbatim from app/mod.rs).
//! registry-cfg: feature = "cluster"

use crate::app::*;

pub async fn routes(state: &Arc<AppState>) -> anyhow::Result<Router<Arc<AppState>>> {
    let _ = state;
    Ok(cluster_routes())
}

/// Build cluster-related routes (nodes, HA) (USE=cluster)
#[cfg(feature = "cluster")]
fn cluster_routes() -> Router<Arc<AppState>> {
    Router::new()
        // Cluster management
        .route("/api/cluster/status", get(get_cluster_status))
        .route("/api/cluster/local-usage", get(get_local_node_usage))
        .route("/api/cluster/nodes", get(list_cluster_nodes))
        .route(
            "/api/cluster/nodes/:name",
            post(add_cluster_node).delete(remove_cluster_node),
        )
        .route(
            "/api/cluster/nodes/:name/priority",
            axum::routing::patch(set_node_priority),
        )
        .route(
            "/api/cluster/nodes/:name/caps",
            axum::routing::put(set_node_caps),
        )
        .route(
            "/api/cluster/nodes/:name/migration-targets",
            get(get_migration_targets),
        )
        .route("/api/cluster/nics", get(get_local_nics))
        .route("/api/cluster/cpu-groups", get(get_cpu_groups))
        .route("/api/cluster/power/plan", post(plan_cluster_power))
        .route("/api/cluster/power/status", get(get_cluster_power_status))
        .route("/api/cluster/power/wake", post(wake_cluster_node))
        .route("/api/cluster/power/bmc-on", post(bmc_power_on_node))
        .route("/api/cluster/power/down", post(power_down_node))
        .route(
            "/api/cluster/power/auto",
            get(get_power_auto).put(set_power_auto),
        )
        .route("/api/cluster/quorum/plan", get(get_quorum_plan))
        .route(
            "/api/cluster/quorum/qdevice",
            get(get_qdevice).put(set_qdevice),
        )
        .route("/api/cluster/architecture", get(get_cluster_architecture))
        .route("/api/cluster/find-node", post(find_best_node_for_vm))
        // HA (High Availability) endpoints
        .route("/api/ha/resources", get(list_ha_resources))
        .route("/api/ha/resources", post(add_ha_resource))
        .route("/api/ha/resources/:vm_id", delete(remove_ha_resource))
        .route("/api/ha/status", get(get_ha_status))
        .route("/api/ha/groups", post(create_ha_group))
        .route("/api/ha/groups", get(list_ha_groups))
        .route("/api/ha/groups/:name", put(update_ha_group))
        .route("/api/ha/groups/:name", delete(delete_ha_group))
        .route(
            "/api/ha/groups/:name/resources",
            post(assign_ha_group_resource),
        )
}
