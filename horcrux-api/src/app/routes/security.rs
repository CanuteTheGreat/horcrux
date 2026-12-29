//! Registration of `api::security::routes` (one line per route lives in that module).

use crate::app::*;

pub async fn routes(state: &Arc<AppState>) -> anyhow::Result<Router<Arc<AppState>>> {
    let _ = state;
    Ok(api::security::routes())
}

/// Background tasks of this area, started once at boot (see routes/mod.rs).
pub fn start(state: &Arc<AppState>) {
    api::security::spawn_scheduler(state.clone());
    api::security::activity::spawn_detector(state.clone());
    api::security::pentest::spawn_background(state.clone());
    // Upgrade: drop old seed copies, watch seeds of running guests.
    {
        let st = state.clone();
        tokio::spawn(async move { api::security::guest_secrets::migrate_existing(&st).await });
    }
}
