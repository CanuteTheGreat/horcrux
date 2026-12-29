//! Registration of `api::system_admin::routes` (one line per route lives in that module).

use crate::app::*;

pub async fn routes(state: &Arc<AppState>) -> anyhow::Result<Router<Arc<AppState>>> {
    Ok(api::system_admin::routes(state))
}

/// Background tasks of this area, started once at boot (see routes/mod.rs).
pub fn start(state: &Arc<AppState>) {
    api::system_admin::kernel_line::spawn_reconcile();
    #[cfg(feature = "cluster")]
    api::system_admin::update_policy::spawn_peer_poll(state.clone());
}
