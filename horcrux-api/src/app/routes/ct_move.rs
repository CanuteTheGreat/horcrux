//! Registration of `api::ct_move::routes` (one line per route lives in that module).
//! registry-cfg: feature = "cluster"

use crate::app::*;

pub async fn routes(state: &Arc<AppState>) -> anyhow::Result<Router<Arc<AppState>>> {
    let _ = state;
    Ok(api::ct_move::routes())
}
