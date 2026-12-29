//! Registration of `lxc_api::lxc_routes` (one line per route lives in that module).
//! registry-cfg: feature = "lxc"

use crate::app::*;

pub async fn routes(state: &Arc<AppState>) -> anyhow::Result<Router<Arc<AppState>>> {
    let _ = state;
    Ok(lxc_api::lxc_routes())
}
