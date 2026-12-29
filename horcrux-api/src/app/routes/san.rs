//! Registration of `api::san::routes` (one line per route lives in that module).
//! registry-cfg: feature = "san"

use crate::app::*;

pub async fn routes(state: &Arc<AppState>) -> anyhow::Result<Router<Arc<AppState>>> {
    Ok(api::san::routes(state))
}
