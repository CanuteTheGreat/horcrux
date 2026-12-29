//! Route and background-task registration, one file per area.
//!
//! Every `*.rs` file in this directory is an area. build.rs scans the
//! directory and generates (into OUT_DIR) the `mod` list, `protected_routes`
//! and `start_background` below, so a new area is ONE new file here and no
//! edit to this file or to app/mod.rs. An area file may define:
//!
//!   pub async fn routes(state: &Arc<AppState>)
//!       -> anyhow::Result<Router<Arc<AppState>>>   // merged into the protected routes
//!   pub fn start(state: &Arc<AppState>)             // background tasks, called once at boot
//!
//! and may gate itself on a cargo feature with a line near the top:
//!   //! registry-cfg: feature = "cluster"
//!
//! Merge and start order is the file name order; neither matters for the
//! route table (paths are unique per method) and the start hooks are
//! independent spawns.

use crate::AppState;
use axum::Router;
use std::sync::Arc;

include!(concat!(env!("OUT_DIR"), "/route_registry.rs"));

#[cfg(test)]
mod tests {
    #[test]
    fn registry_lists_every_area_file_once_in_order() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/app/routes");
        let mut on_disk: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.ends_with(".rs") && n != "mod.rs")
            .map(|n| n.trim_end_matches(".rs").to_string())
            .collect();
        on_disk.sort();
        let registered: Vec<String> = super::AREAS.iter().map(|s| s.to_string()).collect();
        assert_eq!(on_disk, registered);
        assert!(registered.len() > 70, "only {} areas", registered.len());
    }
}
