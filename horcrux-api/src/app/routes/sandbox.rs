//! Registration of the sandbox routes (moved verbatim from app/mod.rs).

use crate::app::*;

pub async fn routes(state: &Arc<AppState>) -> anyhow::Result<Router<Arc<AppState>>> {
    let _ = state;
    Ok(sandbox_routes())
}

fn sandbox_routes() -> Router<Arc<AppState>> {
    #[cfg(feature = "qemu")]
    return api::sandbox::routes();
    #[cfg(not(feature = "qemu"))]
    Router::new()
}
