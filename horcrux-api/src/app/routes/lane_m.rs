//! Registration of `api::lane_m::routes` (one line per route lives in that module).

use crate::app::*;

pub async fn routes(state: &Arc<AppState>) -> anyhow::Result<Router<Arc<AppState>>> {
    Ok(api::lane_m::routes(state).await?)
}
