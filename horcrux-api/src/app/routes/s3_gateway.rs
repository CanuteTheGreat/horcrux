//! Registration of `api::s3_gateway::routes` (one line per route lives in that module).
//! registry-cfg: feature = "s3-gateway"

use crate::app::*;

pub async fn routes(state: &Arc<AppState>) -> anyhow::Result<Router<Arc<AppState>>> {
    Ok(api::s3_gateway::routes(state))
}
