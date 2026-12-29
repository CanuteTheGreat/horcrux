//! Registration of the domain routes (moved verbatim from app/mod.rs).

use crate::app::*;

pub async fn routes(state: &Arc<AppState>) -> anyhow::Result<Router<Arc<AppState>>> {
    let _ = state;
    Ok(domain_routes())
}

fn domain_routes() -> Router<Arc<AppState>> {
    #[cfg(feature = "qemu")]
    return api::domains::routes();
    #[cfg(not(feature = "qemu"))]
    Router::new()
}
