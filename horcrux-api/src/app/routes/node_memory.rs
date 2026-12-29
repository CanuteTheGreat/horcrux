//! Registration of `api::node_memory::routes` (one line per route lives in that module).

use crate::app::*;

pub async fn routes(state: &Arc<AppState>) -> anyhow::Result<Router<Arc<AppState>>> {
    let _ = state;
    Ok(api::node_memory::routes())
}

/// Background tasks of this area, started once at boot (see routes/mod.rs).
pub fn start(state: &Arc<AppState>) {
    api::node_memory::spawn(state.clone());
    api::node_memory::spawn_oom_guard(state.clone());
    api::node_memory::spawn_history(state.clone());
}
