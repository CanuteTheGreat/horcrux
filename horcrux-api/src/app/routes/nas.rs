//! Registration of the nas routes (moved verbatim from app/mod.rs).
//! registry-cfg: feature = "nas"

use crate::app::*;

pub async fn routes(state: &Arc<AppState>) -> anyhow::Result<Router<Arc<AppState>>> {
    let _ = state;
    Ok(nas_routes())
}

/// Build NAS-related routes (conditionally compiled)
#[cfg(feature = "nas")]
fn nas_routes() -> Router<Arc<AppState>> {
    Router::new()
        // NAS Health and Status
        .route("/api/nas/health", get(nas_health))
        .route("/api/nas/metrics", get(nas_metrics))
        // NAS Shares
        .route("/api/nas/shares", get(nas_list_shares))
        .route("/api/nas/shares", post(nas_create_share))
        .route("/api/nas/shares/:share_id", get(nas_get_share))
        .route("/api/nas/shares/:share_id", put(nas_update_share))
        .route("/api/nas/shares/:share_id", delete(nas_delete_share))
        .route("/api/nas/shares/:share_id/enable", post(nas_enable_share))
        .route("/api/nas/shares/:share_id/disable", post(nas_disable_share))
        // NAS Users
        .route("/api/nas/users", get(nas_list_users))
        .route("/api/nas/users", post(nas_create_user))
        .route("/api/nas/users/:user_id", get(nas_get_user))
        .route("/api/nas/users/:user_id", put(nas_update_user))
        .route("/api/nas/users/:user_id", delete(nas_delete_user))
        .route(
            "/api/nas/users/:user_id/password",
            post(nas_set_user_password),
        )
        .route("/api/nas/users/:user_id/enable", post(nas_enable_user))
        .route("/api/nas/users/:user_id/disable", post(nas_disable_user))
        // NAS Groups
        .route("/api/nas/groups", get(nas_list_groups))
        .route("/api/nas/groups", post(nas_create_group))
        .route("/api/nas/groups/:group_id", get(nas_get_group))
        .route("/api/nas/groups/:group_id", put(nas_update_group))
        .route("/api/nas/groups/:group_id", delete(nas_delete_group))
        .route(
            "/api/nas/groups/:group_id/members",
            get(nas_get_group_members),
        )
        .route(
            "/api/nas/groups/:group_id/members",
            post(nas_add_group_member),
        )
        .route(
            "/api/nas/groups/:group_id/members/:user_id",
            delete(nas_remove_group_member),
        )
        // NAS Pools
        .route("/api/nas/pools", get(nas_list_pools))
        .route("/api/nas/pools", post(nas_create_pool))
        .route("/api/nas/pools/:pool_id", get(nas_get_pool))
        .route("/api/nas/pools/:pool_id", delete(nas_delete_pool))
        .route("/api/nas/pools/:pool_id/scrub", post(nas_scrub_pool))
        .route("/api/nas/pools/:pool_id/status", get(nas_get_pool_status))
        // NAS Datasets
        .route("/api/nas/pools/:pool_id/datasets", get(nas_list_datasets))
        .route("/api/nas/pools/:pool_id/datasets", post(nas_create_dataset))
        .route("/api/nas/datasets/:dataset_id", get(nas_get_dataset))
        .route("/api/nas/datasets/:dataset_id", put(nas_update_dataset))
        .route("/api/nas/datasets/:dataset_id", delete(nas_delete_dataset))
        .route(
            "/api/nas/datasets/:dataset_id/quota",
            post(nas_set_dataset_quota),
        )
        // NAS Snapshots
        .route(
            "/api/nas/datasets/:dataset_id/snapshots",
            get(nas_list_snapshots),
        )
        .route(
            "/api/nas/datasets/:dataset_id/snapshots",
            post(nas_create_snapshot),
        )
        .route("/api/nas/snapshots/:snapshot_id", get(nas_get_snapshot))
        .route(
            "/api/nas/snapshots/:snapshot_id",
            delete(nas_delete_snapshot),
        )
        .route(
            "/api/nas/snapshots/:snapshot_id/rollback",
            post(nas_rollback_snapshot),
        )
        .route(
            "/api/nas/snapshots/:snapshot_id/clone",
            post(nas_clone_snapshot),
        )
        // Snapshot Policies
        .route(
            "/api/nas/snapshot-policies",
            get(nas_list_snapshot_policies),
        )
        .route(
            "/api/nas/snapshot-policies",
            post(nas_create_snapshot_policy),
        )
        .route(
            "/api/nas/snapshot-policies/:policy_id",
            get(nas_get_snapshot_policy),
        )
        .route(
            "/api/nas/snapshot-policies/:policy_id",
            put(nas_update_snapshot_policy),
        )
        .route(
            "/api/nas/snapshot-policies/:policy_id",
            delete(nas_delete_snapshot_policy),
        )
        .route(
            "/api/nas/snapshot-policies/:policy_id/run",
            post(nas_run_snapshot_policy),
        )
        // NAS Replication
        .route(
            "/api/nas/replication/tasks",
            get(nas_list_replication_tasks),
        )
        .route(
            "/api/nas/replication/tasks",
            post(nas_create_replication_task),
        )
        .route(
            "/api/nas/replication/tasks/:task_id",
            get(nas_get_replication_task),
        )
        .route(
            "/api/nas/replication/tasks/:task_id",
            put(nas_update_replication_task),
        )
        .route(
            "/api/nas/replication/tasks/:task_id",
            delete(nas_delete_replication_task),
        )
        .route(
            "/api/nas/replication/tasks/:task_id/run",
            post(nas_run_replication_task),
        )
        .route(
            "/api/nas/replication/tasks/:task_id/history",
            get(nas_get_replication_history),
        )
        // NAS Services
        .route("/api/nas/services", get(nas_list_services))
        .route("/api/nas/services/:service", get(nas_get_service_status))
        .route("/api/nas/services/:service/start", post(nas_start_service))
        .route("/api/nas/services/:service/stop", post(nas_stop_service))
        .route(
            "/api/nas/services/:service/restart",
            post(nas_restart_service),
        )
        // SMB-specific endpoints
        .route("/api/nas/smb/config", get(nas_get_smb_config))
        .route("/api/nas/smb/config", put(nas_update_smb_config))
        .route("/api/nas/smb/connections", get(nas_list_smb_connections))
        .route(
            "/api/nas/smb/connections/:conn_id/disconnect",
            post(nas_disconnect_smb),
        )
        // NFS-specific endpoints
        .route("/api/nas/nfs/config", get(nas_get_nfs_config))
        .route("/api/nas/nfs/config", put(nas_update_nfs_config))
        .route("/api/nas/nfs/clients", get(nas_list_nfs_clients))
        // iSCSI endpoints
        .route("/api/nas/iscsi/targets", get(nas_list_iscsi_targets))
        .route("/api/nas/iscsi/targets", post(nas_create_iscsi_target))
        .route(
            "/api/nas/iscsi/targets/:target_id",
            get(nas_get_iscsi_target),
        )
        .route(
            "/api/nas/iscsi/targets/:target_id",
            put(nas_update_iscsi_target),
        )
        .route(
            "/api/nas/iscsi/targets/:target_id",
            delete(nas_delete_iscsi_target),
        )
        .route(
            "/api/nas/iscsi/targets/:target_id/luns",
            get(nas_list_iscsi_luns),
        )
        .route(
            "/api/nas/iscsi/targets/:target_id/luns",
            post(nas_create_iscsi_lun),
        )
        .route("/api/nas/iscsi/luns/:lun_id", delete(nas_delete_iscsi_lun))
        .route(
            "/api/nas/iscsi/targets/:target_id/acls",
            get(nas_list_iscsi_acls),
        )
        .route(
            "/api/nas/iscsi/targets/:target_id/acls",
            post(nas_create_iscsi_acl),
        )
        .route("/api/nas/iscsi/acls/:acl_id", delete(nas_delete_iscsi_acl))
        // Directory/Auth configuration
        .route("/api/nas/directory/config", get(nas_get_directory_config))
        .route(
            "/api/nas/directory/config",
            put(nas_update_directory_config),
        )
        // LDAP endpoints
        .route("/api/nas/directory/ldap/status", get(nas_get_ldap_status))
        .route(
            "/api/nas/directory/ldap/configure",
            post(nas_configure_ldap),
        )
        .route(
            "/api/nas/directory/ldap/test",
            post(nas_test_ldap_connection),
        )
        .route("/api/nas/directory/ldap/sync", post(nas_sync_ldap))
        .route("/api/nas/directory/ldap/users", get(nas_search_ldap_users))
        .route(
            "/api/nas/directory/ldap/groups",
            get(nas_search_ldap_groups),
        )
        // Kerberos endpoints
        .route(
            "/api/nas/directory/kerberos/status",
            get(nas_get_kerberos_status),
        )
        .route(
            "/api/nas/directory/kerberos/configure",
            post(nas_configure_kerberos),
        )
        .route(
            "/api/nas/directory/kerberos/kinit",
            post(nas_kerberos_kinit),
        )
        .route("/api/nas/directory/kerberos/klist", get(nas_kerberos_klist))
        .route(
            "/api/nas/directory/kerberos/kdestroy",
            post(nas_kerberos_kdestroy),
        )
        .route(
            "/api/nas/directory/kerberos/keytabs",
            get(nas_list_kerberos_keytabs),
        )
        .route(
            "/api/nas/directory/kerberos/keytab",
            post(nas_create_kerberos_keytab),
        )
        // Active Directory endpoints
        .route("/api/nas/directory/ad/status", get(nas_get_ad_status))
        .route(
            "/api/nas/directory/ad/join",
            post(nas_join_active_directory),
        )
        .route(
            "/api/nas/directory/ad/leave",
            post(nas_leave_active_directory),
        )
        .route("/api/nas/directory/ad/users", get(nas_list_ad_users))
        .route("/api/nas/directory/ad/groups", get(nas_list_ad_groups))
        .route(
            "/api/nas/directory/ad/user/:username/groups",
            get(nas_get_user_ad_groups),
        )
        .route("/api/nas/directory/ad/test-trust", post(nas_test_ad_trust))
        .route("/api/nas/directory/ad/ping-dc", post(nas_ping_ad_dc))
        .route(
            "/api/nas/directory/ad/verify-prereqs",
            post(nas_verify_ad_prereqs),
        )
        // Scheduler endpoints
        .route("/api/nas/scheduler/jobs", get(nas_list_scheduled_jobs))
        .route("/api/nas/scheduler/jobs", post(nas_create_scheduled_job))
        .route(
            "/api/nas/scheduler/jobs/:job_id",
            get(nas_get_scheduled_job),
        )
        .route(
            "/api/nas/scheduler/jobs/:job_id",
            put(nas_update_scheduled_job),
        )
        .route(
            "/api/nas/scheduler/jobs/:job_id",
            delete(nas_delete_scheduled_job),
        )
        .route(
            "/api/nas/scheduler/jobs/:job_id/run",
            post(nas_run_scheduled_job),
        )
        .route(
            "/api/nas/scheduler/jobs/:job_id/pause",
            post(nas_pause_scheduled_job),
        )
        .route(
            "/api/nas/scheduler/jobs/:job_id/resume",
            post(nas_resume_scheduled_job),
        )
        .route(
            "/api/nas/scheduler/jobs/:job_id/history",
            get(nas_get_job_history),
        )
        .route("/api/nas/scheduler/status", get(nas_get_scheduler_status))
        // FTP-specific endpoints
        .route("/api/nas/ftp/config", get(nas_get_ftp_config))
        .route("/api/nas/ftp/config", put(nas_update_ftp_config))
        .route("/api/nas/ftp/connections", get(nas_list_ftp_connections))
        .route(
            "/api/nas/ftp/connections/:conn_id/disconnect",
            post(nas_disconnect_ftp),
        )
        // WebDAV-specific endpoints
        .route("/api/nas/webdav/config", get(nas_get_webdav_config))
        .route("/api/nas/webdav/config", put(nas_update_webdav_config))
        .route(
            "/api/nas/webdav/connections",
            get(nas_list_webdav_connections),
        )
        // AFP-specific endpoints
        .route("/api/nas/afp/config", get(nas_get_afp_config))
        .route("/api/nas/afp/config", put(nas_update_afp_config))
        .route("/api/nas/afp/connections", get(nas_list_afp_connections))
        .route(
            "/api/nas/afp/connections/:conn_id/disconnect",
            post(nas_disconnect_afp),
        )
        .route(
            "/api/nas/afp/timemachine",
            get(nas_list_timemachine_targets),
        )
}
