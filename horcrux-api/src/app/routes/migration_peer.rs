//! Registration of `api::migration_peer::routes` (one line per route lives in that module).

use crate::app::*;

pub async fn routes(state: &Arc<AppState>) -> anyhow::Result<Router<Arc<AppState>>> {
    let _ = state;
    Ok(api::migration_peer::routes())
}

/// Background tasks of this area, started once at boot (see routes/mod.rs).
pub fn start(state: &Arc<AppState>) {
    api::migration_peer::spawn_reaper(state.clone());
}
