//! Registration of the vm routes (moved verbatim from app/mod.rs).

use crate::app::*;

pub async fn routes(state: &Arc<AppState>) -> anyhow::Result<Router<Arc<AppState>>> {
    let _ = state;
    Ok(vm_routes())
}

/// Build VM-related routes (VMs, snapshots, clones, replication)
fn vm_routes() -> Router<Arc<AppState>> {
    Router::new()
        // VM CRUD endpoints
        .route("/api/vms", get(list_vms))
        .route("/api/vms/next-id", get(get_next_vm_id))
        .route("/api/vms", post(create_vm))
        .route("/api/vms/os-types", get(list_os_types))
        .route("/api/vms/:id", get(get_vm))
        .route("/api/vms/:id/start", post(start_vm))
        .route("/api/vms/:id/stop", post(stop_vm))
        .route("/api/vms/:id", delete(delete_vm))
        // VM Snapshot endpoints
        .route("/api/vms/:id/snapshots", get(list_vm_snapshots))
        .route("/api/vms/:id/snapshots", post(create_vm_snapshot))
        .route("/api/vms/:id/snapshots/:snapshot_id", get(get_vm_snapshot))
        .route(
            "/api/vms/:id/snapshots/:snapshot_id",
            delete(delete_vm_snapshot),
        )
        .route(
            "/api/vms/:id/snapshots/:snapshot_id/restore",
            post(restore_vm_snapshot),
        )
        .route("/api/vms/:id/snapshots/tree", get(get_vm_snapshot_tree))
        // Snapshot Schedule endpoints
        .route("/api/snapshot-schedules", get(list_snapshot_schedules))
        .route("/api/snapshot-schedules", post(create_snapshot_schedule))
        .route("/api/snapshot-schedules/:id", get(get_snapshot_schedule))
        .route("/api/snapshot-schedules/:id", put(update_snapshot_schedule))
        .route(
            "/api/snapshot-schedules/:id",
            delete(delete_snapshot_schedule),
        )
        // VM Clone endpoints
        .route("/api/vms/:id/clone", post(clone_vm))
        .route("/api/vms/:id/clone-cross-node", post(clone_vm_cross_node))
        // Clone Job Progress endpoints
        .route("/api/clone-jobs", get(list_clone_jobs))
        .route("/api/clone-jobs/:id", get(get_clone_job))
        .route("/api/clone-jobs/:id/cancel", post(cancel_clone_job))
        .route("/api/clone-jobs/:id", delete(delete_clone_job))
        // Snapshot Quota endpoints
        .route("/api/snapshot-quotas", get(list_snapshot_quotas))
        .route("/api/snapshot-quotas", post(create_snapshot_quota))
        .route("/api/snapshot-quotas/:id", get(get_snapshot_quota))
        .route("/api/snapshot-quotas/:id", put(update_snapshot_quota))
        .route("/api/snapshot-quotas/:id", delete(delete_snapshot_quota))
        .route(
            "/api/snapshot-quotas/:id/usage",
            get(get_snapshot_quota_usage),
        )
        .route(
            "/api/snapshot-quotas/summary",
            get(get_snapshot_quota_summary),
        )
        .route(
            "/api/snapshot-quotas/:id/enforce",
            post(enforce_snapshot_quota),
        )
        // Replication endpoints
        .route("/api/replication/jobs", get(list_replication_jobs))
        .route("/api/replication/jobs", post(create_replication_job))
        .route("/api/replication/jobs/:id", get(get_replication_job))
        .route("/api/replication/jobs/:id", delete(delete_replication_job))
        .route(
            "/api/replication/jobs/:id/execute",
            post(execute_replication_job),
        )
        .route(
            "/api/replication/jobs/:id/status",
            get(get_replication_status),
        )
        // Console access endpoints
        .route("/api/console/:vm_id/vnc", post(create_vnc_console))
        .route("/api/console/:vm_id/websocket", get(get_vnc_websocket))
        .route("/api/console/:vm_id/novnc", get(get_novnc_page))
        .route("/api/console/:vm_id/paste-audit", post(console_paste_audit))
        .route("/api/console/:vm_id/serial", post(create_serial_console))
        .route("/api/console/ticket/:ticket_id", get(verify_console_ticket))
        .route("/api/console/ws/:ticket_id", get(vnc_websocket_handler))
        .route(
            "/api/console/ws/serial/:ticket_id",
            get(serial_websocket_handler),
        )
        // Migration endpoints
        .route("/api/migrate/:vm_id", post(migrate_vm))
        .route("/api/migrate/:vm_id/status", get(get_migration_status))
}
