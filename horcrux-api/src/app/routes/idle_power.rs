//! Background task of `api::idle_power` (no routes).
//! registry-cfg: feature = "cluster"

use crate::app::*;

/// Background tasks of this area, started once at boot (see routes/mod.rs).
pub fn start(state: &Arc<AppState>) {
    api::idle_power::spawn(state.clone());
}
