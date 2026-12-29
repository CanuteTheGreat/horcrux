//! Registration of `api::backup::routes` (one line per route lives in that module).
//! registry-cfg: feature = "backup"

use crate::app::*;

pub async fn routes(state: &Arc<AppState>) -> anyhow::Result<Router<Arc<AppState>>> {
    Ok(api::backup::routes(state))
}
