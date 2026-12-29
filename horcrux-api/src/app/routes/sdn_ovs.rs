//! Registration of `api::sdn_ovs::routes` (one line per route lives in that module).

use crate::app::*;

pub async fn routes(state: &Arc<AppState>) -> anyhow::Result<Router<Arc<AppState>>> {
    Ok(api::sdn_ovs::routes(state))
}
