//! Registration of `api::incus_instances::routes` (one line per route lives in that module).
//! registry-cfg: any(feature = "lxd", feature = "incus")

use crate::app::*;

pub async fn routes(state: &Arc<AppState>) -> anyhow::Result<Router<Arc<AppState>>> {
    let _ = state;
    Ok(api::incus_instances::routes())
}
