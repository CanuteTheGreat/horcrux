//! Registration of `api::vm_import::routes` (one line per route lives in that module).

use crate::app::*;

pub async fn routes(state: &Arc<AppState>) -> anyhow::Result<Router<Arc<AppState>>> {
    Ok(api::vm_import::routes(state))
}
