//! Registration of the storage routes (moved verbatim from app/mod.rs).

use crate::app::*;

pub async fn routes(state: &Arc<AppState>) -> anyhow::Result<Router<Arc<AppState>>> {
    let _ = state;
    Ok(storage_routes())
}

/// Build storage-related routes (pools, GPU, TLS, Vault)
fn storage_routes() -> Router<Arc<AppState>> {
    Router::new()
        // Storage pool endpoints
        .route("/api/storage/pools", get(list_storage_pools))
        .route("/api/storage/pools/:id", get(get_storage_pool))
        .route("/api/storage/pools", post(add_storage_pool))
        .route("/api/storage/pools/:id", delete(remove_storage_pool))
        .route("/api/storage/pools/:id", put(update_storage_pool))
        // GPU passthrough endpoints
        .route("/api/gpu/devices", get(list_gpu_devices))
        .route("/api/gpu/devices/scan", post(scan_gpu_devices))
        .route("/api/gpu/devices/:pci_address", get(get_gpu_device))
        .route(
            "/api/gpu/devices/:pci_address/bind-vfio",
            post(bind_gpu_to_vfio),
        )
        .route(
            "/api/gpu/devices/:pci_address/unbind-vfio",
            post(unbind_gpu_from_vfio),
        )
        .route(
            "/api/gpu/devices/:pci_address/iommu-group",
            get(get_gpu_iommu_group),
        )
        .route("/api/gpu/iommu-status", get(check_iommu_status))
        // Vault endpoints
        .route("/api/vault/config", get(get_vault_config))
        .route("/api/vault/config", post(update_vault_config))
        .route("/api/vault/secret/:path", get(read_vault_secret))
        .route("/api/vault/secret/:path", post(write_vault_secret))
        .route("/api/vault/secret/:path", delete(delete_vault_secret))
        .route("/api/vault/secrets/:path", get(list_vault_secrets))
}
