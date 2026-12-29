//! Registration of `api::ha_loop::routes` (one line per route lives in that module).
//! registry-cfg: feature = "cluster"

use crate::app::*;

pub async fn routes(state: &Arc<AppState>) -> anyhow::Result<Router<Arc<AppState>>> {
    let _ = state;
    Ok(api::ha_loop::routes())
}
