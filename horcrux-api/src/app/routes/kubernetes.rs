//! Registration of the kubernetes routes (moved verbatim from app/mod.rs).
//! registry-cfg: feature = "kubernetes"

use crate::app::*;

pub async fn routes(state: &Arc<AppState>) -> anyhow::Result<Router<Arc<AppState>>> {
    let _ = state;
    Ok(kubernetes_routes())
}

/// Build Kubernetes-related routes (conditionally compiled)
#[cfg(feature = "kubernetes")]
fn kubernetes_routes() -> Router<Arc<AppState>> {
    Router::new()
        // Kubernetes cluster management
        .route("/api/k8s/clusters", get(k8s_list_clusters))
        .route("/api/k8s/clusters", post(k8s_connect_cluster))
        .route("/api/k8s/clusters/:cluster_id", get(k8s_get_cluster))
        .route("/api/k8s/clusters/:cluster_id", delete(k8s_delete_cluster))
        .route(
            "/api/k8s/clusters/:cluster_id/reconnect",
            post(k8s_reconnect_cluster),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/health",
            get(k8s_get_cluster_health),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/version",
            get(k8s_get_cluster_version),
        )
        // Kubernetes namespaces
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces",
            get(k8s_list_namespaces),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces",
            post(k8s_create_namespace),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace",
            get(k8s_get_namespace),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace",
            delete(k8s_delete_namespace),
        )
        // Kubernetes nodes
        .route("/api/k8s/clusters/:cluster_id/nodes", get(k8s_list_nodes))
        .route(
            "/api/k8s/clusters/:cluster_id/nodes/:node",
            get(k8s_get_node),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/nodes/:node/cordon",
            post(k8s_cordon_node),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/nodes/:node/uncordon",
            post(k8s_uncordon_node),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/nodes/:node/drain",
            post(k8s_drain_node),
        )
        // Kubernetes pods
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/pods",
            get(k8s_list_pods),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/pods/:pod",
            get(k8s_get_pod),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/pods/:pod",
            delete(k8s_delete_pod),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/pods/:pod/logs",
            get(k8s_get_pod_logs),
        )
        // Kubernetes deployments
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/deployments",
            get(k8s_list_deployments),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/deployments/:deployment",
            get(k8s_get_deployment),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/deployments/:deployment/scale",
            post(k8s_scale_deployment),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/deployments/:deployment/restart",
            post(k8s_restart_deployment),
        )
        // Kubernetes events
        .route("/api/k8s/clusters/:cluster_id/events", get(k8s_list_events))
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/events",
            get(k8s_list_namespace_events),
        )
        // Kubernetes services
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/services",
            get(k8s_list_services),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/services",
            post(k8s_create_service),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/services/:service",
            get(k8s_get_service),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/services/:service",
            delete(k8s_delete_service),
        )
        // Kubernetes ingresses
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/ingresses",
            get(k8s_list_ingresses),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/ingresses",
            post(k8s_create_ingress),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/ingresses/:ingress",
            get(k8s_get_ingress),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/ingresses/:ingress",
            delete(k8s_delete_ingress),
        )
        // Kubernetes configmaps
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/configmaps",
            get(k8s_list_configmaps),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/configmaps",
            post(k8s_create_configmap),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/configmaps/:name",
            get(k8s_get_configmap),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/configmaps/:name",
            delete(k8s_delete_configmap),
        )
        // Kubernetes secrets
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/secrets",
            get(k8s_list_secrets),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/secrets",
            post(k8s_create_secret),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/secrets/:name",
            get(k8s_get_secret),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/secrets/:name",
            delete(k8s_delete_secret),
        )
        // Kubernetes PVCs
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/pvcs",
            get(k8s_list_pvcs),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/pvcs",
            post(k8s_create_pvc),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/pvcs/:name",
            get(k8s_get_pvc),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/pvcs/:name",
            delete(k8s_delete_pvc),
        )
        // Kubernetes statefulsets
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/statefulsets",
            get(k8s_list_statefulsets),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/statefulsets/:name",
            get(k8s_get_statefulset),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/statefulsets/:name/scale",
            post(k8s_scale_statefulset),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/statefulsets/:name",
            delete(k8s_delete_statefulset),
        )
        // Kubernetes daemonsets
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/daemonsets",
            get(k8s_list_daemonsets),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/daemonsets/:name",
            get(k8s_get_daemonset),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/daemonsets/:name",
            delete(k8s_delete_daemonset),
        )
        // Kubernetes jobs
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/jobs",
            get(k8s_list_jobs),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/jobs/:name",
            get(k8s_get_job),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/jobs/:name",
            delete(k8s_delete_job),
        )
        // Kubernetes cronjobs
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/cronjobs",
            get(k8s_list_cronjobs),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/cronjobs/:name",
            get(k8s_get_cronjob),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/cronjobs/:name",
            delete(k8s_delete_cronjob),
        )
        // Kubernetes metrics
        .route(
            "/api/k8s/clusters/:cluster_id/metrics/nodes",
            get(k8s_get_node_metrics),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/metrics/pods",
            get(k8s_get_pod_metrics),
        )
    // Helm repositories/charts/releases: api::helm (merged in main()).
}
