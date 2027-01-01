//! All of horcrux-api's integration tests in ONE test binary (one link
//! instead of one per file; see AGENTS.md "Code layout"). Each former
//! tests/<name>.rs is the module <name>, so test names are
//! `<name>::<test>`: select a suite with `cargo test -p horcrux-api --test it
//! -- <name>::`. CI runs the suites one after another
//! (ci/run-it-suites.sh), as when they were separate binaries, because many
//! of them share one live server.
//!
//! nightly_realistic_tests.rs stays its own binary (its nightly workflow
//! selects it by name).

mod support;

mod access_log_tests;
mod alert_silence_tests;
mod alerts_tests;
mod auth_e2e_tests;
mod auth_rate_limit;
mod auth_realms_e2e;
mod backup_api_e2e;
mod backup_dedup_tests;
mod backup_tests;
mod cluster_tests;
mod console_right_tests;
mod console_tests;
mod container_engine_errors_tests;
mod declarative_e2e;
mod depth_restart_crash;
mod depth_upgrade;
mod depth_vm_journey;
mod esxi_import_tests;
mod guest_exec_e2e;
mod guest_secrets_tests;
mod incus_adopt_tests;
mod infra_map_tests;
mod integration_tests;
mod inventory_tests;
mod k8s_restart_tests;
mod local_socket_parity_tests;
mod mdev_tests;
mod metric_servers_tests;
mod metrics_history_tests;
mod migration_tests;
#[cfg(feature = "nas")]
mod nas_automation_tests;
mod nightly_stress_tests;
#[cfg(feature = "cluster")]
mod node_maintenance_tests;
mod offsite_tests;
mod oidc_integration_tests;
mod ovf_import_tests;
mod persistence_restart_tests;
mod port_race_tests;
mod protection_tests;
mod rbac_matrix_tests;
mod replication_api_tests;
mod resource_pool_tests;
mod sdn_tests;
mod security_activity_tests;
mod security_runtime_tests;
mod security_tests;
mod storage_content_tests;
mod storage_volume_tests;
mod user_prefs_tests;
mod vm_clone_tests;
mod vm_create_form_tests;
mod vm_os_type_tests;
mod vm_pending_tests;
mod vm_snapshot_settings_tests;
mod vm_tasks_tests;
mod webhook_events_tests;
mod z_db_error_probe_tests;
