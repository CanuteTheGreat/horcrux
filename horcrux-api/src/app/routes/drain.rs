//! Registration of `api::drain::routes` (one line per route lives in that module).
//! registry-cfg: feature = "cluster"

use crate::app::*;

pub async fn routes(state: &Arc<AppState>) -> anyhow::Result<Router<Arc<AppState>>> {
    let _ = state;
    Ok(api::drain::routes())
}

/// Background tasks of this area, started once at boot (see routes/mod.rs).
pub fn start(state: &Arc<AppState>) {
    api::drain::spawn(state.clone());
}
