//! The API server: startup, router assembly and the HTTP handlers that
//! still live in one place (moved here from main.rs so the library and the
//! binary no longer compile every module twice).

// Every module, by the name main.rs used for it.
#[cfg(feature = "backup")]
#[allow(unused_imports)]
use crate::backup;
#[cfg(feature = "cluster")]
#[allow(unused_imports)]
use crate::ha;
#[cfg(feature = "kubernetes")]
#[allow(unused_imports)]
use crate::kubernetes;
#[cfg(feature = "lxc")]
#[allow(unused_imports)]
use crate::lxc_api;
#[cfg(feature = "nas")]
#[allow(unused_imports)]
use crate::nas;
#[allow(unused_imports)]
use crate::{
    alerts, api, audit, auth, cloudinit, cluster, config, console, container, db, encryption,
    error, features, firewall, gpu, health, logging, metrics, metrics_collector, metrics_explorer,
    middleware, migration, monitoring, notification_channels, observability, openapi, persistence,
    prometheus, sdn, secrets, shutdown, static_ui, storage, template, tls, validation, vm,
    vm_console_api, webhooks, websocket, AppState,
};

use crate::alerts::{Alert, AlertRule, NotificationChannel};
use crate::audit::AuditLogger;
use crate::cloudinit::{CloudInitConfig, CloudInitManager};
use crate::cluster::{ArchitectureSummary, Node};
use crate::console::{ConsoleInfo, ConsoleManager, ConsoleType};
use crate::firewall::{FirewallRule, FirewallScope, SecurityGroup};
use crate::monitoring::{MonitoringManager, NodeMetrics, ResourceMetrics, StorageMetrics};
use crate::observability::{OtelConfig, OtelManager};
use crate::secrets::VaultManager;
use crate::template::{CloneRequest, OsType, StorageType, Template};
use crate::tls::TlsManager;
use crate::vm::VmManager;
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    middleware as axum_middleware,
    response::IntoResponse,
    routing::{delete, get, post, put},
    Json, Router,
};
use horcrux_common::VmConfig;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::net::TcpListener;
use tracing::{error, info, warn};

/// A startup step failed: an error (not a panic) that says what to do when
/// the cause is the usual one, running the server without root (read-only
/// database / data directory).
fn startup_failure(step: &str, e: &dyn std::fmt::Display) -> anyhow::Error {
    let msg = e.to_string();
    let lower = msg.to_ascii_lowercase();
    let hint = if lower.contains("readonly")
        || lower.contains("read-only")
        || lower.contains("permission denied")
    {
        " (the Horcrux data directory is not writable by this user: the server runs as root; \
         host commands are `horcrux-api guests <stop|boot|status>`)"
    } else {
        ""
    };
    anyhow::anyhow!("cannot {step}: {msg}{hint}")
}

/// Start the Horcrux API server (the `horcrux-api` binary just calls this).
pub async fn run() -> anyhow::Result<()> {
    // Initialize tracing: info by default (HA decisions are logged at
    // info/warn), RUST_LOG overrides.
    logging::init_console();

    // Load configuration
    let mut horcrux_config = config::HorcruxConfig::load();
    // First start of this version: an existing node that never picked a port
    // keeps its historical listener (see horcrux_core::web_settings).
    let _ = crate::web_settings::run_upgrade(&mut horcrux_config);
    crate::firewall::objects::set_management_ports(
        &crate::web_settings::WebSettings::from(&horcrux_config.server).all_ports(),
        horcrux_config.server.ha_fence_port,
    );
    if let Err(e) = horcrux_config.validate() {
        error!("Configuration validation failed: {}", e);
        return Err(anyhow::anyhow!("Invalid configuration: {}", e));
    }
    info!("Configuration loaded successfully");
    let horcrux_config = Arc::new(horcrux_config);

    // QEMU/KVM host checks (USE=qemu only).
    #[cfg(feature = "qemu")]
    {
        // Check if KVM is available
        if vm::qemu::QemuManager::check_kvm_available() {
            info!("KVM acceleration is available");
        } else {
            error!("WARNING: KVM is not available. VMs will run without hardware acceleration!");
        }

        // Get QEMU version
        match vm::qemu::QemuManager::get_qemu_version().await {
            Ok(version) => info!("QEMU version: {}", version),
            Err(e) => error!("Failed to get QEMU version: {}", e),
        }
    }

    // Initialize database
    let database = Arc::new(
        db::Database::new(&horcrux_config.database.url)
            .await
            .map_err(|e| startup_failure("connect to the database", &e))?,
    );

    // Run migrations
    database
        .migrate()
        .await
        .map_err(|e| startup_failure("run the database migrations", &e))?;
    info!("Database initialized");
    api::vm_isolation::harden_manager_files(&horcrux_config);

    // Access control: built-in roles (and the one-time conversion of
    // pre-RBAC admins), token signing secret, first-run administrator.
    auth::store::ensure_builtin_roles(database.pool())
        .await
        .map_err(|e| startup_failure("set up the built-in roles", &e))?;
    middleware::auth::init_jwt_secret(&horcrux_config.paths.data_dir)
        .map_err(|e| startup_failure("set up the token signing secret", &e))?;
    // Run-time settings: import the old file values once, then the database
    // is the only source. A failure keeps the last good values / defaults.
    let settings = Arc::new(crate::settings::SettingsStore::new(
        &horcrux_config.paths.data_dir,
    ));
    match settings.load(database.pool(), &horcrux_config).await {
        Ok(()) => {
            let old = crate::settings::moved_keys_in_file(&config::HorcruxConfig::file_text());
            if !old.is_empty() {
                tracing::warn!(
                    "config.toml keys {} are ignored: they are run-time settings now (database); change them in Settings or PUT /api/system/settings/<key>",
                    old.join(", ")
                );
            }
        }
        Err(e) => tracing::warn!(
            "settings store unavailable ({e}); running with the last good settings or the defaults"
        ),
    }
    api::auth::bootstrap_admin(&database, &horcrux_config, &settings.auth()).await;

    let monitoring_manager = Arc::new(MonitoringManager::new());

    // Metrics history on disk (own SQLite file; survives restarts)
    monitoring_manager
        .attach_store(
            &horcrux_config.paths.data_dir,
            monitoring::history_store::HistoryConfig::from_env(),
        )
        .await;

    // Start background metrics collection
    monitoring_manager.start_collection().await;
    info!("Monitoring system started");

    // Start session cleanup task
    let db_clone = database.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(tokio::time::Duration::from_secs(3600)); // Every hour
        loop {
            interval.tick().await;
            match db::users::cleanup_expired_sessions(db_clone.pool()).await {
                Ok(_) => tracing::debug!("Session cleanup completed"),
                Err(e) => tracing::error!("Session cleanup failed: {}", e),
            }
        }
    });
    info!("Session cleanup task started");

    // Initialize rate limiter with custom config
    //
    // max_requests is overridable via RATE_LIMIT_MAX_REQUESTS: the default of
    // 100/user/60s is right for production, but CI's integration test suite
    // authenticates all ~22 parallel tests as the same shared admin user
    // (ADMIN_PASSWORD env var above), so per-user limiting gives that one
    // bucket a 100 req/min budget shared across the whole suite - easily
    // exhausted by legitimate concurrent test traffic, producing an
    // intermittent 429 where a test expects 200 (not a real rate-limit bug,
    // just production limits applied to a test fixture they weren't sized
    // for). CI sets this much higher; production is unaffected since the
    // var is unset there.
    // Authenticated callers get a per-user budget (applied after the auth
    // middleware, inside the protected routes); anonymous requests share a
    // per-IP one. Both are `[server]` config keys; RATE_LIMIT_MAX_REQUESTS
    // overrides both (CI's parallel suite shares one admin user).
    let env_rate_limit: Option<u32> = std::env::var("RATE_LIMIT_MAX_REQUESTS")
        .ok()
        .and_then(|v| v.parse().ok());
    let rate_limit_config = middleware::rate_limit::RateLimitConfig {
        max_requests: env_rate_limit.unwrap_or(horcrux_config.server.api_rate_limit_per_user),
        window: std::time::Duration::from_secs(60),
        per_user: true,
    };
    let rate_limiter = middleware::rate_limit::create_limiter(rate_limit_config.clone());
    middleware::rate_limit::start_cleanup_task(rate_limiter.clone());
    let anon_rate_limit_config = middleware::rate_limit::RateLimitConfig {
        max_requests: env_rate_limit.unwrap_or(horcrux_config.server.api_rate_limit_anonymous),
        window: std::time::Duration::from_secs(60),
        per_user: false,
    };
    let anon_rate_limiter = middleware::rate_limit::create_limiter(anon_rate_limit_config.clone());
    middleware::rate_limit::start_cleanup_task(anon_rate_limiter.clone());
    info!(
        "Rate limiter initialized: {} requests/{}s per user, {} per anonymous client",
        rate_limit_config.max_requests,
        rate_limit_config.window.as_secs(),
        anon_rate_limit_config.max_requests
    );

    // Initialize strict rate limiter for auth endpoints
    // Overridable via AUTH_RATE_LIMIT_MAX_REQUESTS for the same reason as
    // RATE_LIMIT_MAX_REQUESTS above: CI's shared test server is logged into
    // by every API test binary (integration, contract, backup, console...)
    // from one IP, which exhausts a 5/min budget and fails unrelated tests
    // with 429. Production keeps 5/min (the var is unset there).
    let auth_rate_limit_max_requests: u32 = std::env::var("AUTH_RATE_LIMIT_MAX_REQUESTS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5);
    let auth_rate_limit_config = middleware::rate_limit::RateLimitConfig {
        max_requests: auth_rate_limit_max_requests, // 5 login attempts per minute by default
        window: std::time::Duration::from_secs(60),
        per_user: false, // Per IP address
    };
    let auth_rate_limiter = middleware::rate_limit::create_limiter(auth_rate_limit_config.clone());
    middleware::rate_limit::start_cleanup_task(auth_rate_limiter.clone());
    info!(
        "Auth rate limiter initialized: {} requests per {} seconds",
        auth_rate_limit_config.max_requests,
        auth_rate_limit_config.window.as_secs()
    );

    // Initialize CORS config
    let cors_config = middleware::cors::CorsConfig::default();

    // Initialize GPU manager and scan for devices
    let gpu_manager = Arc::new(gpu::GpuManager::new());
    match gpu_manager.scan_devices().await {
        Ok(devices) => info!("Found {} GPU device(s)", devices.len()),
        Err(e) => tracing::warn!("Failed to scan GPU devices: {}", e),
    }

    // Initialize Prometheus metrics
    let prometheus_manager = Arc::new(prometheus::PrometheusManager::new());
    prometheus_manager.init_default_metrics().await;
    info!("Prometheus metrics initialized");

    // Initialize webhook manager
    let webhook_manager = Arc::new(
        webhooks::WebhookManager::with_database(&database)
            .await
            .expect("Failed to load webhooks"),
    );
    info!("Webhook manager initialized");

    // Initialize CNI manager: networks and attachments come back from the
    // database (their conflists are rewritten).
    let cni_manager = Arc::new(tokio::sync::RwLock::new(
        sdn::cni::CniManager::with_database(
            horcrux_config.cni.bin_dir.clone(),
            horcrux_config.cni.conf_dir.clone(),
            database.clone(),
        )
        .await
        .expect("Failed to load CNI networks"),
    ));

    // Create default CNI network if CNI directories exist
    if horcrux_config.cni.enabled && horcrux_config.cni.bin_dir.exists() {
        match cni_manager.write().await.create_default_network().await {
            Ok(_) => info!("CNI default network ready"),
            Err(e) => tracing::warn!("Failed to create default CNI network: {}", e),
        }
    } else if !horcrux_config.cni.bin_dir.exists() {
        tracing::warn!(
            "CNI binary directory not found at {:?} - CNI features disabled",
            horcrux_config.cni.bin_dir
        );
    }

    // Initialize Network Policy manager (persisted) and install the stored
    // policies in nftables (the kernel ruleset doesn't survive a reboot).
    let network_policy_manager = Arc::new(tokio::sync::RwLock::new(
        sdn::policy::NetworkPolicyManager::with_database(database.clone())
            .await
            .expect("Failed to load network policies"),
    ));
    api::sdn_cni::enforce(&network_policy_manager, &cni_manager).await;
    info!("Network policy manager initialized");

    // Initialize VM Snapshot manager
    let mut snapshot_manager = vm::snapshot::VmSnapshotManager::with_qmp_socket_pattern(
        horcrux_config.paths.snapshots.to_string_lossy().to_string(),
        horcrux_config.qemu.qmp_socket_pattern.clone(),
    );
    snapshot_manager.load_snapshots().await?;
    let snapshot_manager = Arc::new(tokio::sync::RwLock::new(snapshot_manager));
    info!("VM Snapshot manager initialized");

    // Initialize Snapshot Scheduler (schedules persisted in the database)
    let snapshot_scheduler = Arc::new(
        vm::snapshot_scheduler::SnapshotScheduler::with_database(
            snapshot_manager.clone(),
            database.clone(),
        )
        .await
        .expect("Failed to load snapshot schedules"),
    );
    info!("Snapshot scheduler initialized");

    // Initialize Snapshot Quota manager
    let snapshot_quota_manager = Arc::new(vm::snapshot_quota::SnapshotQuotaManager::new());
    info!("Snapshot quota manager initialized");

    // Initialize VM Clone manager
    let clone_manager = Arc::new(vm::clone::VmCloneManager::new(
        horcrux_config
            .paths
            .vm_storage
            .to_string_lossy()
            .to_string(),
    ));
    info!("VM Clone manager initialized");

    // Initialize Clone Job manager
    let clone_job_manager = Arc::new(vm::clone_progress::CloneJobManager::new());
    info!("Clone Job manager initialized");

    // Initialize Replication manager (jobs persisted in the database)
    let replication_manager = Arc::new(
        vm::replication::ReplicationManager::with_database(database.clone())
            .await
            .expect("Failed to load replication jobs"),
    );
    info!("Replication manager initialized");

    // Configuration managers backed by the database (config_objects table):
    // each loads its persisted objects here and writes every change through,
    // so storage pools, firewall rules, HA, templates, alert rules, cluster
    // nodes and backup jobs/catalog survive a restart.
    let persisted = persistence::load_persisted_managers(&database, &horcrux_config).await;

    // Initialize Kubernetes manager (if feature enabled)
    #[cfg(feature = "kubernetes")]
    let kubernetes_manager = {
        let mgr = Arc::new(
            kubernetes::KubernetesManager::with_encrypted_store(
                database.clone(),
                Arc::new(VaultManager::new()),
                &horcrux_config.paths.data_dir.join("secrets/kubeconfig.key"),
            )
            .await?,
        );
        if let Err(e) = mgr.initialize().await {
            tracing::warn!("Failed to initialize Kubernetes manager: {}", e);
        } else {
            info!("Kubernetes manager initialized");
            mgr.reconnect_all_in_background();
        }
        mgr
    };

    // HTTPS certificate: generated on first start, replaceable at runtime.
    let tls_manager = Arc::new(TlsManager::with_paths(
        horcrux_config.tls.cert_path.clone(),
        horcrux_config.tls.key_path.clone(),
        horcrux_config.paths.data_dir.join("ssl"),
    ));
    tls_manager.set_http_redirect_port(horcrux_config.server.http_redirect_port);
    if horcrux_config.server.tls_enabled {
        let info = tls_manager
            .ensure_certificate()
            .expect("Failed to load or create the TLS certificate");
        info!(
            "TLS certificate: {} ({}), valid until {}, SHA-256 {}",
            info.subject, info.source, info.valid_until, info.fingerprint_sha256
        );
        tls::acme::start_renewal_task(tls_manager.clone(), database.pool().clone());
    }

    let database_for_stacks = database.clone();
    // VMs whose first disk is a device (an adopted ZFS zvol) keep their
    // UEFI vars / TPM / seed / sockets in the sidecar directory.
    crate::vm::sidecar::set_root(horcrux_config.paths.effective_vm_sidecars());
    let shared_container_manager = Arc::new(container::ContainerManager::with_database(
        database_for_stacks.clone(),
    ));
    let state = Arc::new(AppState {
        config: horcrux_config.clone(),
        settings: settings.clone(),
        vm_manager: Arc::new(VmManager::with_database_and_storage_path(
            database.clone(),
            horcrux_config.paths.vm_storage.clone(),
        )),
        container_manager: shared_container_manager.clone(),
        #[cfg(feature = "backup")]
        backup_manager: persisted.backup,
        cloudinit_manager: Arc::new(CloudInitManager::new(
            horcrux_config.paths.cloudinit.clone(),
        )),
        template_manager: persisted.template,
        firewall_manager: persisted.firewall,
        monitoring_manager,
        console_manager: Arc::new(ConsoleManager::new()),
        cluster_manager: persisted.cluster,
        alert_manager: persisted.alert,
        otel_manager: Arc::new(OtelManager::new()),
        tls_manager: tls_manager.clone(),
        vault_manager: Arc::new(VaultManager::new()),
        audit_logger: Arc::new(AuditLogger::new(Some(
            horcrux_config.logging.audit_log.clone(),
        ))),
        database,
        _rate_limiter: rate_limiter.clone(),
        storage_manager: persisted.storage,
        #[cfg(feature = "cluster")]
        ha_manager: persisted.ha,
        migration_manager: Arc::new(migration::MigrationManager::new()),
        gpu_manager,
        prometheus_manager,
        webhook_manager,
        cni_manager,
        network_policy_manager,
        snapshot_manager: snapshot_manager.clone(),
        snapshot_scheduler: snapshot_scheduler.clone(),
        snapshot_quota_manager: snapshot_quota_manager.clone(),
        clone_manager,
        clone_job_manager,
        replication_manager,
        ws_state: Arc::new(websocket::WsState::new()),
        #[cfg(any(feature = "docker", feature = "podman"))]
        image_manager: Arc::new(container::image::ImageManager::new()),
        #[cfg(any(feature = "docker", feature = "podman"))]
        volume_manager: Arc::new(container::volume::VolumeManager::new()),
        #[cfg(any(feature = "docker", feature = "podman"))]
        container_network_manager: Arc::new(container::cnetwork::ContainerNetworkManager::new()),
        #[cfg(any(feature = "docker", feature = "podman"))]
        stack_manager: Arc::new(container::stack::StackManager::new(
            shared_container_manager,
            database_for_stacks,
        )),
        #[cfg(any(
            feature = "docker",
            feature = "podman",
            feature = "lxc",
            feature = "lxd",
            feature = "incus"
        ))]
        container_ws_manager: Arc::new(container::ws::ContainerWsManager::new()),
        #[cfg(feature = "kubernetes")]
        kubernetes_manager,
    });

    #[cfg(feature = "qemu")]
    {
        api::sandbox::sweep(&state, true).await;
        api::domains::startup(&state).await;
        let state = state.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                api::sandbox::sweep(&state, false).await;
            }
        });
    }

    // Occlumency policy between domains: starts nothing unless the host role is occlumency
    api::occlumency_policy::spawn(state.clone());
    #[cfg(feature = "qemu")]
    api::hx_console_ask::spawn(state.clone());

    // NAS snapshot policies and replication tasks run on their cron schedule
    #[cfg(feature = "nas")]
    nas_auto::spawn(state.clone());

    // Gaming VMs: the managed GPU hand-off stops/starts helper services
    // through the host's init system (OpenRC or systemd), and VMs that were
    // running across an API restart get their exit watchers back.
    crate::vm::handoff::set_host_services(Box::new(crate::init::HandoffServices));
    {
        let vms = state.vm_manager.clone();
        tokio::spawn(async move { vms.reconcile_passthrough().await });
    }
    // macvtap NICs of VMs that kept running across an API restart: the
    // receive-filter watcher (guest multicast groups -> host device) again.
    {
        let vms = state.vm_manager.clone();
        tokio::spawn(async move { crate::vm::rxfilter::adopt_running(&vms).await });
    }
    // Horcrux Console relay (WAN access), when turned on; TURN over TLS
    // arrives on the HTTPS port(s) and is handed to it.
    #[cfg(feature = "qemu")]
    {
        crate::console::hxc::relay::apply_spawn(&crate::console::hxc_settings::get());
        horcrux_auth::tls::server::set_turn_handoff(std::sync::Arc::new(|io, peer| {
            crate::console::hxc::relay::tls_handoff(io, peer)
        }));
    }

    // Horcrux Console: the same-host native viewer's local socket.
    #[cfg(feature = "qemu")]
    crate::api::hx_console::start_local_socket(&state).await;
    #[cfg(feature = "qemu")]
    crate::api::hx_console::set_state(&state);
    // Horcrux Console cluster endpoint: the floating address (C4).
    api::hx_cluster::spawn_vip(state.clone());

    // Default global migration bandwidth limit: 70% of the fastest local link
    // so a live migration cannot saturate it (1 GbE .. 100 GbE).
    {
        let nics = crate::cluster::nic::scan_nics(std::path::Path::new("/sys"));
        if let Some(mb) = crate::cluster::nic::migration_limit_mbytes(&nics, 70) {
            state.migration_manager.set_bandwidth_limit(Some(mb)).await;
        }
    }

    // Start snapshot scheduler background task
    let state_for_scheduler = state.clone();
    let vm_getter = Arc::new(move |vm_id: &str| {
        let state = state_for_scheduler.clone();
        let vm_id = vm_id.to_string();
        Box::pin(async move { state.database.get_vm(&vm_id).await.ok() })
            as futures::future::BoxFuture<'static, Option<VmConfig>>
    });
    snapshot_scheduler.start_scheduler(vm_getter);
    info!("Snapshot scheduler background task started");

    // Initialize libvirt manager for VM metrics collection (optional)
    #[cfg(feature = "qemu")]
    let libvirt_manager = {
        let mgr = Arc::new(metrics::LibvirtManager::new());
        match mgr.connect(None).await {
            Ok(_) => {
                info!("Connected to libvirt (qemu:///system) for VM metrics");
                Some(mgr)
            }
            Err(e) => {
                tracing::warn!(
                    "Failed to connect to libvirt: {} - VM metrics will use fallback",
                    e
                );
                None
            }
        }
    };
    #[cfg(not(feature = "qemu"))]
    let libvirt_manager = None;

    // Cluster node heartbeat: keeps every registered node's live CPU/memory
    // usage and online/offline status current.
    // USE=cluster only: without it there are no cluster routes to
    // register nodes with.
    #[cfg(feature = "cluster")]
    state
        .cluster_manager
        .start_usage_monitor(horcrux_config.server.port);
    // HA failure detection, fencing and recovery.
    #[cfg(feature = "cluster")]
    api::ha_loop::spawn(state.clone());
    // Rebalance when a node joins or returns from maintenance (leader only).
    #[cfg(feature = "cluster")]
    api::drain::spawn(state.clone());
    // Opt-in automatic idle power-down of `power-managed` lab nodes (leader only).
    #[cfg(feature = "cluster")]
    api::idle_power::spawn(state.clone());
    // Memory headroom guard: bounded ZFS ARC, zram swap, OOM protection of critical guests.
    api::node_memory::spawn(state.clone());
    api::node_memory::spawn_oom_guard(state.clone());
    api::node_memory::spawn_history(state.clone());
    // Scheduled vulnerability scans and hardening baseline checks.
    api::security::spawn_scheduler(state.clone());
    api::security::activity::spawn_detector(state.clone());
    api::security::pentest::spawn_background(state.clone());
    // Upgrade: drop old seed copies, watch seeds of running guests.
    {
        let st = state.clone();
        tokio::spawn(async move { api::security::guest_secrets::migrate_existing(&st).await });
    }

    // Save/resume of guests across host shutdown: token, boot pass, running snapshot.
    api::guest_state::engine::spawn(state.clone());

    // OpenTelemetry export (saved settings + periodic export).
    start_otel_exporter(state.clone());

    // VMs half-received from a migration whose source went quiet.
    api::migration_peer::spawn_reaper(state.clone());

    // The kernel line's Portage pins follow the setting and the ZFS module's cap.
    api::system_admin::kernel_line::spawn_reconcile();
    #[cfg(feature = "cluster")]
    api::system_admin::update_policy::spawn_peer_poll(state.clone());

    // Running Docker/Podman containers with firewall rules: give their
    // host-side veths the stable names the rules match (the runtime gave
    // them random ones when it started them, e.g. at boot).
    {
        let st = state.clone();
        tokio::spawn(async move {
            // Let the container reconcilers load the runtimes' containers.
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            let _ = st.container_manager.list_containers().await;
            for id in st.firewall_manager.containers_with_rules().await {
                if let Err(e) = st.container_manager.name_host_veths(&id).await {
                    tracing::warn!("container {id}: host-side interfaces not renamed: {e}");
                }
            }
        });
    }

    // Start metrics collection background task
    metrics_collector::start_metrics_collector(
        state.ws_state.clone(),
        state.monitoring_manager.clone(),
        state.vm_manager.clone(),
        libvirt_manager,
    );

    // Static files serving for the frontend
    // (see static_ui.rs for why this is no longer a fixed relative path)
    let (ui_dir, ui_found) = static_ui::ui_dir();
    if ui_found {
        info!("Serving web UI from {}", ui_dir.display());
    } else {
        tracing::warn!(
            "Web UI not found (no index.html in {} or any of {:?}); the API still works but UI requests will 404. Set {} to the trunk dist/ directory.",
            ui_dir.display(),
            static_ui::UI_DIR_CANDIDATES,
            static_ui::UI_DIR_ENV
        );
    }
    // Real files, the SPA shell with 200 for client-side routes (deep links
    // like /vms used to come back 404), real 404s for missing assets.
    let serve_dir = static_ui::ui_service(&ui_dir);

    // Public auth routes: the strict per-IP limit applies only to the
    // credential-submitting POSTs (login, tfa, register); the login page's
    // reads and the OpenID redirect/callback get the general limit only.
    let auth_router = api::auth::credential_routes()
        .with_state(state.clone())
        .layer(axum_middleware::from_fn(move |conn_info, req, next| {
            middleware::rate_limit::rate_limit_middleware(
                auth_rate_limiter.clone(),
                conn_info,
                req,
                next,
            )
        }))
        .merge(api::auth::public_read_routes().with_state(state.clone()));

    // Build protected routes using modular route builders
    let protected_routes = Router::new()
        .merge(vm_routes())
        .merge(vm_console_api::routes())
        .merge(api::hx_console::routes())
        .merge(api::hx_cluster::routes())
        .merge(api::web_listeners::routes())
        .merge(api::settings::routes())
        .merge(api::system_role::routes())
        .merge(api::system_role_migrate::routes())
        .merge(api::occlumency_policy::routes())
        .merge(api::vm_import::routes(&state))
        .merge(container_routes())
        .merge(api::container_runtimes::routes())
        .merge(template_routes())
        .merge(auth_protected_routes())
        .merge(api::access_routes())
        .merge(storage_routes())
        .merge(monitoring_routes())
        .merge(network_routes())
        .merge(api::lane_m::routes(&state).await?)
        .merge(api::migration_jobs::routes())
        .merge(api::migration_peer::routes())
        .merge(api::node_summary::routes())
        .merge(api::node_memory::routes())
        .merge(api::guest_state::routes())
        .merge(sandbox_routes())
        .merge(domain_routes())
        .merge(api::node_disks::routes())
        .merge(api::system_admin::routes(&state))
        .merge(api::config_merge::routes())
        .merge(api::tasks::routes())
        .merge(api::ceph_admin::routes())
        .merge(api::ceph_install::routes())
        .merge(api::audit_view::routes())
        .merge(api::access_log::routes())
        .merge(api::security::routes())
        .merge(api::node_shell::routes())
        .merge(api::sdn_zones::routes(&state))
        .merge(api::sdn_ovs::routes(&state))
        .merge(api::vm_hw::routes())
        .merge(api::vm_guest_exec::routes())
        .merge(api::vm_isolation::routes())
        .merge(api::netvm::routes())
        .merge(api::attestation::routes())
        .merge(api::svcvm::routes())
        .merge(api::gaming::routes())
        .merge(api::remote_play::routes(&state))
        .merge(api::vm_devices::routes())
        .merge(api::mdev::routes())
        .merge(api::metric_servers::routes(&state))
        .merge(api::passthrough::routes())
        .merge(api::ovf::routes())
        .merge(api::libvirt_import::routes())
        .merge(api::proxmox_import::routes())
        .merge(api::import_cleanup::routes())
        .merge(api::esxi::routes())
        .merge(api::storage_volumes::routes())
        .merge(api::storage_content::routes())
        .merge(api::resource_pools::routes())
        .merge(api::inventory::routes())
        .merge(api::infra_map::routes())
        .merge(api::protection::routes())
        .merge(api::declarative::routes())
        .merge(api::firewall_objects::routes())
        .merge(api::sdn_cni::routes())
        .merge(api::host_net::routes(&state))
        .merge(api::mgmt_net::routes())
        .merge(api::net_dhcp::routes(&state))
        .merge(api::dashboards::routes(&state));
    #[cfg(feature = "s3-gateway")]
    let protected_routes = protected_routes.merge(api::s3_gateway::routes(&state));
    #[cfg(feature = "san")]
    let protected_routes = protected_routes.merge(api::san::routes(&state));

    // USE-flag gated route groups (see src/features.rs): a feature that was
    // not compiled in has no routes, so its endpoints answer 404.
    #[cfg(any(feature = "docker", feature = "podman"))]
    let protected_routes = protected_routes.merge(oci_routes());
    #[cfg(any(
        feature = "docker",
        feature = "podman",
        feature = "lxc",
        feature = "lxd",
        feature = "incus"
    ))]
    let protected_routes = protected_routes.merge(container_ws_routes());
    #[cfg(feature = "backup")]
    let protected_routes = protected_routes.merge(api::backup::routes(&state));
    #[cfg(feature = "cluster")]
    let protected_routes = protected_routes
        .merge(cluster_routes())
        .merge(api::ha_loop::routes())
        .merge(api::drain::routes())
        .merge(api::ct_move::routes())
        .merge(api::cluster_join::routes());

    // Raw Incus/LXD instances: list them, adopt VMs created outside Horcrux
    #[cfg(any(feature = "lxd", feature = "incus"))]
    let protected_routes = protected_routes.merge(api::incus_instances::routes());

    // LXC parity routes (templates, shutdown/reboot, pct set, resize, snapshots)
    #[cfg(feature = "lxc")]
    let protected_routes = protected_routes.merge(lxc_api::lxc_routes());

    // Add Kubernetes routes if feature is enabled
    #[cfg(feature = "kubernetes")]
    let protected_routes = protected_routes.merge(kubernetes_routes());

    // Add NAS routes if feature is enabled
    #[cfg(feature = "nas")]
    let protected_routes = protected_routes.merge(nas_routes());

    let protected_routes = protected_routes
        // WebSocket endpoint for real-time updates
        .route("/api/ws", get(websocket::ws_handler::<AppState>))
        .with_state(state.clone());
    // The same routes for the root-only local admin socket (no login there;
    // see local_socket.rs): one route table for both doors.
    #[cfg(any(feature = "lxd", feature = "incus"))]
    let local_socket_routes = protected_routes.clone();
    let protected_routes = protected_routes
        // Guest operations (start, shutdown, clone, backup, ...) go to the
        // task log; innermost, so only authorized calls are recorded.
        .layer(axum_middleware::from_fn(api::tasks::record_guest_actions))
        .layer(axum_middleware::from_fn_with_state(
            state.clone(),
            sandbox_protection,
        ))
        .layer(axum_middleware::from_fn_with_state(
            state.clone(),
            domain_protection,
        ))
        // Every protected route: permission check (inner) after
        // authentication (outer layer, runs first).
        .layer(axum_middleware::from_fn_with_state(
            state.clone(),
            middleware::rbac::rbac_middleware::<AppState>,
        ))
        // Per-user rate limit: runs after authentication, so it is keyed by
        // the caller, not by the client IP.
        .layer({
            let rate_limiter = rate_limiter.clone();
            axum_middleware::from_fn(move |conn_info, req, next| {
                middleware::rate_limit::rate_limit_middleware(
                    rate_limiter.clone(),
                    conn_info,
                    req,
                    next,
                )
            })
        })
        // Tell the access log who the authenticated caller is.
        .layer(axum_middleware::from_fn(api::access_log::identify))
        .layer(axum_middleware::from_fn_with_state(
            state.clone(),
            middleware::auth::auth_middleware::<AppState>,
        ));

    let access_log = api::access_log::init(&horcrux_config);
    #[cfg(any(feature = "lxd", feature = "incus"))]
    let local_socket_log = access_log.clone();
    let fallback_log = access_log.clone();

    // The access-log layer below wraps the routed handlers, but a request for
    // an unknown path falls through to `serve_dir` (the static/SPA fallback),
    // which is attached after the layers and so bypasses them. An unmatched
    // `/api/...` request (e.g. a probe of a non-existent endpoint) must still
    // be recorded, so wrap the fallback with the recorder too. Static assets
    // are left out of the rate-limit/CORS layers on purpose (a page load pulls
    // many files); the recorder itself only logs `/api/...` paths, so real
    // asset requests pass through it untouched.
    let serve_dir = {
        use tower::Layer as _;
        let access_log_fb = access_log.clone();
        axum_middleware::from_fn(move |conn_info, req, next| {
            api::access_log::record_middleware(access_log_fb.clone(), conn_info, req, next)
        })
        .layer(serve_dir)
    };

    // Build main app with public and protected routes
    let app = Router::new()
        .route("/api/health", get(health_check))
        .route(
            "/api/version",
            get(api::system_admin::versions::public_version),
        )
        .route("/api/health/detailed", get(health_detailed))
        .route("/api/health/live", get(liveness_probe))
        .route("/api/health/ready", get(readiness_probe))
        .with_state(state.clone())
        // Compiled-in features (USE flags), read by the UI to hide the rest
        .merge(features::routes())
        // Read-only infrastructure map for share-key holders (live view, stats widget, map component)
        .merge(api::infra_map::public_routes().with_state(state.clone()))
        .merge(api::ui_kit::public_routes().with_state(state.clone()))
        // Host shutdown/boot hook: token-authenticated, loopback tooling.
        .merge(api::guest_state::agent::routes().with_state(state.clone()))
        // Horcrux Console resume after a failover/migration: the signed
        // resume grant is the credential (the user may have signed in on
        // the node that failed).
        .merge(api::hx_console::public_routes().with_state(state.clone()))
        // Merge OpenAPI / Swagger UI routes (public, for documentation)
        .merge(openapi::openapi_routes())
        // Merge protected routes (with auth middleware)
        .merge(protected_routes)
        // Merge auth router with strict rate limiting (public routes)
        .merge(auth_router)
        // Add middleware layers (in reverse order of execution)
        // Websocket upgrades must come from this host's own pages.
        .layer(axum_middleware::from_fn(middleware::csrf::ws_origin_guard))
        .layer(axum_middleware::from_fn(move |req, next| {
            middleware::cors::cors_middleware(cors_config.clone(), req, next)
        }))
        // Anonymous requests: per-IP limit (credentialed ones are limited
        // per user inside the protected routes).
        .layer(axum_middleware::from_fn(move |conn_info, req, next| {
            middleware::rate_limit::anonymous_rate_limit_middleware(
                anon_rate_limiter.clone(),
                conn_info,
                req,
                next,
            )
        }))
        // API access log: every /api request with caller, client and outcome
        .layer(axum_middleware::from_fn(move |conn_info, req, next| {
            api::access_log::record_middleware(access_log.clone(), conn_info, req, next)
        }))
        // Prometheus: count every request by route pattern and status
        .layer(axum_middleware::from_fn_with_state(
            state.clone(),
            api::prometheus_export::count_http_requests,
        ))
        // Note: Auth middleware will be added per-route or per-group later
        // Serve static files (frontend) - must be last to act as fallback
        // The fallback is added after the layers above, so they do not wrap
        // it: give it the access log itself, so an unknown /api path (404)
        // is recorded like every other failed call.
        .fallback_service(Router::new().fallback_service(serve_dir).layer(
            axum_middleware::from_fn(move |conn_info, req, next| {
                api::access_log::record_middleware(fallback_log.clone(), conn_info, req, next)
            }),
        ));

    // Set up graceful shutdown
    let shutdown_coordinator = shutdown::ShutdownCoordinator::new();
    let graceful = shutdown::GracefulShutdown::new(shutdown_coordinator.clone());

    // Clone managers for cleanup from state
    let db_for_cleanup = state.database.clone();
    let ws_for_cleanup = state.ws_state.clone();
    let monitoring_for_cleanup = state.monitoring_manager.clone();
    let scheduler_for_cleanup = state.snapshot_scheduler.clone();

    // Start server: HTTPS by default (plain HTTP on the same port is
    // redirected), plain HTTP only when TLS is turned off.
    let scheme = if horcrux_config.server.tls_enabled {
        "https"
    } else {
        "http"
    };
    let host = horcrux_config.server.host.clone();
    let bind_addr = |port: u16| {
        if host.contains(':') {
            format!("[{}]:{}", host, port)
        } else {
            format!("{}:{}", host, port)
        }
    };
    // Main port first, then the extra HTTPS ports. A port that cannot be bound
    // (for example 443 without CAP_NET_BIND_SERVICE) is logged and skipped as
    // long as at least one listener works; with none, start fails loudly.
    let mut listeners = Vec::new();
    let mut bind_errors = Vec::new();
    let mut https_ports = vec![horcrux_config.server.port];
    https_ports.extend(horcrux_config.server.extra_https_ports.iter().copied());
    for port in https_ports {
        let addr = bind_addr(port);
        match TcpListener::bind(&addr).await {
            Ok(l) => {
                info!("Horcrux API listening on {}://{}", scheme, addr);
                listeners.push(l);
            }
            Err(e) => {
                tracing::error!("cannot listen on {}: {}", addr, e);
                bind_errors.push(format!("{addr}: {e}"));
            }
        }
    }
    if listeners.is_empty() {
        return Err(anyhow::anyhow!(
            "Horcrux API could not bind any listener ({}). Ports below 1024 need \
             CAP_NET_BIND_SERVICE (the shipped OpenRC script and systemd unit grant it); \
             change the ports in /etc/horcrux/config.toml [server] or Settings > Web listeners",
            bind_errors.join("; ")
        ));
    }
    let mut redirect_listeners = Vec::new();
    if let Some(port) = horcrux_config.server.http_redirect_port {
        if horcrux_config.server.tls_enabled {
            let raddr = bind_addr(port);
            match TcpListener::bind(&raddr).await {
                Ok(l) => {
                    info!("HTTP redirect / ACME challenge listener on {}", raddr);
                    redirect_listeners.push(l);
                }
                Err(e) => tracing::warn!(
                    "HTTP redirect listener on {} not started: {} (set http_redirect_port to another port or null to turn it off)",
                    raddr,
                    e
                ),
            }
        }
    }

    #[cfg(any(feature = "lxd", feature = "incus"))]
    let incus_admin = api::incus_instances::local::start(local_socket::router(
        local_socket_routes,
        &state,
        local_socket_log,
    ))
    .await;

    let shutdown_signal = graceful.signal();
    tls::server::serve(
        listeners,
        redirect_listeners,
        app,
        horcrux_config
            .server
            .tls_enabled
            .then(|| state.tls_manager.clone()),
        shutdown_signal,
    )
    .await?;

    #[cfg(any(feature = "lxd", feature = "incus"))]
    drop(incus_admin);

    // Run cleanup after server stops
    info!("Server stopped, running cleanup...");

    // Hand the cluster console floating address over at once.
    api::hx_cluster::release_on_shutdown().await;

    // Stop scheduler
    scheduler_for_cleanup.stop().await;

    // Stop monitoring
    monitoring_for_cleanup.stop_collection().await;
    // Write the metrics history that is still queued (up to a minute of samples) so a restart loses none of it.
    monitoring_for_cleanup.close_history().await;

    // Close WebSocket connections
    ws_for_cleanup.close_all().await;

    // Close database
    db_for_cleanup.close().await;

    info!("Cleanup complete, exiting");

    Ok(())
}

// =============================================================================
// Route Builder Functions
// =============================================================================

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

/// Build container-related routes
fn container_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/containers", get(list_containers))
        .route("/api/containers", post(create_container))
        .route("/api/containers/:id", get(get_container))
        .route("/api/containers/:id", delete(delete_container))
        .route("/api/containers/:id/start", post(start_container))
        .route("/api/containers/:id/stop", post(stop_container))
        .route("/api/containers/:id/pause", post(pause_container))
        .route("/api/containers/:id/resume", post(resume_container))
        .route("/api/containers/:id/status", get(get_container_status))
        .route("/api/containers/:id/power", get(get_container_power))
        .route("/api/containers/:id/exec", post(exec_container_command))
        .route("/api/containers/:id/clone", post(clone_container))
}

/// Image management routes (Docker + Podman) - see container/image.rs.
/// Runtime is selected via `?runtime=docker|podman` query param, defaulting
/// to docker, consistent with Portainer's per-environment image view.
#[cfg(any(feature = "docker", feature = "podman"))]
fn image_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/images", get(list_images))
        .route("/api/images/pull", post(pull_image))
        .route("/api/images/:id", get(inspect_image))
        .route("/api/images/:id", delete(remove_image))
        .route("/api/images/:id/tag", post(tag_image))
}

/// Volume management routes - see container/volume.rs.
#[cfg(any(feature = "docker", feature = "podman"))]
fn volume_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/volumes", get(list_volumes))
        .route("/api/volumes", post(create_container_volume))
        .route("/api/volumes/:name", get(inspect_volume))
        .route("/api/volumes/:name", delete(remove_volume))
}

/// Container-runtime network routes (docker/podman bridge networks - not
/// Horcrux's own SDN/CNI, see container/cnetwork.rs).
#[cfg(any(feature = "docker", feature = "podman"))]
fn container_network_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/container-networks", get(list_container_networks))
        .route("/api/container-networks", post(create_container_network))
        .route(
            "/api/container-networks/:id",
            get(inspect_container_network),
        )
        .route(
            "/api/container-networks/:id",
            delete(remove_container_network),
        )
        .route(
            "/api/container-networks/:id/connect",
            post(connect_container_network),
        )
        .route(
            "/api/container-networks/:id/disconnect",
            post(disconnect_container_network),
        )
}

/// Compose/stack deployment routes - see container/stack.rs.
#[cfg(any(feature = "docker", feature = "podman"))]
fn stack_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/stacks", get(list_stacks))
        .route("/api/stacks", post(deploy_stack))
        .route("/api/stacks/:id", get(get_stack))
        .route("/api/stacks/:id", delete(remove_stack).put(update_stack))
        .route("/api/stacks/:id/start", post(start_stack))
        .route("/api/stacks/:id/stop", post(stop_stack))
}

/// Ticket-issuing routes for the container WebSocket endpoints (logs,
/// interactive exec, events feed). The actual WebSocket upgrade endpoints
/// are registered directly on the app router (public, ticket-authenticated
/// - see console's `/api/console/*/ws/:ticket` for the exact same pattern).
#[cfg(any(
    feature = "docker",
    feature = "podman",
    feature = "lxc",
    feature = "lxd",
    feature = "incus"
))]
fn container_ws_ticket_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/api/containers/:id/logs-ticket",
            post(create_container_logs_ticket),
        )
        .route(
            "/api/containers/:id/exec-ticket",
            post(create_container_exec_ticket),
        )
        .route(
            "/api/containers/events-ticket",
            post(create_container_events_ticket),
        )
        .route(
            "/api/containers/:id/console-ticket",
            post(create_container_console_ticket),
        )
}

/// Docker/Podman-only route groups (images, volumes, runtime networks,
/// stacks), behind the gate that refuses a `runtime` this build was
/// compiled without.
#[cfg(any(feature = "docker", feature = "podman"))]
fn oci_routes() -> Router<Arc<AppState>> {
    Router::new()
        .merge(image_routes())
        .merge(volume_routes())
        .merge(container_network_routes())
        .merge(stack_routes())
        .layer(axum_middleware::from_fn(features::oci_runtime_gate))
}

/// Container log/exec/console WebSockets and their tickets: Docker/Podman
/// and (lane J) LXC consoles, so they must exist in an lxc-only build too.
#[cfg(any(
    feature = "docker",
    feature = "podman",
    feature = "lxc",
    feature = "lxd",
    feature = "incus"
))]
fn container_ws_routes() -> Router<Arc<AppState>> {
    Router::new()
        .merge(container_ws_ticket_routes())
        // Container logs/exec/events WebSocket endpoints (ticket-authenticated,
        // same pattern as the VNC/serial console WebSockets).
        .route(
            "/api/containers/ws/logs/:ticket_id",
            get(container_logs_websocket_handler),
        )
        .route(
            "/api/containers/ws/exec/:ticket_id",
            get(container_exec_websocket_handler),
        )
        .route(
            "/api/containers/ws/events/:ticket_id",
            get(container_events_websocket_handler),
        )
        .route(
            "/api/containers/ws/console/:ticket_id",
            get(container_console_websocket_handler),
        )
        .layer(axum_middleware::from_fn(features::oci_runtime_gate))
}

/// Build template and cloud-init routes (backup routes live in
/// src/api/backup.rs, USE=backup).
fn template_routes() -> Router<Arc<AppState>> {
    Router::new()
        // Cloud-init endpoints
        .route("/api/cloudinit/:vm_id", post(generate_cloudinit))
        .route("/api/cloudinit/:vm_id", delete(delete_cloudinit))
        // Template endpoints
        .route("/api/templates", get(list_templates))
        .route("/api/templates", post(create_template))
        .route("/api/templates/:id", get(get_template))
        .route("/api/templates/:id", delete(delete_template))
        .route("/api/templates/:id/clone", post(clone_template))
}

/// Audit log routes (users, roles, sessions and the rest of access control
/// live in `api::auth`).
fn auth_protected_routes() -> Router<Arc<AppState>> {
    Router::new()
        // Audit log endpoints
        .route("/api/audit/events", get(query_audit_events))
        .route("/api/audit/stats", get(get_audit_stats))
        .route("/api/audit/security-events", get(get_security_events))
        .route("/api/audit/failed-logins", get(get_failed_logins))
        .route("/api/audit/brute-force", get(detect_brute_force_attempts))
}

/// Build storage-related routes (pools, GPU, TLS, Vault)
fn storage_routes() -> Router<Arc<AppState>> {
    Router::new()
        // Storage pool endpoints
        .route("/api/storage/pools", get(list_storage_pools))
        .route("/api/storage/pools/:id", get(get_storage_pool))
        .route("/api/storage/pools", post(add_storage_pool))
        .route("/api/storage/pools/:id", delete(remove_storage_pool))
        .route("/api/storage/pools/:id", put(update_storage_pool))
        // GPU passthrough endpoints
        .route("/api/gpu/devices", get(list_gpu_devices))
        .route("/api/gpu/devices/scan", post(scan_gpu_devices))
        .route("/api/gpu/devices/:pci_address", get(get_gpu_device))
        .route(
            "/api/gpu/devices/:pci_address/bind-vfio",
            post(bind_gpu_to_vfio),
        )
        .route(
            "/api/gpu/devices/:pci_address/unbind-vfio",
            post(unbind_gpu_from_vfio),
        )
        .route(
            "/api/gpu/devices/:pci_address/iommu-group",
            get(get_gpu_iommu_group),
        )
        .route("/api/gpu/iommu-status", get(check_iommu_status))
        // Vault endpoints
        .route("/api/vault/config", get(get_vault_config))
        .route("/api/vault/config", post(update_vault_config))
        .route("/api/vault/secret/:path", get(read_vault_secret))
        .route("/api/vault/secret/:path", post(write_vault_secret))
        .route("/api/vault/secret/:path", delete(delete_vault_secret))
        .route("/api/vault/secrets/:path", get(list_vault_secrets))
}

/// Build monitoring-related routes (metrics, alerts, webhooks, observability)
fn monitoring_routes() -> Router<Arc<AppState>> {
    Router::new()
        // Monitoring endpoints
        .route("/api/monitoring/node", get(get_node_stats))
        .route("/api/monitoring/vms", get(get_all_vm_stats))
        .route("/api/monitoring/vms/:id", get(get_vm_stats))
        .route("/api/monitoring/containers", get(get_all_container_stats))
        .route("/api/monitoring/containers/:id", get(get_container_stats))
        .route("/api/monitoring/storage", get(get_all_storage_stats))
        .route("/api/monitoring/storage/:name", get(get_storage_stats))
        .route("/api/monitoring/history/:metric", get(get_metric_history))
        .route("/api/monitoring/history", get(get_history_index))
        .route("/api/monitoring/history-multi", get(get_history_multi))
        // Alert system endpoints
        .route("/api/alerts/rules", get(list_alert_rules))
        .route("/api/alerts/rules", post(create_alert_rule))
        .route("/api/alerts/rules/:rule_id", delete(delete_alert_rule))
        .route("/api/alerts/active", get(list_active_alerts))
        .route("/api/alerts/history", get(get_alert_history))
        .route(
            "/api/alerts/:rule_id/:target/acknowledge",
            post(acknowledge_alert),
        )
        .route("/api/alerts/notifications", get(list_notification_channels))
        .route("/api/alerts/notifications", post(add_notification_channel))
        // OpenTelemetry endpoints
        .route("/api/observability/config", get(get_otel_config))
        .route("/api/observability/config", post(update_otel_config))
        .route("/api/observability/status", get(get_otel_status))
        .route(
            "/api/observability/export/metrics",
            post(export_metrics_now),
        )
        // Prometheus metrics endpoint
        .route("/metrics", get(prometheus_metrics))
        // Webhook endpoints
        .route("/api/webhooks", get(list_webhooks))
        .route("/api/webhooks", post(create_webhook))
        .route("/api/webhooks/:id", get(get_webhook))
        .route("/api/webhooks/:id", post(update_webhook))
        .route("/api/webhooks/:id", delete(delete_webhook))
        .route("/api/webhooks/:id/test", post(test_webhook))
        .route("/api/webhooks/:id/deliveries", get(get_webhook_deliveries))
}

/// Build cluster-related routes (nodes, HA) (USE=cluster)
#[cfg(feature = "cluster")]
fn cluster_routes() -> Router<Arc<AppState>> {
    Router::new()
        // Cluster management
        .route("/api/cluster/status", get(get_cluster_status))
        .route("/api/cluster/local-usage", get(get_local_node_usage))
        .route("/api/cluster/nodes", get(list_cluster_nodes))
        .route(
            "/api/cluster/nodes/:name",
            post(add_cluster_node).delete(remove_cluster_node),
        )
        .route(
            "/api/cluster/nodes/:name/priority",
            axum::routing::patch(set_node_priority),
        )
        .route(
            "/api/cluster/nodes/:name/caps",
            axum::routing::put(set_node_caps),
        )
        .route(
            "/api/cluster/nodes/:name/migration-targets",
            get(get_migration_targets),
        )
        .route("/api/cluster/nics", get(get_local_nics))
        .route("/api/cluster/cpu-groups", get(get_cpu_groups))
        .route("/api/cluster/power/plan", post(plan_cluster_power))
        .route("/api/cluster/power/status", get(get_cluster_power_status))
        .route("/api/cluster/power/wake", post(wake_cluster_node))
        .route("/api/cluster/power/bmc-on", post(bmc_power_on_node))
        .route("/api/cluster/power/down", post(power_down_node))
        .route(
            "/api/cluster/power/auto",
            get(get_power_auto).put(set_power_auto),
        )
        .route("/api/cluster/quorum/plan", get(get_quorum_plan))
        .route(
            "/api/cluster/quorum/qdevice",
            get(get_qdevice).put(set_qdevice),
        )
        .route("/api/cluster/architecture", get(get_cluster_architecture))
        .route("/api/cluster/find-node", post(find_best_node_for_vm))
        // HA (High Availability) endpoints
        .route("/api/ha/resources", get(list_ha_resources))
        .route("/api/ha/resources", post(add_ha_resource))
        .route("/api/ha/resources/:vm_id", delete(remove_ha_resource))
        .route("/api/ha/status", get(get_ha_status))
        .route("/api/ha/groups", post(create_ha_group))
        .route("/api/ha/groups", get(list_ha_groups))
        .route("/api/ha/groups/:name", put(update_ha_group))
        .route("/api/ha/groups/:name", delete(delete_ha_group))
        .route(
            "/api/ha/groups/:name/resources",
            post(assign_ha_group_resource),
        )
}

/// Build firewall routes (CNI networks and network policies: api/sdn_cni.rs)
fn network_routes() -> Router<Arc<AppState>> {
    Router::new()
        // Firewall endpoints
        .route("/api/firewall/rules", get(list_firewall_rules))
        .route("/api/firewall/rules", post(add_firewall_rule))
        .route("/api/firewall/rules/:id", delete(delete_firewall_rule))
        .route("/api/firewall/security-groups", get(list_security_groups))
        .route(
            "/api/firewall/security-groups/:name",
            get(get_security_group),
        )
        .route("/api/firewall/:scope/apply", post(apply_firewall_rules))
}

/// Build Kubernetes-related routes (conditionally compiled)
#[cfg(feature = "kubernetes")]
fn kubernetes_routes() -> Router<Arc<AppState>> {
    Router::new()
        // Kubernetes cluster management
        .route("/api/k8s/clusters", get(k8s_list_clusters))
        .route("/api/k8s/clusters", post(k8s_connect_cluster))
        .route("/api/k8s/clusters/:cluster_id", get(k8s_get_cluster))
        .route("/api/k8s/clusters/:cluster_id", delete(k8s_delete_cluster))
        .route(
            "/api/k8s/clusters/:cluster_id/reconnect",
            post(k8s_reconnect_cluster),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/health",
            get(k8s_get_cluster_health),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/version",
            get(k8s_get_cluster_version),
        )
        // Kubernetes namespaces
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces",
            get(k8s_list_namespaces),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces",
            post(k8s_create_namespace),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace",
            get(k8s_get_namespace),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace",
            delete(k8s_delete_namespace),
        )
        // Kubernetes nodes
        .route("/api/k8s/clusters/:cluster_id/nodes", get(k8s_list_nodes))
        .route(
            "/api/k8s/clusters/:cluster_id/nodes/:node",
            get(k8s_get_node),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/nodes/:node/cordon",
            post(k8s_cordon_node),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/nodes/:node/uncordon",
            post(k8s_uncordon_node),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/nodes/:node/drain",
            post(k8s_drain_node),
        )
        // Kubernetes pods
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/pods",
            get(k8s_list_pods),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/pods/:pod",
            get(k8s_get_pod),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/pods/:pod",
            delete(k8s_delete_pod),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/pods/:pod/logs",
            get(k8s_get_pod_logs),
        )
        // Kubernetes deployments
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/deployments",
            get(k8s_list_deployments),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/deployments/:deployment",
            get(k8s_get_deployment),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/deployments/:deployment/scale",
            post(k8s_scale_deployment),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/deployments/:deployment/restart",
            post(k8s_restart_deployment),
        )
        // Kubernetes events
        .route("/api/k8s/clusters/:cluster_id/events", get(k8s_list_events))
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/events",
            get(k8s_list_namespace_events),
        )
        // Kubernetes services
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/services",
            get(k8s_list_services),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/services",
            post(k8s_create_service),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/services/:service",
            get(k8s_get_service),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/services/:service",
            delete(k8s_delete_service),
        )
        // Kubernetes ingresses
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/ingresses",
            get(k8s_list_ingresses),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/ingresses",
            post(k8s_create_ingress),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/ingresses/:ingress",
            get(k8s_get_ingress),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/ingresses/:ingress",
            delete(k8s_delete_ingress),
        )
        // Kubernetes configmaps
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/configmaps",
            get(k8s_list_configmaps),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/configmaps",
            post(k8s_create_configmap),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/configmaps/:name",
            get(k8s_get_configmap),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/configmaps/:name",
            delete(k8s_delete_configmap),
        )
        // Kubernetes secrets
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/secrets",
            get(k8s_list_secrets),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/secrets",
            post(k8s_create_secret),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/secrets/:name",
            get(k8s_get_secret),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/secrets/:name",
            delete(k8s_delete_secret),
        )
        // Kubernetes PVCs
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/pvcs",
            get(k8s_list_pvcs),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/pvcs",
            post(k8s_create_pvc),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/pvcs/:name",
            get(k8s_get_pvc),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/pvcs/:name",
            delete(k8s_delete_pvc),
        )
        // Kubernetes statefulsets
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/statefulsets",
            get(k8s_list_statefulsets),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/statefulsets/:name",
            get(k8s_get_statefulset),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/statefulsets/:name/scale",
            post(k8s_scale_statefulset),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/statefulsets/:name",
            delete(k8s_delete_statefulset),
        )
        // Kubernetes daemonsets
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/daemonsets",
            get(k8s_list_daemonsets),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/daemonsets/:name",
            get(k8s_get_daemonset),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/daemonsets/:name",
            delete(k8s_delete_daemonset),
        )
        // Kubernetes jobs
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/jobs",
            get(k8s_list_jobs),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/jobs/:name",
            get(k8s_get_job),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/jobs/:name",
            delete(k8s_delete_job),
        )
        // Kubernetes cronjobs
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/cronjobs",
            get(k8s_list_cronjobs),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/cronjobs/:name",
            get(k8s_get_cronjob),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/cronjobs/:name",
            delete(k8s_delete_cronjob),
        )
        // Kubernetes metrics
        .route(
            "/api/k8s/clusters/:cluster_id/metrics/nodes",
            get(k8s_get_node_metrics),
        )
        .route(
            "/api/k8s/clusters/:cluster_id/namespaces/:namespace/metrics/pods",
            get(k8s_get_pod_metrics),
        )
    // Helm repositories/charts/releases: api::helm (merged in main()).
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

// =============================================================================
// NAS Handler Functions (stubs - to be implemented)
// =============================================================================

#[cfg(any(feature = "lxd", feature = "incus"))]
mod local_socket;
#[cfg(feature = "nas")]
mod nas_auto;
#[cfg(feature = "nas")]
mod nas_handlers;

#[cfg(feature = "nas")]
use nas_auto::*;
#[cfg(feature = "nas")]
use nas_handlers::*;

// =============================================================================
// Re-export standardized error types
// =============================================================================
use crate::error::ApiError;

// API handlers

/// Simple liveness check
async fn health_check() -> &'static str {
    "OK"
}

/// Detailed health check with component status
async fn health_detailed(State(state): State<Arc<AppState>>) -> Json<health::HealthResponse> {
    let checker = health::HealthChecker::new(&horcrux_common::buildinfo::current().compact());

    let mut components = Vec::new();

    // Check database
    components.push(checker.check_database(&state.database).await);

    // Check monitoring
    components.push(checker.check_monitoring(&state.monitoring_manager).await);

    // Check storage
    components.push(checker.check_storage(&state.storage_manager).await);

    // Check VM manager
    components.push(checker.check_vm_manager(&state.vm_manager).await);

    // Check cluster
    components.push(checker.check_cluster(&state.cluster_manager).await);

    // Check WebSocket
    components.push(checker.check_websocket(&state.ws_state));

    Json(checker.build_response(components))
}

/// Liveness probe for container orchestration
async fn liveness_probe() -> Json<health::LivenessResponse> {
    let checker = health::HealthChecker::new(env!("CARGO_PKG_VERSION"));
    Json(checker.liveness())
}

/// Readiness probe for container orchestration
async fn readiness_probe(
    State(state): State<Arc<AppState>>,
) -> Result<Json<health::ReadinessResponse>, StatusCode> {
    let checker = health::HealthChecker::new(env!("CARGO_PKG_VERSION"));

    // Check critical components
    let db_health = checker.check_database(&state.database).await;

    let components = vec![db_health];
    let response = checker.readiness(&components);

    if response.ready {
        Ok(Json(response))
    } else {
        Err(StatusCode::SERVICE_UNAVAILABLE)
    }
}

fn domain_routes() -> Router<Arc<AppState>> {
    #[cfg(feature = "qemu")]
    return api::domains::routes();
    #[cfg(not(feature = "qemu"))]
    Router::new()
}

async fn domain_protection(
    State(state): State<Arc<AppState>>,
    params: Option<Path<std::collections::HashMap<String, String>>>,
    request: axum::extract::Request,
    next: axum_middleware::Next,
) -> axum::response::Response {
    #[cfg(feature = "qemu")]
    return api::domains::protect(State(state), params, request, next).await;
    #[cfg(not(feature = "qemu"))]
    {
        let _ = (state, params);
        next.run(request).await
    }
}

fn sandbox_routes() -> Router<Arc<AppState>> {
    #[cfg(feature = "qemu")]
    return api::sandbox::routes();
    #[cfg(not(feature = "qemu"))]
    Router::new()
}

async fn sandbox_protection(
    State(state): State<Arc<AppState>>,
    params: Option<Path<std::collections::HashMap<String, String>>>,
    request: axum::extract::Request,
    next: axum_middleware::Next,
) -> axum::response::Response {
    #[cfg(feature = "qemu")]
    return api::sandbox::protect(State(state), params, request, next).await;
    #[cfg(not(feature = "qemu"))]
    {
        let _ = (state, params);
        next.run(request).await
    }
}

async fn list_vms(State(state): State<Arc<AppState>>) -> Json<Vec<VmConfig>> {
    let vms = state.vm_manager.list_vms().await;
    #[cfg(feature = "qemu")]
    let vms = {
        let hidden = api::sandbox::disposable_ids(&state).await;
        vms.into_iter()
            .filter(|vm| !hidden.contains(&vm.id))
            .collect()
    };
    Json(vms)
}

async fn get_vm(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<VmConfig>, ApiError> {
    let vm = state.vm_manager.get_vm(&id).await?;
    Ok(Json(vm))
}

/// `POST /api/vms`: a VmConfig plus, for LXD/Incus VMs, the instance image.
#[derive(serde::Deserialize)]
struct CreateVmRequest {
    #[serde(flatten)]
    config: VmConfig,
    #[serde(default)]
    image: Option<String>,
    /// Guest OS type: sets machine, firmware, TPM, disk and network models
    /// (`GET /api/vms/os-types`). Absent or `other` = used as sent.
    #[serde(default)]
    os_type: Option<horcrux_common::OsKind>,
    /// Windows types: attach the virtio-win driver disc (default true;
    /// ignored when no such ISO is in the library).
    #[serde(default)]
    attach_drivers: Option<bool>,
}

/// `GET /api/vms/os-types`: the OS types of VM creation and what each sets.
async fn list_os_types(State(state): State<Arc<AppState>>) -> Json<serde_json::Value> {
    let drivers = api::vm_hw::find_drivers_iso(&state).await;
    let types: Vec<_> = horcrux_common::OsKind::ALL
        .iter()
        .map(|k| {
            let (min_mem, min_disk) = k.minimum();
            serde_json::json!({
                "id": k.id(), "label": k.label(), "summary": k.summary(),
                "windows": k.is_windows(),
                "min_memory_mb": min_mem, "min_disk_gb": min_disk,
                "drivers_disc": k.is_windows().then_some(drivers.is_some()),
            })
        })
        .collect();
    Json(serde_json::json!({
        "types": types,
        "drivers_iso": drivers,
        "drivers_hint": "Add virtio-win.iso to the ISO library (ISO page > download) to have it attached to new Windows VMs.",
    }))
}

async fn create_vm(
    State(state): State<Arc<AppState>>,
    auth_user: Option<axum::Extension<middleware::auth::AuthUser>>,
    Json(mut payload): Json<CreateVmRequest>,
) -> Result<(StatusCode, Json<VmConfig>), ApiError> {
    let vm_name = payload.config.name.clone();
    if let Some(kind) = payload.os_type {
        let drivers = if kind.is_windows() && payload.attach_drivers.unwrap_or(true) {
            api::vm_hw::find_drivers_iso(&state).await
        } else {
            None
        };
        horcrux_common::os_type::apply_os_preset(&mut payload.config, kind, drivers.as_deref())
            .map_err(ApiError::BadRequest)?;
    }
    // Disks placed on a storage pool: resolve the pool to its directory.
    api::storage_volumes::place_vm_disks(&state, &mut payload.config).await?;
    // Bridges exist on this host, the ISO is in the ISO library.
    api::vm_hw::check_host_hardware(&state, &payload.config.hardware).await?;
    let vm = state
        .vm_manager
        .create_vm_from_image(payload.config, payload.image)
        .await?;

    // Broadcast VM created event
    let username = auth_user
        .map(|u| u.username.clone())
        .unwrap_or_else(|| "system".to_string());
    state
        .ws_state
        .broadcast_vm_created(vm.id.clone(), vm_name, username);
    let _ = state
        .webhook_manager
        .trigger_event(
            webhooks::WebhookEventType::VmCreated,
            serde_json::json!({"vm_id": vm.id, "name": vm.name}),
        )
        .await;

    Ok((StatusCode::CREATED, Json(vm)))
}

/// An operator started/stopped an HA-managed VM: that is the state HA must
/// keep it in (a stopped one is not "failed" and is not restarted).
#[cfg(feature = "cluster")]
async fn ha_user_intent(state: &Arc<AppState>, vm_id: &str, want: ha::HaState) {
    if state.ha_manager.get_resource(vm_id).await.is_some() {
        let _ = state
            .ha_manager
            .update_resource_state(vm_id, want, None)
            .await;
    }
}

/// Tell event webhooks a VM changed state (`vm.state_changed`, plus the
/// specific `vm.started` / `vm.stopped`).
async fn emit_vm_state(state: &Arc<AppState>, vm: &VmConfig, old: &str) {
    let new = format!("{:?}", vm.status);
    if old == new {
        return;
    }
    let data = serde_json::json!({
        "vm_id": vm.id, "name": vm.name, "old_state": old, "new_state": new,
        "node": state.cluster_manager.get_local_node_name().await.unwrap_or_default(),
    });
    let _ = state
        .webhook_manager
        .trigger_event(webhooks::WebhookEventType::VmStateChanged, data.clone())
        .await;
    let specific = match vm.status {
        horcrux_common::VmStatus::Running if old != "Paused" => {
            Some(webhooks::WebhookEventType::VmStarted)
        }
        horcrux_common::VmStatus::Stopped => Some(webhooks::WebhookEventType::VmStopped),
        _ => None,
    };
    if let Some(ev) = specific {
        let _ = state.webhook_manager.trigger_event(ev, data).await;
    }
}

#[derive(Deserialize, Default)]
struct StartVmQuery {
    /// "Discard and start": set a saved state that no longer resumes aside
    /// (kept, not deleted) and start the VM normally.
    #[serde(default)]
    discard_state: bool,
}

async fn start_vm(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<StartVmQuery>,
) -> Result<Json<VmConfig>, ApiError> {
    api::protection::ensure_vm_unlocked(&state, &id, "starting it").await?;
    Ok(Json(start_vm_opts(&state, &id, q.discard_state).await?))
}

/// Start a VM the way the Start button does (resume from saved state when
/// there is one, HA intent, events, unattended-install cleanup); also used
/// by Wake-on-LAN (api::remote_play).
pub(crate) async fn start_vm_by_id(state: &Arc<AppState>, id: &str) -> Result<VmConfig, ApiError> {
    start_vm_opts(state, id, false).await
}

pub(crate) async fn start_vm_opts(
    state: &Arc<AppState>,
    id: &str,
    discard_state: bool,
) -> Result<VmConfig, ApiError> {
    let state = state.clone();
    let id = id.to_string();
    let old_status = state
        .vm_manager
        .get_vm(&id)
        .await
        .map(|vm| format!("{:?}", vm.status))
        .unwrap_or_else(|_| "unknown".to_string());

    // First start of a VM with stored provisioning: inject its secrets into
    // a seed disc now (never earlier, never kept after the boot).
    if !api::guest_state::engine::has_saved(&state, api::guest_state::GuestKind::Vm, &id) {
        api::security::guest_secrets::provision_on_start(&state, &id).await?;
    }
    // A guest with saved state resumes from it (starting it cold would make
    // the saved state stale).
    let vm = if api::guest_state::engine::has_saved(&state, api::guest_state::GuestKind::Vm, &id) {
        if discard_state {
            let g =
                api::guest_state::engine::find_guest(&state, api::guest_state::GuestKind::Vm, &id)
                    .await?;
            api::guest_state::engine::discard_and_start(&state, &g).await?;
        } else if let Err(e) =
            api::guest_state::engine::resume_guest(&state, api::guest_state::GuestKind::Vm, &id)
                .await
        {
            return Err(match e {
                horcrux_common::Error::Conflict(m) => horcrux_common::Error::Conflict(format!(
                    "{m} Use \"Discard and start\" (CLI: horcrux vm start {id} --discard-state; \
                     API: POST /api/vms/{id}/start?discard_state=true): the stale state is set \
                     aside, not deleted, and the VM starts normally."
                ))
                .into(),
                e => e.into(),
            });
        }
        state.vm_manager.get_vm(&id).await?
    } else {
        state.vm_manager.start_vm(&id).await?
    };
    #[cfg(feature = "cluster")]
    ha_user_intent(&state, &id, ha::HaState::Started).await;
    emit_vm_state(&state, &vm, &old_status).await;
    api::security::guest_secrets::watch_seed(&state, &id).await;
    // A gaming VM still installing Windows: its answer disc goes once the
    // installed guest's agent answers.
    if let Some(d) = crate::vm::rbd::vm_anchor(&vm) {
        if crate::vm::qemu::unattend_iso(&d).exists() {
            let poll = api::gaming::load_settings(&state).await.unattend_poll_secs;
            api::gaming::spawn_unattend_cleanup(state.clone(), id.clone(), d, poll);
        }
    }

    // Broadcast VM status change
    state
        .ws_state
        .broadcast_vm_status(id.clone(), old_status, format!("{:?}", vm.status));

    Ok(vm)
}

/// What the container's running power action is doing now (see
/// `GET /api/vms/:id/power`), with the runtime's own state.
async fn get_container_power(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let st = state.container_manager.get_container_status(&id).await?;
    Ok(Json(serde_json::json!({
        "state": st,
        "action": state.container_manager.power_status(&id),
    })))
}

async fn stop_vm(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<VmConfig>, ApiError> {
    // Runs to the end even when the client gives up (a closed tab must not
    // leave a half-done force off).
    tokio::spawn(stop_vm_task(state, id))
        .await
        .map_err(|e| ApiError::Internal(format!("stop task failed: {e}")))?
}

async fn stop_vm_task(state: Arc<AppState>, id: String) -> Result<Json<VmConfig>, ApiError> {
    api::protection::ensure_vm_unlocked(&state, &id, "stopping it").await?;
    let old_status = state
        .vm_manager
        .get_vm(&id)
        .await
        .map(|vm| format!("{:?}", vm.status))
        .unwrap_or_else(|_| "unknown".to_string());

    // Record the operator's intent BEFORE the process goes away: the HA loop restarts any Started resource whose QEMU is gone, and in the window
    // between the stop and the intent update (ha-failover run 3992, "a VM the operator stopped is not restarted by HA") it restarted the VM
    // the operator had just stopped. A failed stop gives the intent back.
    #[cfg(feature = "cluster")]
    let had_ha = state.ha_manager.get_resource(&id).await;
    #[cfg(feature = "cluster")]
    ha_user_intent(&state, &id, ha::HaState::Stopped).await;
    let vm = match state.vm_manager.stop_vm(&id).await {
        Ok(vm) => vm,
        Err(e) => {
            #[cfg(feature = "cluster")]
            if let Some(r) = had_ha {
                ha_user_intent(&state, &id, r.state).await;
            }
            return Err(e.into());
        }
    };
    emit_vm_state(&state, &vm, &old_status).await;

    // Broadcast VM status change
    state
        .ws_state
        .broadcast_vm_status(id.clone(), old_status, format!("{:?}", vm.status));

    Ok(Json(vm))
}

/// `DELETE /api/vms/:id?purge=1`: like Proxmox's "Purge from job
/// configurations", also take the VM out of every backup job (a job left
/// with no targets is removed) and remove its replication jobs, so no job
/// keeps failing on a VM that no longer exists. Off by default for API
/// callers; the UI sends it.
#[derive(serde::Deserialize, Default)]
struct DeleteVmQuery {
    #[serde(default, deserialize_with = "deserialize_flag")]
    purge: bool,
    /// Proxmox's "Destroy unreferenced disks owned by guest": also delete
    /// disk images named for this VM in its disk directories that no VM has
    /// attached (disks detached with "keep the file").
    #[serde(default, deserialize_with = "deserialize_flag")]
    destroy_unreferenced_disks: bool,
}

/// Is `file` a disk image Horcrux names for VM `id` (`<id>.qcow2`,
/// `<id>-disk<N>.qcow2`)?
fn owned_disk_name(id: &str, file: &str) -> bool {
    file == format!("{id}.qcow2")
        || file
            .strip_prefix(&format!("{id}-disk"))
            .and_then(|r| r.strip_suffix(".qcow2"))
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Disk images named for `vm` in the directories its disks live in that no
/// VM (this one included) has attached.
async fn unreferenced_disks(state: &AppState, vm: &VmConfig) -> Vec<std::path::PathBuf> {
    let canon = |p: &std::path::Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let mut dirs: Vec<std::path::PathBuf> = vm
        .disks
        .iter()
        .filter_map(|d| std::path::Path::new(&d.path).parent().map(canon))
        .collect();
    dirs.sort();
    dirs.dedup();
    let attached: std::collections::HashSet<std::path::PathBuf> = state
        .vm_manager
        .list_vms()
        .await
        .iter()
        .flat_map(|v| v.disks.iter().map(|d| canon(std::path::Path::new(&d.path))))
        .collect();
    let mut out = Vec::new();
    for dir in dirs {
        let Ok(mut rd) = tokio::fs::read_dir(&dir).await else {
            continue;
        };
        while let Ok(Some(e)) = rd.next_entry().await {
            let p = e.path();
            let named = p
                .file_name()
                .and_then(|f| f.to_str())
                .is_some_and(|f| owned_disk_name(&vm.id, f));
            if named && p.is_file() && !attached.contains(&canon(&p)) {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

/// `1`/`true`/`yes` (Proxmox sends `purge=1`).
fn deserialize_flag<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    let s = <String as serde::Deserialize>::deserialize(d)?;
    Ok(matches!(
        s.to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    ))
}

/// The backup jobs that change when `vm_id` is purged: `(job, Some(new
/// targets))` to update, `(job, None)` to delete (it had no other target).
#[cfg(feature = "backup")]
fn backup_job_purge_plan(
    jobs: &[crate::backup::BackupJob],
    vm_id: &str,
) -> Vec<(String, Option<Vec<String>>)> {
    jobs.iter()
        .filter(|j| j.targets.iter().any(|t| t == vm_id))
        .map(|j| {
            let rest: Vec<String> = j.targets.iter().filter(|t| *t != vm_id).cloned().collect();
            (j.id.clone(), (!rest.is_empty()).then_some(rest))
        })
        .collect()
}

async fn purge_vm_from_jobs(state: &AppState, vm_id: &str) {
    #[cfg(feature = "backup")]
    purge_vm_from_backup_jobs(state, vm_id).await;
    purge_vm_from_replication_jobs(state, vm_id).await;
}

#[cfg(feature = "backup")]
async fn purge_vm_from_backup_jobs(state: &AppState, vm_id: &str) {
    match state.backup_manager.list_jobs().await {
        Ok(jobs) => {
            for (job_id, targets) in backup_job_purge_plan(&jobs, vm_id) {
                let r = match targets {
                    Some(t) => match jobs.iter().find(|j| j.id == job_id) {
                        Some(j) => {
                            let mut j = j.clone();
                            j.targets = t;
                            state
                                .backup_manager
                                .update_job(&job_id, j)
                                .await
                                .map(|_| ())
                        }
                        None => Ok(()),
                    },
                    None => state.backup_manager.delete_job(&job_id).await,
                };
                match r {
                    Ok(()) => tracing::info!("VM {vm_id} purged from backup job {job_id}"),
                    Err(e) => {
                        tracing::warn!("VM {vm_id} deleted, backup job {job_id} kept it: {e}")
                    }
                }
            }
        }
        Err(e) => tracing::warn!("VM {vm_id} deleted, backup jobs not purged: {e}"),
    }
}

async fn purge_vm_from_replication_jobs(state: &AppState, vm_id: &str) {
    for job in state.replication_manager.list_jobs().await {
        if job.source_vm_id == vm_id {
            match state.replication_manager.delete_job(&job.id).await {
                Ok(()) => tracing::info!("VM {vm_id}: replication job {} removed", job.id),
                Err(e) => {
                    tracing::warn!("VM {vm_id} deleted, replication job {} kept: {e}", job.id)
                }
            }
        }
    }
}

async fn delete_vm(
    State(state): State<Arc<AppState>>,
    auth_user: Option<axum::Extension<middleware::auth::AuthUser>>,
    Path(id): Path<String>,
    q: Option<Query<DeleteVmQuery>>,
) -> Result<StatusCode, ApiError> {
    api::protection::ensure_vm_unlocked(&state, &id, "deleting it").await?;
    api::protection::ensure_vm_unprotected(&state, &id).await?;
    // Get VM name before deletion
    let q = q.map(|Query(q)| q).unwrap_or_default();
    let before = state.vm_manager.get_vm(&id).await.ok();
    let vm_name = before
        .as_ref()
        .map(|vm| vm.name.clone())
        .unwrap_or_else(|| id.clone());
    // found while the VM's disk directories are still known
    let stray = match (&before, q.destroy_unreferenced_disks) {
        (Some(vm), true) => unreferenced_disks(&state, vm).await,
        _ => Vec::new(),
    };

    state.vm_manager.delete_vm(&id).await?;
    for p in stray {
        // never under a linked clone (an overlay on that image)
        let users = state.vm_manager.vms_backed_by(&p).await;
        if !users.is_empty() {
            tracing::warn!(
                "VM {id} deleted; kept {} (base of {})",
                p.display(),
                users.join(", ")
            );
        } else if let Err(e) = tokio::fs::remove_file(&p).await {
            tracing::warn!(
                "VM {id} deleted; could not delete its unused disk {}: {e}",
                p.display()
            );
        } else {
            tracing::info!("VM {id}: unused disk {} deleted", p.display());
        }
    }
    api::protection::forget(&state, &api::protection::vm_key(&id)).await;
    // Its firewall goes with it: the rules used to stay stored, be
    // re-installed at every start, and apply to a new VM with the same id.
    if let Err(e) = state
        .firewall_manager
        .remove_guest_rules(FirewallScope::Vm(id.clone()))
        .await
    {
        tracing::warn!("VM {id} deleted, but its firewall rules stayed: {e}");
    }
    if q.purge {
        purge_vm_from_jobs(&state, &id).await;
    }

    // Broadcast VM deleted event
    let username = auth_user
        .map(|u| u.username.clone())
        .unwrap_or_else(|| "system".to_string());
    state
        .ws_state
        .broadcast_vm_deleted(id.clone(), vm_name.clone(), username);
    let _ = state
        .webhook_manager
        .trigger_event(
            webhooks::WebhookEventType::VmDeleted,
            serde_json::json!({"vm_id": id, "name": vm_name}),
        )
        .await;

    Ok(StatusCode::NO_CONTENT)
}

// VM Snapshot handlers

#[derive(serde::Deserialize)]
struct CreateSnapshotRequest {
    name: String,
    description: Option<String>,
    include_memory: Option<bool>,
}

async fn list_vm_snapshots(
    State(state): State<Arc<AppState>>,
    Path(vm_id): Path<String>,
) -> Result<Json<Vec<vm::snapshot::VmSnapshot>>, ApiError> {
    let snapshot_manager = state.snapshot_manager.read().await;
    let snapshots = snapshot_manager.list_snapshots(&vm_id);
    Ok(Json(snapshots))
}

async fn create_vm_snapshot(
    State(state): State<Arc<AppState>>,
    Path(vm_id): Path<String>,
    Json(req): Json<CreateSnapshotRequest>,
) -> Result<Json<vm::snapshot::VmSnapshot>, ApiError> {
    // Get VM config from database
    let vm_config = state
        .database
        .get_vm(&vm_id)
        .await
        .map_err(|_| ApiError::NotFound(format!("VM {} not found", vm_id)))?;

    let mut snapshot_manager = state.snapshot_manager.write().await;

    // Snapshot quotas: count what really exists, refuse (409) when a quota
    // would be exceeded, or prune per the quota's cleanup policy when it has
    // auto-cleanup on.
    refresh_quota_usage(&state, &snapshot_manager).await;
    let check = state
        .snapshot_quota_manager
        .check_quota(&vm_id, None, 0)
        .await
        .map_err(ApiError::from)?;
    if !check.can_create {
        return Err(ApiError::Conflict(format!(
            "Snapshot quota exceeded for VM {}: {}",
            vm_id,
            check.reason.unwrap_or_else(|| "quota exceeded".to_string())
        )));
    }
    for old_id in &check.suggested_cleanup {
        info!(
            "Snapshot quota auto-cleanup: deleting snapshot {} to make room",
            old_id
        );
        snapshot_manager
            .delete_snapshot(old_id)
            .await
            .map_err(ApiError::from)?;
    }

    let snapshot = snapshot_manager
        .create_snapshot(
            &vm_config,
            req.name,
            req.description,
            req.include_memory.unwrap_or(false),
        )
        .await
        .map_err(ApiError::from)?;

    Ok(Json(snapshot))
}

/// Recompute every per-VM and global snapshot quota's usage from the real
/// snapshots (the quota manager only keeps a cache; nothing else fills it).
async fn refresh_quota_usage(state: &AppState, snapshot_manager: &vm::snapshot::VmSnapshotManager) {
    use vm::snapshot_quota::{QuotaType, SnapshotUsageInfo};
    let all = snapshot_manager.all_snapshots();
    for quota in state.snapshot_quota_manager.list_quotas().await {
        let infos: Vec<SnapshotUsageInfo> = all
            .iter()
            .filter(|s| match quota.quota_type {
                QuotaType::PerVm => s.vm_id == quota.target_id,
                QuotaType::Global => true,
                // Pool membership of a snapshot is not tracked.
                QuotaType::PerPool => false,
            })
            .map(|s| SnapshotUsageInfo {
                snapshot_id: s.id.clone(),
                vm_id: s.vm_id.clone(),
                name: s.name.clone(),
                size_bytes: s.disk_snapshots.iter().map(|d| d.size_bytes).sum(),
                created_at: s.created_at,
                last_accessed_at: None,
            })
            .collect();
        if quota.quota_type == QuotaType::PerPool {
            continue;
        }
        if let Err(e) = state
            .snapshot_quota_manager
            .update_usage_cache(&quota.id, infos)
            .await
        {
            warn!(
                "Could not refresh usage of snapshot quota {}: {}",
                quota.id, e
            );
        }
    }
}

async fn get_vm_snapshot(
    State(state): State<Arc<AppState>>,
    Path((vm_id, snapshot_id)): Path<(String, String)>,
) -> Result<Json<vm::snapshot::VmSnapshot>, ApiError> {
    let snapshot_manager = state.snapshot_manager.read().await;

    let snapshot = snapshot_manager
        .get_snapshot(&snapshot_id)
        .ok_or_else(|| ApiError::NotFound(format!("Snapshot {} not found", snapshot_id)))?;

    // Verify snapshot belongs to this VM
    if snapshot.vm_id != vm_id {
        return Err(ApiError::NotFound(format!(
            "Snapshot not found for VM {}",
            vm_id
        )));
    }

    Ok(Json(snapshot.clone()))
}

async fn delete_vm_snapshot(
    State(state): State<Arc<AppState>>,
    Path((vm_id, snapshot_id)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let mut snapshot_manager = state.snapshot_manager.write().await;
    snapshot_of_vm(&snapshot_manager, &vm_id, &snapshot_id)?;

    snapshot_manager
        .delete_snapshot(&snapshot_id)
        .await
        .map_err(ApiError::from)?;

    Ok(StatusCode::OK)
}

/// A snapshot addressed as /vms/:id/snapshots/:snapshot_id must belong to
/// that VM (a snapshot id of another VM is "not found" here).
fn snapshot_of_vm(
    m: &vm::snapshot::VmSnapshotManager,
    vm_id: &str,
    snapshot_id: &str,
) -> Result<(), ApiError> {
    match m.get_snapshot(snapshot_id) {
        Some(s) if s.vm_id == vm_id => Ok(()),
        _ => Err(ApiError::NotFound(format!(
            "Snapshot {snapshot_id} not found for VM {vm_id}"
        ))),
    }
}

#[derive(serde::Deserialize)]
struct RestoreSnapshotRequest {
    restore_memory: Option<bool>,
    /// Put the VM's saved settings back too (default: yes when the snapshot
    /// holds them).
    restore_settings: Option<bool>,
}

/// What a rollback did, in words the UI shows as they are.
#[derive(serde::Serialize)]
struct RestoreOutcome {
    disks: bool,
    settings: bool,
    memory: bool,
    summary: String,
    settings_note: Option<String>,
    /// Settings that took effect at once / that wait for the next start.
    settings_applied: Vec<String>,
    settings_pending_restart: Vec<String>,
}

async fn restore_vm_snapshot(
    State(state): State<Arc<AppState>>,
    Path((vm_id, snapshot_id)): Path<(String, String)>,
    user: Option<axum::Extension<middleware::auth::AuthUser>>,
    Json(req): Json<RestoreSnapshotRequest>,
) -> Result<Json<RestoreOutcome>, ApiError> {
    let by = user.map(|axum::Extension(u)| u.username);
    let snapshot_manager = state.snapshot_manager.read().await;
    snapshot_of_vm(&snapshot_manager, &vm_id, &snapshot_id)?;
    let snap = snapshot_manager
        .get_snapshot(&snapshot_id)
        .cloned()
        .ok_or_else(|| ApiError::NotFound(format!("Snapshot {snapshot_id} not found")))?;
    let with_ram = snap.vm_state == vm::snapshot::VmSnapshotState::Running;
    let running = vm::qemu::QemuManager::process_running(&vm_id);
    let wants_settings = req.restore_settings.unwrap_or(true);
    let settings = wants_settings && snap.settings_saved;
    let restore_memory = req.restore_memory.unwrap_or(false);

    // A STOPPED VM gets its settings first: a RAM snapshot is loaded into a
    // QEMU started with them, and a refused setting leaves everything as it
    // was instead of rolling the disks back alone.
    let mut applied = Vec::new();
    let mut waiting = Vec::new();
    if settings && !running {
        let r = state
            .vm_manager
            .restore_settings(&vm_id, &snap.config_backup, by.clone())
            .await
            .map_err(|e| {
                ApiError::Conflict(format!(
                    "Nothing was rolled back: the saved settings cannot be put back ({e}). \
                     Roll back with restore_settings=false to restore the disks only."
                ))
            })?;
        applied = r.applied;
        waiting = r.pending_restart;
    }

    // A snapshot with saved RAM of a STOPPED VM: like Proxmox, the rollback
    // brings the VM back exactly where the snapshot was taken (running).
    // `loadvm` needs a running QEMU, so the VM is started on its disks
    // first, then the RAM state is loaded. Without restore_memory (or for
    // a disk-only snapshot) a stopped VM gets its disks rolled back only.
    let memory;
    if restore_memory && with_ram && !running {
        drop(snapshot_manager);
        state.vm_manager.start_vm(&vm_id).await?;
        let snapshot_manager = state.snapshot_manager.read().await;
        snapshot_manager
            .restore_snapshot(&snapshot_id, true)
            .await
            .map_err(ApiError::from)?;
        memory = true;
    } else {
        snapshot_manager
            .restore_snapshot(&snapshot_id, restore_memory)
            .await
            .map_err(ApiError::from)?;
        memory = with_ram && running;
        drop(snapshot_manager);
    }

    // A RUNNING VM: the RAM state is loaded first (it must match the
    // hardware it was saved with), then the settings follow, live or pending.
    if settings && running {
        let r = state
            .vm_manager
            .restore_settings(&vm_id, &snap.config_backup, by)
            .await?;
        applied = r.applied;
        waiting = r.pending_restart;
    }

    let mut parts = vec!["disks"];
    if settings {
        parts.push("settings");
    }
    if memory {
        parts.push("memory");
    }
    let mut summary = match parts.as_slice() {
        ["disks"] => "Rolled back disks only".to_string(),
        [a, b] => format!("Rolled back {a} and {b}"),
        [a, b, c] => format!("Rolled back {a}, {b} and {c}"),
        _ => "Rolled back".to_string(),
    };
    if !waiting.is_empty() {
        summary.push_str(&format!(
            " ({} setting{} apply after the VM is started again)",
            waiting.len(),
            if waiting.len() == 1 { "" } else { "s" }
        ));
    }
    let settings_note = if settings {
        None
    } else if !snap.settings_saved {
        Some(
            "This snapshot was taken before settings were saved with snapshots; \
             CPUs, memory and hardware stay as they are now."
                .to_string(),
        )
    } else {
        Some("Settings were left as they are now, as asked.".to_string())
    };
    Ok(Json(RestoreOutcome {
        disks: true,
        settings,
        memory,
        summary,
        settings_note,
        settings_applied: applied,
        settings_pending_restart: waiting,
    }))
}

async fn get_vm_snapshot_tree(
    State(state): State<Arc<AppState>>,
    Path(vm_id): Path<String>,
) -> Result<Json<Vec<vm::snapshot::SnapshotTreeNode>>, ApiError> {
    let snapshot_manager = state.snapshot_manager.read().await;
    let tree = snapshot_manager.build_snapshot_tree(&vm_id);
    Ok(Json(tree))
}

// Snapshot Schedule handlers
async fn list_snapshot_schedules(
    State(state): State<Arc<AppState>>,
) -> Json<Vec<vm::snapshot_scheduler::SnapshotSchedule>> {
    let schedules = state.snapshot_scheduler.list_schedules().await;
    Json(schedules)
}

async fn create_snapshot_schedule(
    State(state): State<Arc<AppState>>,
    Json(mut schedule): Json<vm::snapshot_scheduler::SnapshotSchedule>,
) -> Result<Json<vm::snapshot_scheduler::SnapshotSchedule>, ApiError> {
    // Generate ID if not provided
    if schedule.id.is_empty() {
        schedule.id = uuid::Uuid::new_v4().to_string();
    }

    // Set created_at
    schedule.created_at = chrono::Utc::now().timestamp();

    // Calculate next_run
    schedule.next_run = schedule
        .frequency
        .next_run_after(chrono::Utc::now().timestamp());

    state
        .snapshot_scheduler
        .add_schedule(schedule.clone())
        .await?;
    info!("Created snapshot schedule: {}", schedule.id);
    Ok(Json(schedule))
}

async fn get_snapshot_schedule(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<vm::snapshot_scheduler::SnapshotSchedule>, ApiError> {
    let schedule = state
        .snapshot_scheduler
        .get_schedule(&id)
        .await
        .ok_or_else(|| ApiError::NotFound(format!("Snapshot schedule '{}' not found", id)))?;
    Ok(Json(schedule))
}

async fn update_snapshot_schedule(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(mut schedule): Json<vm::snapshot_scheduler::SnapshotSchedule>,
) -> Result<Json<vm::snapshot_scheduler::SnapshotSchedule>, ApiError> {
    // Ensure ID matches
    schedule.id = id.clone();

    // Recalculate next_run if frequency changed
    schedule.next_run = schedule
        .frequency
        .next_run_after(chrono::Utc::now().timestamp());

    state
        .snapshot_scheduler
        .update_schedule(schedule.clone())
        .await?;
    info!("Updated snapshot schedule: {}", id);
    Ok(Json(schedule))
}

async fn delete_snapshot_schedule(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.snapshot_scheduler.remove_schedule(&id).await?;
    info!("Deleted snapshot schedule: {}", id);
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
struct CloneVmRequest {
    name: String,
    #[serde(default)]
    id: Option<String>,
    #[serde(default = "default_clone_mode")]
    mode: String, // "full" or "linked"
    #[serde(default)]
    start: bool,
    #[serde(default)]
    mac_addresses: Option<Vec<String>>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    network_config: Option<vm::clone::NetworkConfig>,
    /// Storage pool (id) the clone's file disks go to (Proxmox "Target
    /// Storage"); default the node's VM storage directory. Directory-type
    /// pools only.
    #[serde(default)]
    storage: Option<String>,
    /// Snapshot (id or name) to clone from instead of the current state
    /// (Proxmox Clone > Snapshot): a full clone of the disks and hardware
    /// as they were at that snapshot. qcow2 disks only.
    #[serde(default)]
    snapshot: Option<String>,
}

/// The directory of a pool a clone's / restore's qcow2 disks can go to.
async fn file_pool_dir(state: &AppState, id: &str) -> Result<(String, String), ApiError> {
    let pool =
        state.storage_manager.get_pool(id).await.map_err(|_| {
            ApiError::ValidationError(format!("storage pool '{id}' does not exist"))
        })?;
    use storage::StorageType as T;
    if !matches!(
        pool.storage_type,
        T::Directory | T::Nfs | T::Cifs | T::CephFs | T::GlusterFs | T::BtrFs
    ) {
        return Err(ApiError::ValidationError(format!(
            "storage pool '{}' holds block volumes; clone into a directory-type pool",
            pool.name
        )));
    }
    if !pool.enabled {
        return Err(ApiError::ValidationError(format!(
            "storage pool '{}' is disabled",
            pool.name
        )));
    }
    Ok((pool.id, pool.path))
}

fn default_clone_mode() -> String {
    "full".to_string()
}

async fn clone_vm(
    State(state): State<Arc<AppState>>,
    Path(vm_id): Path<String>,
    Json(req): Json<CloneVmRequest>,
) -> Result<Json<VmConfig>, ApiError> {
    // Get source VM configuration
    let source_vm = state
        .database
        .get_vm(&vm_id)
        .await
        .map_err(|_| ApiError::NotFound(format!("VM {} not found", vm_id)))?;

    // Parse clone mode
    let clone_mode = match req.mode.as_str() {
        "full" => vm::clone::CloneMode::Full,
        "linked" => vm::clone::CloneMode::Linked,
        _ => {
            return Err(ApiError::BadRequest(format!(
                "Invalid clone mode: {}",
                req.mode
            )))
        }
    };

    let name = req.name.trim().to_string();
    if name.is_empty() {
        return Err(ApiError::BadRequest("The clone needs a name".to_string()));
    }

    // The next free number (`vm-104`) unless the caller picks one; an id
    // that's taken is refused before any disk is written (the clone's disk
    // is `<id>.qcow2`, so a reused id would overwrite that VM's disk).
    let new_id = match req
        .id
        .map(|i| i.trim().to_string())
        .filter(|i| !i.is_empty())
    {
        Some(id) => chosen_vm_id(&state, &id).await?,
        None => next_vm_id(&state).await,
    };

    // Clone > Snapshot: the configuration and per-disk qcow2 snapshot names
    // saved with that snapshot (looked up by id, then by name).
    let from_snapshot = match req.snapshot.as_deref().map(str::trim) {
        Some(sid) if !sid.is_empty() => {
            if matches!(clone_mode, vm::clone::CloneMode::Linked) {
                return Err(ApiError::BadRequest(
                    "A clone from a snapshot is always a full clone".to_string(),
                ));
            }
            let mgr = state.snapshot_manager.read().await;
            let snap = mgr
                .get_snapshot(sid)
                .filter(|s| s.vm_id == vm_id)
                .cloned()
                .or_else(|| {
                    mgr.list_snapshots(&vm_id)
                        .into_iter()
                        .find(|s| s.name == sid)
                })
                .ok_or_else(|| ApiError::NotFound(format!("VM {vm_id} has no snapshot {sid}")))?;
            let disks: std::collections::HashMap<String, String> = snap
                .disk_snapshots
                .iter()
                .filter(|d| d.storage_type == vm::snapshot::StorageType::Qcow2)
                .map(|d| (d.snapshot_path.clone(), d.snapshot_name.clone()))
                .collect();
            Some((snap.config_backup.clone(), disks))
        }
        _ => None,
    };

    // Recorded as a clone job, so it shows on the Clones page and in
    // `horcrux clone list/status`.
    let target_pool = match req.storage.as_deref().map(str::trim) {
        Some(id) if !id.is_empty() => Some(file_pool_dir(&state, id).await?),
        _ => None,
    };
    let jobs = &state.clone_job_manager;
    let job_id = jobs
        .create_job(vm_id.clone(), new_id.clone(), name.clone())
        .await;
    let _ = jobs.start_job(&job_id).await;
    let _ = jobs
        .update_progress(&job_id, vm::clone_progress::CloneStage::CloningDisk, 10)
        .await;

    let clone_options = vm::clone::CloneOptions {
        name,
        id: Some(new_id),
        mode: clone_mode,
        start: req.start,
        mac_addresses: req.mac_addresses,
        description: req.description,
        network_config: req.network_config,
    };

    let result: Result<VmConfig, ApiError> = async {
        let pool_cloner = target_pool
            .as_ref()
            .map(|(_, dir)| vm::clone::VmCloneManager::new(dir.clone()));
        let cloner = pool_cloner.as_ref().unwrap_or(state.clone_manager.as_ref());
        let cloned = match &from_snapshot {
            Some((snap_vm, disks)) => {
                cloner
                    .clone_vm_from_snapshot(snap_vm, disks, clone_options)
                    .await
            }
            None => cloner.clone_vm(&source_vm, clone_options).await,
        };
        let cloned_vm = cloned.map_err(|e| match e {
            horcrux_common::Error::Conflict(_)
            | horcrux_common::Error::Validation(_)
            | horcrux_common::Error::AlreadyExists(_)
            | horcrux_common::Error::NodeLacks { .. } => ApiError::from(e),
            e => ApiError::Internal(format!("Failed to clone VM: {}", e)),
        })?;
        let _ = jobs
            .update_progress(&job_id, vm::clone_progress::CloneStage::Finalizing, 90)
            .await;
        let mut cloned_vm = cloned_vm;
        if let Some((pool_id, dir)) = &target_pool {
            for d in cloned_vm.disks.iter_mut() {
                if std::path::Path::new(&d.path).starts_with(dir) {
                    d.storage = Some(pool_id.clone());
                }
            }
        }
        state.database.create_vm(&cloned_vm).await.map_err(|e| {
            ApiError::Internal(format!("Failed to save cloned VM to database: {}", e))
        })?;
        Ok(cloned_vm)
    }
    .await;

    let cloned_vm = match result {
        Ok(vm) => {
            let _ = jobs.complete_job(&job_id).await;
            vm
        }
        Err(e) => {
            let r = e.to_error_response();
            let _ = jobs.fail_job(&job_id, r.details.unwrap_or(r.message)).await;
            return Err(e);
        }
    };

    info!(
        "VM {} cloned successfully to {} (job {})",
        vm_id, cloned_vm.id, job_id
    );

    if req.start {
        return Ok(Json(state.vm_manager.start_vm(&cloned_vm.id).await?));
    }
    Ok(Json(cloned_vm))
}

/// Lowest number a generated VM id gets (like Proxmox's first VMID).
const FIRST_VM_NUMBER: u64 = 100;
/// Ids above this number are old `vm-<unix time>` ids: they never push the
/// counter up (the next id would be a ten-digit number again).
const MAX_COUNTED_VM_NUMBER: u64 = 99_999_999;

/// The number inside a VM id: `vm-104` and a bare `104` are both 104.
fn vm_id_number(id: &str) -> Option<u64> {
    id.strip_prefix("vm-")
        .unwrap_or(id)
        .parse::<u64>()
        .ok()
        .filter(|n| *n <= MAX_COUNTED_VM_NUMBER)
}

/// The next free id for a new VM: `vm-<N>`, N one above the highest
/// numbered VM (at least 100). Pure, so it is unit-tested.
fn next_free_vm_id<'a>(existing: impl IntoIterator<Item = &'a str>) -> String {
    let max = existing.into_iter().filter_map(vm_id_number).max();
    format!(
        "vm-{}",
        max.map_or(FIRST_VM_NUMBER, |m| (m + 1).max(FIRST_VM_NUMBER))
    )
}

/// A free VM id for a clone: the next number (`vm-104`). Skips a number
/// whose disk file is left over from a deleted VM, so no image of another
/// VM is ever overwritten.
async fn next_vm_id(state: &AppState) -> String {
    let ids: Vec<String> = state
        .vm_manager
        .list_vms()
        .await
        .into_iter()
        .map(|v| v.id)
        .collect();
    let mut id = next_free_vm_id(ids.iter().map(String::as_str));
    loop {
        let disk = state.config.paths.vm_storage.join(format!("{id}.qcow2"));
        if !disk.exists() && state.vm_manager.get_vm(&id).await.is_err() {
            return id;
        }
        let n = vm_id_number(&id).unwrap_or(FIRST_VM_NUMBER) + 1;
        id = format!("vm-{n}");
    }
}

/// `GET /api/vms/next-id`: the id a clone (or Create VM) gets when none is
/// chosen, so a dialog can show it before the user decides.
async fn get_next_vm_id(State(state): State<Arc<AppState>>) -> Json<serde_json::Value> {
    Json(serde_json::json!({"id": next_vm_id(&state).await}))
}

/// The id a caller chose for a clone: a bare number means `vm-<number>`.
/// A taken id (either spelling) is refused before any disk is written.
async fn chosen_vm_id(state: &AppState, raw: &str) -> Result<String, ApiError> {
    let raw = raw.trim();
    let id = if !raw.is_empty() && raw.chars().all(|c| c.is_ascii_digit()) {
        format!("vm-{raw}")
    } else {
        raw.to_string()
    };
    horcrux_core::validation::validate_vm_id(&id)
        .map_err(|e| ApiError::BadRequest(format!("VM ID {id}: {e}")))?;
    let bare = id.strip_prefix("vm-").unwrap_or(&id).to_string();
    for cand in [id.clone(), bare] {
        if state.vm_manager.get_vm(&cand).await.is_ok() {
            return Err(ApiError::Conflict(format!(
                "VM with ID {cand} already exists; pick another or leave the ID empty for {}",
                next_vm_id(state).await
            )));
        }
    }
    if state
        .config
        .paths
        .vm_storage
        .join(format!("{id}.qcow2"))
        .exists()
    {
        return Err(ApiError::Conflict(format!(
            "ID {id} still has a disk image from a deleted VM; pick another ID"
        )));
    }
    Ok(id)
}

#[derive(Debug, Deserialize)]
struct CrossNodeCloneRequest {
    target_node: String,
    source_node: String,
    name: String,
    id: Option<String>,
    ssh_port: Option<u16>,
    ssh_user: Option<String>,
    compression_enabled: Option<bool>,
    bandwidth_limit_mbps: Option<u32>,
    target_volume_group: Option<String>,
}

async fn clone_vm_cross_node(
    State(state): State<Arc<AppState>>,
    Path(vm_id): Path<String>,
    Json(req): Json<CrossNodeCloneRequest>,
) -> Result<Json<VmConfig>, ApiError> {
    use vm::clone::CloneOptions;
    use vm::cross_node_clone::{CrossNodeCloneConfig, CrossNodeCloneManager};

    // Get source VM configuration
    let source_vm = state
        .database
        .get_vm(&vm_id)
        .await
        .map_err(|_| ApiError::NotFound(format!("VM {} not found", vm_id)))?;

    // Create clone options
    let new_id = match req.id.clone().filter(|i| !i.trim().is_empty()) {
        Some(id) => chosen_vm_id(&state, &id).await?,
        None => next_vm_id(&state).await,
    };
    let clone_options = CloneOptions {
        name: req.name.clone(),
        id: Some(new_id),
        mode: vm::clone::CloneMode::Full, // Cross-node clones are always full clones
        start: false,
        mac_addresses: None, // Auto-generate on target
        description: Some(format!("Cross-node clone from {}", req.source_node)),
        network_config: None,
    };

    // Create cross-node clone config
    let cross_node_config = CrossNodeCloneConfig {
        source_node: req.source_node.clone(),
        target_node: req.target_node.clone(),
        source_vm_id: vm_id.clone(),
        clone_options,
        ssh_port: req.ssh_port,
        ssh_user: req.ssh_user,
        compression_enabled: req.compression_enabled.unwrap_or(true),
        bandwidth_limit_mbps: req.bandwidth_limit_mbps,
        target_volume_group: req.target_volume_group,
    };

    // Perform cross-node clone
    let manager =
        CrossNodeCloneManager::new(state.config.paths.vm_storage.to_string_lossy().to_string());
    let cloned_vm = manager
        .clone_cross_node(&source_vm, cross_node_config)
        .await
        .map_err(|e| match e {
            horcrux_common::Error::Validation(_) => ApiError::from(e),
            e => ApiError::Internal(format!("Cross-node clone failed: {}", e)),
        })?;

    // Save to database
    state
        .database
        .create_vm(&cloned_vm)
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to save cloned VM to database: {}", e)))?;

    info!(
        "VM {} cloned successfully from {} to {} as {}",
        vm_id, req.source_node, req.target_node, cloned_vm.id
    );

    Ok(Json(cloned_vm))
}

// Clone Job Progress API handlers
async fn list_clone_jobs(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<vm::clone_progress::CloneJob>>, ApiError> {
    let jobs = state.clone_job_manager.list_jobs().await;
    Ok(Json(jobs))
}

async fn get_clone_job(
    State(state): State<Arc<AppState>>,
    Path(job_id): Path<String>,
) -> Result<Json<vm::clone_progress::CloneJob>, ApiError> {
    let job = state
        .clone_job_manager
        .get_job(&job_id)
        .await
        .ok_or_else(|| ApiError::NotFound(format!("Clone job {} not found", job_id)))?;
    Ok(Json(job))
}

async fn cancel_clone_job(
    State(state): State<Arc<AppState>>,
    Path(job_id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    state
        .clone_job_manager
        .request_cancellation(&job_id)
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to cancel clone job: {}", e)))?;

    Ok(Json(serde_json::json!({
        "status": "cancellation_requested",
        "job_id": job_id,
        "message": "Clone job cancellation has been requested"
    })))
}

async fn delete_clone_job(
    State(state): State<Arc<AppState>>,
    Path(job_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    // Only allow deletion of completed or failed jobs
    let job = state
        .clone_job_manager
        .get_job(&job_id)
        .await
        .ok_or_else(|| ApiError::NotFound(format!("Clone job {} not found", job_id)))?;

    match job.state {
        vm::clone_progress::CloneJobState::Running => {
            return Err(ApiError::BadRequest(
                "Cannot delete running clone job. Cancel it first.".to_string(),
            ));
        }
        vm::clone_progress::CloneJobState::Queued => {
            return Err(ApiError::BadRequest(
                "Cannot delete queued clone job. Cancel it first.".to_string(),
            ));
        }
        _ => {}
    }

    state
        .clone_job_manager
        .delete_job(&job_id)
        .await
        .map_err(|e| ApiError::Internal(format!("Failed to delete clone job: {}", e)))?;

    Ok(StatusCode::NO_CONTENT)
}

// Replication API handlers
#[derive(Debug, Deserialize)]
struct CreateReplicationJobRequest {
    source_vm_id: String,
    source_snapshot: String,
    target_node: String,
    target_pool: String,
    schedule: String, // "hourly", "daily", "weekly", or "manual"
    #[serde(default)]
    bandwidth_limit_mbps: Option<u32>,
    #[serde(default = "default_retention_count")]
    retention_count: u32,
    #[serde(default = "default_enabled")]
    enabled: bool,
}

fn default_retention_count() -> u32 {
    7
}

fn default_enabled() -> bool {
    true
}

async fn list_replication_jobs(
    State(state): State<Arc<AppState>>,
) -> Json<Vec<vm::replication::ReplicationJob>> {
    let jobs = state.replication_manager.list_jobs().await;
    Json(jobs)
}

async fn create_replication_job(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateReplicationJobRequest>,
) -> Result<Json<vm::replication::ReplicationJob>, ApiError> {
    use vm::replication::{ReplicationJob, ReplicationSchedule};

    // Parse schedule
    let schedule = match req.schedule.as_str() {
        "hourly" => ReplicationSchedule::Hourly,
        "daily" => ReplicationSchedule::Daily { hour: 2 }, // Default to 2 AM
        "weekly" => ReplicationSchedule::Weekly { day: 0, hour: 2 }, // Default to Sunday 2 AM
        "manual" => ReplicationSchedule::Manual,
        _ => {
            return Err(ApiError::BadRequest(format!(
                "Invalid schedule: {}",
                req.schedule
            )))
        }
    };

    // Create replication job
    let job_id = uuid::Uuid::new_v4().to_string();
    let job_name = format!("Replication: {} -> {}", req.source_vm_id, req.target_node);

    let job = ReplicationJob {
        id: job_id,
        name: job_name,
        source_vm_id: req.source_vm_id,
        source_snapshot: req.source_snapshot,
        source_dataset: None, // resolved from the VM's disks below
        target_node: req.target_node,
        target_pool: req.target_pool,
        schedule,
        bandwidth_limit_mbps: req.bandwidth_limit_mbps,
        retention_count: req.retention_count,
        enabled: req.enabled,
        created_at: chrono::Utc::now().timestamp(),
        last_run: None,
        next_run: 0, // Will be set by create_job
        last_status: None,
        last_error: None,
    };

    // Validate source VM exists
    let source_vm = state
        .database
        .get_vm(&job.source_vm_id)
        .await
        .map_err(|_| ApiError::NotFound(format!("Source VM {} not found", job.source_vm_id)))?;

    // The ZFS dataset the VM's disks live on is what gets snapshotted and
    // sent (a node without ZFS keeps None: execute then says why).
    let mut job = job;
    for disk in &source_vm.disks {
        if let Some(ds) = vm::replication::zfs_dataset_of_path(&disk.path).await {
            job.source_dataset = Some(ds);
            break;
        }
    }

    let job = state.replication_manager.create_job(job).await?;
    info!("Created replication job: {}", job.id);
    Ok(Json(job))
}

async fn get_replication_job(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<vm::replication::ReplicationJob>, ApiError> {
    let job = state
        .replication_manager
        .get_job(&id)
        .await
        .ok_or_else(|| ApiError::NotFound(format!("Replication job {} not found", id)))?;
    Ok(Json(job))
}

async fn delete_replication_job(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.replication_manager.delete_job(&id).await?;
    info!("Deleted replication job: {}", id);
    Ok(StatusCode::NO_CONTENT)
}

async fn execute_replication_job(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    // Execute replication
    state.replication_manager.execute_replication(&id).await?;

    info!("Started replication job: {}", id);
    Ok(StatusCode::ACCEPTED)
}

async fn get_replication_status(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<vm::replication::ReplicationState>, ApiError> {
    let status = state
        .replication_manager
        .get_state(&id)
        .await
        .ok_or_else(|| ApiError::NotFound(format!("No active replication for job {}", id)))?;
    Ok(Json(status))
}

// Snapshot Quota handlers
#[derive(Debug, Deserialize)]
struct CreateSnapshotQuotaRequest {
    name: String,
    quota_type: String, // "per_vm", "per_pool", "global"
    target_id: String,
    max_size_bytes: u64,
    max_count: Option<u32>,
    warning_threshold_percent: Option<u8>,
    auto_cleanup_enabled: Option<bool>,
    cleanup_policy: Option<String>, // "oldest_first", "largest_first", "least_used_first", "manual"
}

async fn list_snapshot_quotas(
    State(state): State<Arc<AppState>>,
) -> Json<Vec<vm::snapshot_quota::SnapshotQuota>> {
    let quotas = state.snapshot_quota_manager.list_quotas().await;
    Json(quotas)
}

async fn create_snapshot_quota(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateSnapshotQuotaRequest>,
) -> Result<Json<vm::snapshot_quota::SnapshotQuota>, ApiError> {
    use vm::snapshot_quota::{CleanupPolicy, QuotaType};

    let quota_type = match req.quota_type.as_str() {
        "per_vm" => QuotaType::PerVm,
        "per_pool" => QuotaType::PerPool,
        "global" => QuotaType::Global,
        _ => {
            return Err(ApiError::BadRequest(format!(
                "Invalid quota type: {}",
                req.quota_type
            )))
        }
    };

    let cleanup_policy = match req.cleanup_policy.as_deref().unwrap_or("oldest_first") {
        "oldest_first" => CleanupPolicy::OldestFirst,
        "largest_first" => CleanupPolicy::LargestFirst,
        "least_used_first" => CleanupPolicy::LeastUsedFirst,
        "manual" => CleanupPolicy::Manual,
        other => {
            return Err(ApiError::BadRequest(format!(
                "Invalid cleanup policy: {}",
                other
            )))
        }
    };

    let quota = state
        .snapshot_quota_manager
        .create_quota(
            req.name,
            quota_type,
            req.target_id,
            req.max_size_bytes,
            req.max_count,
            req.warning_threshold_percent.unwrap_or(80),
            req.auto_cleanup_enabled.unwrap_or(false),
            cleanup_policy,
        )
        .await?;

    info!("Created snapshot quota: {} ({})", quota.id, quota.name);
    Ok(Json(quota))
}

async fn get_snapshot_quota(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<vm::snapshot_quota::SnapshotQuota>, ApiError> {
    let quota = state
        .snapshot_quota_manager
        .get_quota(&id)
        .await
        .ok_or_else(|| ApiError::NotFound(format!("Quota not found: {}", id)))?;
    Ok(Json(quota))
}

#[derive(Debug, Deserialize)]
struct UpdateSnapshotQuotaRequest {
    max_size_bytes: Option<u64>,
    max_count: Option<Option<u32>>,
    warning_threshold_percent: Option<u8>,
    auto_cleanup_enabled: Option<bool>,
    cleanup_policy: Option<String>,
}

async fn update_snapshot_quota(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<UpdateSnapshotQuotaRequest>,
) -> Result<Json<vm::snapshot_quota::SnapshotQuota>, ApiError> {
    use vm::snapshot_quota::CleanupPolicy;

    let cleanup_policy = if let Some(policy_str) = req.cleanup_policy {
        Some(match policy_str.as_str() {
            "oldest_first" => CleanupPolicy::OldestFirst,
            "largest_first" => CleanupPolicy::LargestFirst,
            "least_used_first" => CleanupPolicy::LeastUsedFirst,
            "manual" => CleanupPolicy::Manual,
            other => {
                return Err(ApiError::BadRequest(format!(
                    "Invalid cleanup policy: {}",
                    other
                )))
            }
        })
    } else {
        None
    };

    let quota = state
        .snapshot_quota_manager
        .update_quota(
            &id,
            req.max_size_bytes,
            req.max_count,
            req.warning_threshold_percent,
            req.auto_cleanup_enabled,
            cleanup_policy,
        )
        .await?;

    info!("Updated snapshot quota: {}", id);
    Ok(Json(quota))
}

async fn delete_snapshot_quota(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.snapshot_quota_manager.delete_quota(&id).await?;
    info!("Deleted snapshot quota: {}", id);
    Ok(StatusCode::NO_CONTENT)
}

async fn get_snapshot_quota_usage(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<vm::snapshot_quota::QuotaUsage>, ApiError> {
    {
        let snapshot_manager = state.snapshot_manager.read().await;
        refresh_quota_usage(&state, &snapshot_manager).await;
    }
    let usage = state.snapshot_quota_manager.get_usage(&id).await?;
    Ok(Json(usage))
}

async fn get_snapshot_quota_summary(
    State(state): State<Arc<AppState>>,
) -> Json<vm::snapshot_quota::QuotaSummary> {
    {
        let snapshot_manager = state.snapshot_manager.read().await;
        refresh_quota_usage(&state, &snapshot_manager).await;
    }
    let summary = state.snapshot_quota_manager.get_quota_summary().await;
    Json(summary)
}

#[derive(Debug, Deserialize)]
struct EnforceQuotaRequest {
    snapshot_ids: Vec<String>,
}

async fn enforce_snapshot_quota(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<EnforceQuotaRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let freed_bytes = state
        .snapshot_quota_manager
        .enforce_quota(&id, req.snapshot_ids)
        .await?;

    info!("Enforced quota {}: freed {} bytes", id, freed_bytes);
    Ok(Json(serde_json::json!({
        "quota_id": id,
        "freed_bytes": freed_bytes
    })))
}

// Audit log handlers
#[derive(Debug, Deserialize)]
struct QueryAuditEventsParams {
    event_type: Option<String>,
    user: Option<String>,
    severity: Option<String>,
    start_time: Option<i64>,
    end_time: Option<i64>,
    limit: Option<usize>,
}

async fn query_audit_events(
    State(state): State<Arc<AppState>>,
    Query(params): Query<QueryAuditEventsParams>,
) -> Result<Json<Vec<audit::AuditEvent>>, ApiError> {
    let event_type = params.event_type.and_then(|s| match s.as_str() {
        "Login" => Some(audit::AuditEventType::Login),
        "Logout" => Some(audit::AuditEventType::Logout),
        "LoginFailed" => Some(audit::AuditEventType::LoginFailed),
        "PermissionGranted" => Some(audit::AuditEventType::PermissionGranted),
        "PermissionDenied" => Some(audit::AuditEventType::PermissionDenied),
        "VmCreated" => Some(audit::AuditEventType::VmCreated),
        "VmDeleted" => Some(audit::AuditEventType::VmDeleted),
        "VmStarted" => Some(audit::AuditEventType::VmStarted),
        "VmStopped" => Some(audit::AuditEventType::VmStopped),
        _ => None,
    });

    let severity = params.severity.and_then(|s| match s.as_str() {
        "Info" => Some(audit::AuditSeverity::Info),
        "Warning" => Some(audit::AuditSeverity::Warning),
        "Error" => Some(audit::AuditSeverity::Error),
        "Critical" => Some(audit::AuditSeverity::Critical),
        _ => None,
    });

    let start_time = params
        .start_time
        .and_then(|ts| chrono::DateTime::from_timestamp(ts, 0));

    let end_time = params
        .end_time
        .and_then(|ts| chrono::DateTime::from_timestamp(ts, 0));

    let events = state
        .audit_logger
        .query(
            event_type,
            params.user,
            severity,
            start_time,
            end_time,
            params.limit,
        )
        .await;

    Ok(Json(events))
}

async fn get_audit_stats(
    State(state): State<Arc<AppState>>,
) -> Result<Json<std::collections::HashMap<String, usize>>, ApiError> {
    let stats = state.audit_logger.get_event_counts().await;
    Ok(Json(stats))
}

async fn get_security_events(
    State(state): State<Arc<AppState>>,
    Query(params): Query<LimitParam>,
) -> Result<Json<Vec<audit::AuditEvent>>, ApiError> {
    let limit = params.limit.unwrap_or(100);
    let events = state.audit_logger.get_security_events(limit).await;
    Ok(Json(events))
}

#[derive(Debug, Deserialize)]
struct FailedLoginsQuery {
    user: Option<String>,
    limit: Option<usize>,
}

async fn get_failed_logins(
    State(state): State<Arc<AppState>>,
    Query(params): Query<FailedLoginsQuery>,
) -> Result<Json<Vec<audit::AuditEvent>>, ApiError> {
    let limit = params.limit.unwrap_or(100);
    let events = state
        .audit_logger
        .get_failed_logins(params.user, limit)
        .await;
    Ok(Json(events))
}

#[derive(Debug, Deserialize)]
struct BruteForceQuery {
    threshold: Option<usize>,
    window_minutes: Option<i64>,
}

async fn detect_brute_force_attempts(
    State(state): State<Arc<AppState>>,
    Query(params): Query<BruteForceQuery>,
) -> Result<Json<Vec<String>>, ApiError> {
    let threshold = params.threshold.unwrap_or(5);
    let window_minutes = params.window_minutes.unwrap_or(10);
    let suspects = state
        .audit_logger
        .detect_brute_force(threshold, window_minutes)
        .await;
    Ok(Json(suspects))
}

#[derive(Debug, Deserialize)]
struct LimitParam {
    limit: Option<usize>,
}

// Container lifecycle handlers
async fn list_containers(
    State(state): State<Arc<AppState>>,
) -> Json<Vec<horcrux_common::ContainerConfig>> {
    let containers = state.container_manager.list_containers().await;
    Json(containers)
}

async fn create_container(
    State(state): State<Arc<AppState>>,
    Json(config): Json<horcrux_common::ContainerConfig>,
) -> Result<Json<horcrux_common::ContainerConfig>, ApiError> {
    // Run on its own task: if the client disconnects/times out mid-request,
    // dropping this handler must not abandon a create that the runtime has
    // already performed (that left containers in docker that horcrux never
    // registered - untracked orphans).
    let manager = state.container_manager.clone();
    let container = tokio::spawn(async move { manager.create_container(config).await })
        .await
        .map_err(|e| ApiError::Internal(format!("container create task failed: {e}")))??;

    // Broadcast container created event
    state
        .ws_state
        .broadcast(websocket::WsEvent::ContainerStatusChanged {
            container_id: container.id.clone(),
            old_status: "none".to_string(),
            new_status: container.status.to_string(),
            timestamp: chrono::Utc::now().to_rfc3339(),
        });

    info!("Container {} created successfully", container.id);
    Ok(Json(container))
}

async fn get_container(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<horcrux_common::ContainerConfig>, ApiError> {
    let container = state.container_manager.get_container(&id).await?;
    Ok(Json(container))
}

async fn delete_container(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    api::protection::ensure_ct_unprotected(&state, &id).await?;
    // Own task for the same reason as create_container.
    let manager = state.container_manager.clone();
    let del_id = id.clone();
    tokio::spawn(async move { manager.delete_container(&del_id).await })
        .await
        .map_err(|e| ApiError::Internal(format!("container delete task failed: {e}")))??;
    api::protection::forget(&state, &api::protection::ct_key(&id)).await;
    // Its firewall goes with it (a new container with the same id must
    // not inherit the rules).
    if let Err(e) = state
        .firewall_manager
        .remove_guest_rules(FirewallScope::Container(id.clone()))
        .await
    {
        tracing::warn!("container {id} deleted, but its firewall rules stayed: {e}");
    }

    // Broadcast container deleted event
    state
        .ws_state
        .broadcast(websocket::WsEvent::ContainerDeleted {
            container_id: id.clone(),
            timestamp: chrono::Utc::now().to_rfc3339(),
        });

    info!("Container {} deleted successfully", id);
    Ok(StatusCode::NO_CONTENT)
}

async fn start_container(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<horcrux_common::ContainerConfig>, ApiError> {
    let old_status = state.container_manager.get_container(&id).await?.status;
    let container =
        if api::guest_state::engine::has_saved(&state, api::guest_state::GuestKind::Container, &id)
        {
            api::guest_state::engine::resume_guest(
                &state,
                api::guest_state::GuestKind::Container,
                &id,
            )
            .await?;
            state.container_manager.get_container(&id).await?
        } else {
            // Own task for the same reason as stop_container.
            let manager = state.container_manager.clone();
            let start_id = id.clone();
            tokio::spawn(async move { manager.start_container(&start_id).await })
                .await
                .map_err(|e| ApiError::Internal(format!("container start task failed: {e}")))??
        };

    // Broadcast status change event
    state
        .ws_state
        .broadcast(websocket::WsEvent::ContainerStatusChanged {
            container_id: id.clone(),
            old_status: old_status.to_string(),
            new_status: "running".to_string(),
            timestamp: chrono::Utc::now().to_rfc3339(),
        });

    info!("Container {} started successfully", id);
    Ok(Json(container))
}

async fn stop_container(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<horcrux_common::ContainerConfig>, ApiError> {
    let old_status = state.container_manager.get_container(&id).await?.status;
    // Own task, like create/delete: a stop takes as long as the container's
    // grace period, and the browser aborts the request when the container's
    // veth disappears (net::ERR_NETWORK_CHANGED). Dropping this handler then
    // would leave the stored status stale after the runtime has stopped it.
    let manager = state.container_manager.clone();
    let stop_id = id.clone();
    let container = tokio::spawn(async move { manager.stop_container(&stop_id).await })
        .await
        .map_err(|e| ApiError::Internal(format!("container stop task failed: {e}")))??;

    // Broadcast status change event
    state
        .ws_state
        .broadcast(websocket::WsEvent::ContainerStatusChanged {
            container_id: id.clone(),
            old_status: old_status.to_string(),
            new_status: "stopped".to_string(),
            timestamp: chrono::Utc::now().to_rfc3339(),
        });

    info!("Container {} stopped successfully", id);
    Ok(Json(container))
}

async fn pause_container(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<horcrux_common::ContainerConfig>, ApiError> {
    let old_status = state.container_manager.get_container(&id).await?.status;
    let container = state.container_manager.pause_container(&id).await?;

    // Broadcast status change event
    state
        .ws_state
        .broadcast(websocket::WsEvent::ContainerStatusChanged {
            container_id: id.clone(),
            old_status: old_status.to_string(),
            new_status: "paused".to_string(),
            timestamp: chrono::Utc::now().to_rfc3339(),
        });

    info!("Container {} paused successfully", id);
    Ok(Json(container))
}

async fn resume_container(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<horcrux_common::ContainerConfig>, ApiError> {
    let old_status = state.container_manager.get_container(&id).await?.status;
    let container = state.container_manager.resume_container(&id).await?;

    // Broadcast status change event
    state
        .ws_state
        .broadcast(websocket::WsEvent::ContainerStatusChanged {
            container_id: id.clone(),
            old_status: old_status.to_string(),
            new_status: "running".to_string(),
            timestamp: chrono::Utc::now().to_rfc3339(),
        });

    info!("Container {} resumed successfully", id);
    Ok(Json(container))
}

#[derive(serde::Serialize)]
struct ContainerStatusResponse {
    status: String,
}

async fn get_container_status(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<ContainerStatusResponse>, ApiError> {
    let status = state.container_manager.get_container_status(&id).await?;
    Ok(Json(ContainerStatusResponse {
        status: status.to_string(),
    }))
}

#[derive(serde::Deserialize)]
struct ExecCommandRequest {
    command: Vec<String>,
}

#[derive(serde::Serialize)]
struct ExecCommandResponse {
    output: String,
}

async fn exec_container_command(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<ExecCommandRequest>,
) -> Result<Json<ExecCommandResponse>, ApiError> {
    valid_guest_ref(&id)?;
    let output = state
        .container_manager
        .exec_command(&id, req.command)
        .await?;
    Ok(Json(ExecCommandResponse { output }))
}

#[derive(serde::Deserialize)]
struct CloneContainerRequest {
    target_id: String,
    target_name: String,
    #[serde(default)]
    snapshot: bool,
}

async fn clone_container(
    State(state): State<Arc<AppState>>,
    Path(source_id): Path<String>,
    Json(req): Json<CloneContainerRequest>,
) -> Result<Json<horcrux_common::ContainerConfig>, ApiError> {
    let cloned_container = state
        .container_manager
        .clone_container(&source_id, &req.target_id, &req.target_name, req.snapshot)
        .await?;

    // Broadcast container created event
    state
        .ws_state
        .broadcast(websocket::WsEvent::ContainerStatusChanged {
            container_id: cloned_container.id.clone(),
            old_status: "none".to_string(),
            new_status: cloned_container.status.to_string(),
            timestamp: chrono::Utc::now().to_rfc3339(),
        });

    info!(
        "Container {} cloned to {} successfully",
        source_id, req.target_id
    );
    Ok(Json(cloned_container))
}

// Cloud-init API handlers

async fn generate_cloudinit(
    State(state): State<Arc<AppState>>,
    user: Option<axum::Extension<crate::middleware::auth::AuthUser>>,
    Path(vm_id): Path<String>,
    Json(config): Json<CloudInitConfig>,
) -> Result<Json<CloudInitResponse>, ApiError> {
    // The seed is attached to the VM (as a CD-ROM at its next start), so
    // the VM must exist. `secret:<name>` references are resolved only while
    // the seed is built; the seed lives 0600 next to the VM's disk and goes
    // after the first boot (api::security::guest_secrets).
    state.vm_manager.get_vm(&vm_id).await?;
    let who = user
        .map(|axum::Extension(u)| u.username)
        .unwrap_or_else(|| "system".into());
    let vault = api::security::guest_secrets::Vault::open(&state).await?;
    let attached = api::security::guest_secrets::build_seed(
        &state,
        &vault,
        &who,
        &vm_id,
        &config,
        "cloud-init request",
    )
    .await?;
    api::security::guest_secrets::watch_seed(&state, &vm_id).await;
    let attached = attached.map(|p| p.to_string_lossy().to_string());
    Ok(Json(CloudInitResponse {
        vm_id,
        iso_path: attached.clone().unwrap_or_default(),
        attached_as: attached,
    }))
}

async fn delete_cloudinit(
    State(state): State<Arc<AppState>>,
    Path(vm_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.cloudinit_manager.delete_iso(&vm_id).await?;
    if let Ok(vm) = state.vm_manager.get_vm(&vm_id).await {
        if let Some(d) = vm.disks.first() {
            let _ = tokio::fs::remove_file(vm::qemu::cloudinit_seed(&vm::rbd::anchor_of(
                &d.path, &vm_id,
            )))
            .await;
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(serde::Serialize)]
struct CloudInitResponse {
    vm_id: String,
    iso_path: String,
    /// The seed ISO the VM boots with (next start), if the VM has a disk.
    attached_as: Option<String>,
}

// Template API handlers

async fn list_templates(State(state): State<Arc<AppState>>) -> Json<Vec<Template>> {
    let templates = state.template_manager.list_templates().await;
    Json(templates)
}

async fn get_template(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<Template>, ApiError> {
    let template = state.template_manager.get_template(&id).await?;
    Ok(Json(template))
}

#[derive(serde::Deserialize)]
struct CreateTemplateRequest {
    vm_id: String,
    name: String,
    description: Option<String>,
    /// Optional: must be one of the VM's own disks. Defaults to its first
    /// disk. (Accepting any path let a client copy arbitrary host files
    /// into a template.)
    #[serde(default)]
    disk_path: Option<String>,
    #[serde(default = "default_template_storage")]
    storage_type: StorageType,
    #[serde(default)]
    memory: Option<u64>,
    #[serde(default)]
    cpus: Option<u32>,
    #[serde(default = "default_template_os")]
    os_type: OsType,
}

fn default_template_storage() -> StorageType {
    StorageType::Directory
}

fn default_template_os() -> OsType {
    OsType::Linux
}

async fn create_template(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<CreateTemplateRequest>,
) -> Result<(StatusCode, Json<Template>), ApiError> {
    let vm = state.vm_manager.get_vm(&payload.vm_id).await?;
    // The template is a copy of the VM's disk: copied while the guest writes
    // to it, the image is torn (inconsistent filesystem, half-written
    // blocks). Like Proxmox, only a stopped VM becomes a template.
    if matches!(
        vm.status,
        horcrux_common::VmStatus::Running | horcrux_common::VmStatus::Paused
    ) {
        return Err(ApiError::Conflict(format!(
            "VM {} is {}: shut it down first, a template is made from a stopped VM's disk",
            vm.name, vm.status
        )));
    }
    let vm_disks: Vec<String> = vm.disks.iter().map(|d| d.path.clone()).collect();
    let disk_path = match payload.disk_path {
        Some(p) if vm_disks.contains(&p) => p,
        Some(p) => {
            return Err(ApiError::ValidationError(format!(
                "{} is not a disk of VM {}",
                p, payload.vm_id
            )))
        }
        None => vm_disks.first().cloned().ok_or_else(|| {
            ApiError::ValidationError(format!("VM {} has no disk", payload.vm_id))
        })?,
    };
    let template = state
        .template_manager
        .create_template(
            &payload.vm_id,
            payload.name,
            payload.description,
            std::path::PathBuf::from(disk_path),
            payload.storage_type,
            payload.memory.unwrap_or(vm.memory),
            payload.cpus.unwrap_or(vm.cpus),
            payload.os_type,
        )
        .await?;
    // Deployed VMs get the source VM's chipset/firmware/CPU/NIC layout
    // and the disk's bus, or a UEFI/Q35/VirtIO guest wouldn't boot.
    let bus = vm
        .disks
        .iter()
        .find(|d| d.path == template.disk_path.to_string_lossy())
        .map(|d| d.disk_type.clone())
        .unwrap_or_else(|| "default".to_string());
    let template = state
        .template_manager
        .set_hardware(&template.id, vm.hardware.clone(), bus)
        .await?;
    Ok((StatusCode::CREATED, Json(template)))
}

async fn delete_template(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    // A template's disk is the base image of the VMs linked-cloned from
    // it: deleting it would leave them unbootable.
    if let Ok(t) = state.template_manager.get_template(&id).await {
        let dependents = state.vm_manager.vms_backed_by(&t.disk_path).await;
        if !dependents.is_empty() {
            return Err(ApiError::Conflict(format!(
                "Template {id} can't be deleted: its disk is the base image of the linked \
                 clone(s) {}. Delete those VMs first.",
                dependents.join(", ")
            )));
        }
    }
    state.template_manager.delete_template(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn clone_template(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(request): Json<CloneRequest>,
) -> Result<Json<CloneResponse>, ApiError> {
    // The new VM's ID names its disk (`<vm storage>/<id>.qcow2`): same rule
    // as Create VM / Clone VM (422), checked before anything is written.
    crate::validation::validate_vm_id(&request.new_vm_id)?;
    let template = state.template_manager.get_template(&id).await?;
    if state.vm_manager.get_vm(&request.new_vm_id).await.is_ok() {
        return Err(ApiError::Conflict(format!(
            "VM {} already exists",
            request.new_vm_id
        )));
    }
    let new_vm_name = request.new_vm_name.clone();
    let new_vm_id = state.template_manager.clone_template(&id, request).await?;

    // Register the clone as a real VM (it used to only write a disk file,
    // so the "deployed" VM never appeared anywhere and couldn't be started).
    let disk = state.template_manager.clone_disk_path(&new_vm_id);
    // The VM's disk is as big as the template image (GB, rounded up).
    let (_, virtual_bytes) = crate::template::disk_image_sizes(&disk).await;
    let size_gb = virtual_bytes.div_ceil(1024 * 1024 * 1024);
    state
        .vm_manager
        .import_vm(VmConfig {
            id: new_vm_id.clone(),
            name: new_vm_name,
            hypervisor: horcrux_common::VmHypervisor::Qemu,
            memory: template.memory,
            cpus: template.cpus,
            disk_size: size_gb,
            status: horcrux_common::VmStatus::Stopped,
            architecture: Default::default(),
            disks: vec![horcrux_common::VmDisk {
                path: disk.to_string_lossy().to_string(),
                size_gb,
                // Templates made before buses were recorded came from VMs
                // whose disk was on QEMU's default bus.
                disk_type: template
                    .disk_bus
                    .clone()
                    .unwrap_or_else(|| "default".to_string()),
                ..Default::default()
            }],
            display: Default::default(),
            hardware: template.hardware.for_clone(),
        })
        .await?;
    Ok(Json(CloneResponse { new_vm_id }))
}

#[derive(serde::Serialize)]
struct CloneResponse {
    new_vm_id: String,
}

// Firewall API handlers

async fn list_firewall_rules(State(state): State<Arc<AppState>>) -> Json<Vec<FirewallRule>> {
    let rules = state
        .firewall_manager
        .list_rules(FirewallScope::Datacenter)
        .await;
    Json(rules)
}

async fn add_firewall_rule(
    State(state): State<Arc<AppState>>,
    Json(rule): Json<FirewallRule>,
) -> Result<StatusCode, ApiError> {
    state
        .firewall_manager
        .add_rule(FirewallScope::Datacenter, rule)
        .await?;
    Ok(StatusCode::CREATED)
}

async fn delete_firewall_rule(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state
        .firewall_manager
        .delete_rule(FirewallScope::Datacenter, &id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_security_groups(State(state): State<Arc<AppState>>) -> Json<Vec<SecurityGroup>> {
    let groups = state.firewall_manager.list_security_groups().await;
    Json(groups)
}

async fn get_security_group(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
) -> Result<Json<SecurityGroup>, ApiError> {
    let group = state.firewall_manager.get_security_group(&name).await?;
    Ok(Json(group))
}

async fn apply_firewall_rules(
    State(state): State<Arc<AppState>>,
    Path(scope): Path<String>,
) -> Result<StatusCode, ApiError> {
    // Parse scope from path (e.g., "datacenter", "node-node1", "vm-100")
    let firewall_scope = parse_firewall_scope(&scope)?;
    state.firewall_manager.apply_rules(firewall_scope).await?;
    Ok(StatusCode::OK)
}

fn parse_firewall_scope(scope: &str) -> Result<FirewallScope, ApiError> {
    if scope == "datacenter" {
        Ok(FirewallScope::Datacenter)
    } else if let Some(node_name) = scope.strip_prefix("node-") {
        Ok(FirewallScope::Node(node_name.to_string()))
    } else if let Some(vm_id) = scope.strip_prefix("vm-") {
        Ok(FirewallScope::Vm(vm_id.to_string()))
    } else if let Some(container_id) = scope.strip_prefix("container-") {
        Ok(FirewallScope::Container(container_id.to_string()))
    } else {
        Err(ApiError::Internal(format!(
            "Invalid firewall scope: {}",
            scope
        )))
    }
}

// Monitoring API handlers

async fn get_node_stats(State(state): State<Arc<AppState>>) -> Json<Option<NodeMetrics>> {
    let metrics = state.monitoring_manager.get_node_metrics().await;
    Json(metrics)
}

async fn get_all_vm_stats(State(state): State<Arc<AppState>>) -> Json<Vec<ResourceMetrics>> {
    let metrics = state.monitoring_manager.list_vm_metrics().await;
    Json(metrics)
}

async fn get_vm_stats(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Json<Option<ResourceMetrics>> {
    let metrics = state.monitoring_manager.get_vm_metrics(&id).await;
    Json(metrics)
}

async fn get_all_container_stats(State(state): State<Arc<AppState>>) -> Json<Vec<ResourceMetrics>> {
    let metrics = state.monitoring_manager.list_container_metrics().await;
    Json(metrics)
}

async fn get_container_stats(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Json<Option<ResourceMetrics>> {
    let metrics = state.monitoring_manager.get_container_metrics(&id).await;
    Json(metrics)
}

async fn get_all_storage_stats(State(state): State<Arc<AppState>>) -> Json<Vec<StorageMetrics>> {
    let metrics = state.monitoring_manager.list_storage_metrics().await;
    Json(metrics)
}

async fn get_storage_stats(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
) -> Json<Option<StorageMetrics>> {
    let metrics = state.monitoring_manager.get_storage_metrics(&name).await;
    Json(metrics)
}

async fn get_metric_history(
    State(state): State<Arc<AppState>>,
    Path(metric): Path<String>,
    axum::extract::Query(params): axum::extract::Query<HistoryParams>,
) -> Json<Vec<monitoring::TimeSeriesPoint>> {
    // from/to are unix seconds, like the timestamps in the answer.
    let from = params.from.unwrap_or(0);
    let to = params.to.unwrap_or(chrono::Utc::now().timestamp());

    let history = state
        .monitoring_manager
        .get_history_ex(&metric, from, to, params.step, history_agg(&params.agg))
        .await;
    Json(history)
}

fn history_agg(agg: &Option<String>) -> Option<monitoring::history_store::Agg> {
    agg.as_deref()
        .and_then(monitoring::history_store::Agg::parse)
}

/// `GET /api/monitoring/history`: known series with first/last timestamp and
/// the retention in days.
async fn get_history_index(
    State(state): State<Arc<AppState>>,
) -> Json<monitoring::history_api::HistoryIndex> {
    Json(state.monitoring_manager.history_index().await)
}

/// `GET /api/monitoring/history-multi?keys=a,b&from&to&step&agg`:
/// `{key: [[ts, value], ...]}`.
async fn get_history_multi(
    State(state): State<Arc<AppState>>,
    axum::extract::Query(params): axum::extract::Query<HistoryParams>,
) -> Json<std::collections::BTreeMap<String, Vec<(i64, f64)>>> {
    let keys: Vec<String> = params
        .keys
        .as_deref()
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .take(64)
        .map(str::to_string)
        .collect();
    let now = chrono::Utc::now().timestamp();
    // Without a range: the last 24 hours.
    let from = params.from.unwrap_or(now - 86_400);
    let to = params.to.unwrap_or(now);
    let step = params
        .step
        .or_else(|| Some(monitoring::history_store::auto_step(to - from, 720)));
    let multi = state
        .monitoring_manager
        .get_history_multi(&keys, from, to, step, history_agg(&params.agg))
        .await;
    Json(
        multi
            .into_iter()
            .map(|(k, v)| (k, v.into_iter().map(|p| (p.timestamp, p.value)).collect()))
            .collect(),
    )
}

#[derive(serde::Deserialize)]
struct HistoryParams {
    from: Option<i64>,
    to: Option<i64>,
    /// Bin size in seconds (default: automatic).
    step: Option<i64>,
    /// `avg` (default) or `max` per bin.
    agg: Option<String>,
    /// history-multi only: comma separated series keys.
    keys: Option<String>,
}

// Console API handlers

async fn console_for(
    state: &AppState,
    vm_id: &str,
    kind: ConsoleType,
) -> Result<ConsoleInfo, ApiError> {
    let vm = state.vm_manager.get_vm(vm_id).await?;
    Ok(state.console_manager.create_console(&vm, kind).await?)
}

async fn create_vnc_console(
    State(state): State<Arc<AppState>>,
    Path(vm_id): Path<String>,
) -> Result<Json<ConsoleInfo>, ApiError> {
    Ok(Json(console_for(&state, &vm_id, ConsoleType::Vnc).await?))
}

async fn get_vnc_websocket(
    State(state): State<Arc<AppState>>,
    Path(vm_id): Path<String>,
) -> Result<Json<String>, ApiError> {
    let info = console_for(&state, &vm_id, ConsoleType::Vnc).await?;
    Ok(Json(info.ws_path))
}

async fn verify_console_ticket(
    State(state): State<Arc<AppState>>,
    Path(ticket_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.console_manager.verify_ticket(&ticket_id).await?;
    Ok(StatusCode::OK)
}

async fn get_novnc_page(
    State(state): State<Arc<AppState>>,
    Path(vm_id): Path<String>,
) -> Result<axum::response::Response, ApiError> {
    use axum::response::IntoResponse;
    // This route is loaded in an iframe: a VM that stopped (or has no console
    // state yet) gets a small friendly page, not the API's JSON error.
    let info = match console_for(&state, &vm_id, ConsoleType::Vnc).await {
        Ok(info) => info,
        Err(
            ApiError::ValidationError(m)
            | ApiError::Conflict(m)
            | ApiError::NotFound(m)
            | ApiError::BadRequest(m)
            | ApiError::ServiceUnavailable(m),
        ) => {
            let page = console::novnc::console_unavailable_html(&m);
            return Ok((StatusCode::CONFLICT, axum::response::Html(page)).into_response());
        }
        Err(ApiError::Internal(_)) => {
            let page = console::novnc::console_unavailable_html("");
            return Ok((StatusCode::CONFLICT, axum::response::Html(page)).into_response());
        }
        // 401/403/424 keep their normal API answers.
        Err(e) => return Err(e),
    };
    // Path-only WebSocket URL; the noVNC page resolves it against its own
    // origin (ws/wss + host:port). A hardcoded `ws://localhost:8006` broke the
    // console for every browser not running on the API host itself.
    let vm = state.vm_manager.get_vm(&vm_id).await?;
    let paste = console::novnc::PasteSettings::new(
        &console::hxc_settings::get(),
        vm.display.keyboard_layout.as_deref(),
    );
    let html = console::novnc::get_novnc_html(
        &info.ticket,
        &info.ws_path,
        info.password.as_deref(),
        &paste,
    );
    Ok(axum::response::Html(html).into_response())
}

#[derive(serde::Deserialize)]
struct PasteAuditBody {
    chars: u32,
    #[serde(default)]
    mode: String,
}

/// The web console reports that it pasted text into a VM. Only the number of
/// characters and the mode are recorded: the text may be a password.
async fn console_paste_audit(
    State(state): State<Arc<AppState>>,
    Path(vm_id): Path<String>,
    auth_user: Option<axum::Extension<middleware::auth::AuthUser>>,
    Json(body): Json<PasteAuditBody>,
) -> StatusCode {
    let mode = match body.mode.as_str() {
        m @ ("type" | "clipboard" | "both") => m,
        _ => "type",
    };
    state
        .audit_logger
        .log(crate::audit::AuditEvent {
            timestamp: chrono::Utc::now(),
            event_type: crate::audit::AuditEventType::ConsolePaste,
            severity: crate::audit::AuditSeverity::Info,
            user: auth_user.map(|u| u.username.clone()),
            source_ip: None,
            resource: Some(vm_id),
            action: format!("paste {} chars", body.chars),
            result: crate::audit::AuditResult::Success,
            details: Some(format!("mode={mode}")),
            session_id: None,
        })
        .await;
    StatusCode::NO_CONTENT
}

async fn vnc_websocket_handler(
    Path(ticket_id): Path<String>,
    State(state): State<Arc<AppState>>,
    req: axum::extract::Request,
) -> axum::response::Response {
    console::novnc::handle_vnc_websocket(req, Path(ticket_id), State(state.console_manager.clone()))
        .await
}

async fn create_serial_console(
    State(state): State<Arc<AppState>>,
    Path(vm_id): Path<String>,
) -> Result<Json<ConsoleInfo>, ApiError> {
    Ok(Json(
        console_for(&state, &vm_id, ConsoleType::Serial).await?,
    ))
}

async fn serial_websocket_handler(
    Path(ticket_id): Path<String>,
    State(state): State<Arc<AppState>>,
    req: axum::extract::Request,
) -> axum::response::Response {
    console::serial_ws::handle_serial_websocket(
        req,
        Path(ticket_id),
        State(state.console_manager.clone()),
    )
    .await
}

#[cfg(any(
    feature = "docker",
    feature = "podman",
    feature = "lxc",
    feature = "lxd",
    feature = "incus"
))]
async fn container_logs_websocket_handler(
    ws: axum::extract::ws::WebSocketUpgrade,
    Path(ticket_id): Path<String>,
    State(state): State<Arc<AppState>>,
) -> axum::response::Response {
    container::ws_handlers::handle_logs_ws(
        ws,
        Path(ticket_id),
        State(state.container_ws_manager.clone()),
    )
    .await
}

#[cfg(any(
    feature = "docker",
    feature = "podman",
    feature = "lxc",
    feature = "lxd",
    feature = "incus"
))]
async fn container_exec_websocket_handler(
    ws: axum::extract::ws::WebSocketUpgrade,
    Path(ticket_id): Path<String>,
    State(state): State<Arc<AppState>>,
) -> axum::response::Response {
    container::ws_handlers::handle_exec_ws(
        ws,
        Path(ticket_id),
        State(state.container_ws_manager.clone()),
    )
    .await
}

#[cfg(any(
    feature = "docker",
    feature = "podman",
    feature = "lxc",
    feature = "lxd",
    feature = "incus"
))]
async fn container_console_websocket_handler(
    ws: axum::extract::ws::WebSocketUpgrade,
    Path(ticket_id): Path<String>,
    State(state): State<Arc<AppState>>,
) -> axum::response::Response {
    container::ws_handlers::handle_console_ws(
        ws,
        Path(ticket_id),
        State(state.container_ws_manager.clone()),
    )
    .await
}

#[cfg(any(
    feature = "docker",
    feature = "podman",
    feature = "lxc",
    feature = "lxd",
    feature = "incus"
))]
async fn container_events_websocket_handler(
    ws: axum::extract::ws::WebSocketUpgrade,
    Path(ticket_id): Path<String>,
    State(state): State<Arc<AppState>>,
) -> axum::response::Response {
    container::ws_handlers::handle_events_ws(
        ws,
        Path(ticket_id),
        State(state.container_ws_manager.clone()),
    )
    .await
}

#[cfg(any(
    feature = "docker",
    feature = "podman",
    feature = "lxc",
    feature = "lxd",
    feature = "incus"
))]
#[derive(serde::Deserialize)]
struct RuntimeQuery {
    #[serde(default)]
    runtime: Option<String>,
}

#[cfg(any(
    feature = "docker",
    feature = "podman",
    feature = "lxc",
    feature = "lxd",
    feature = "incus"
))]
fn parse_runtime(q: &Option<String>) -> horcrux_common::ContainerRuntime {
    match q.as_deref() {
        Some("podman") => horcrux_common::ContainerRuntime::Podman,
        Some("lxc") => horcrux_common::ContainerRuntime::Lxc,
        Some("lxd") => horcrux_common::ContainerRuntime::Lxd,
        Some("incus") => horcrux_common::ContainerRuntime::Incus,
        Some("docker") => horcrux_common::ContainerRuntime::Docker,
        // No runtime named: whichever of docker/podman this build has
        // (features::oci_runtime_gate already refused a disabled one).
        _ => features::default_oci_runtime(),
    }
}

#[cfg(any(feature = "docker", feature = "podman"))]
async fn list_images(
    State(state): State<Arc<AppState>>,
    axum::extract::Query(q): axum::extract::Query<RuntimeQuery>,
) -> Result<Json<Vec<container::image::ImageInfo>>, ApiError> {
    crate::api::unavailable::container_engine(match parse_runtime(&q.runtime) {
        horcrux_common::ContainerRuntime::Podman => "podman",
        _ => "docker",
    })?;
    let images = match parse_runtime(&q.runtime) {
        horcrux_common::ContainerRuntime::Podman => state.image_manager.podman.list_images().await,
        _ => state.image_manager.docker.list_images().await,
    }
    .map_err(ApiError::from)?;
    Ok(Json(images))
}

#[cfg(any(feature = "docker", feature = "podman"))]
#[derive(serde::Deserialize)]
struct PullImageRequest {
    name: String,
    #[serde(default = "default_tag")]
    tag: String,
    #[serde(default)]
    runtime: Option<String>,
}

#[cfg(any(feature = "docker", feature = "podman"))]
fn default_tag() -> String {
    "latest".to_string()
}

#[cfg(any(feature = "docker", feature = "podman"))]
#[derive(serde::Serialize)]
struct PullImageResponse {
    lines: Vec<container::image::PullProgress>,
}

#[cfg(any(feature = "docker", feature = "podman"))]
/// Synchronous pull (collects every progress line and returns once done).
/// For live streaming progress, the UI can instead use a logs-ticket-style
/// WebSocket in a future iteration; this endpoint already surfaces full
/// per-layer progress history to the caller, which covers the common case.
async fn pull_image(
    State(state): State<Arc<AppState>>,
    Json(req): Json<PullImageRequest>,
) -> Result<Json<PullImageResponse>, ApiError> {
    let mut lines = Vec::new();
    match parse_runtime(&req.runtime) {
        horcrux_common::ContainerRuntime::Podman => {
            state
                .image_manager
                .podman
                .pull_image(&req.name, &req.tag, |p| lines.push(p))
                .await
        }
        _ => {
            state
                .image_manager
                .docker
                .pull_image(&req.name, &req.tag, |p| lines.push(p))
                .await
        }
    }
    .map_err(ApiError::from)?;
    Ok(Json(PullImageResponse { lines }))
}

#[cfg(any(feature = "docker", feature = "podman"))]
async fn inspect_image(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    axum::extract::Query(q): axum::extract::Query<RuntimeQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let value = match parse_runtime(&q.runtime) {
        horcrux_common::ContainerRuntime::Podman => {
            state.image_manager.podman.inspect_image(&id).await
        }
        _ => state.image_manager.docker.inspect_image(&id).await,
    }
    .map_err(ApiError::from)?;
    Ok(Json(value))
}

#[cfg(any(feature = "docker", feature = "podman"))]
async fn remove_image(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    axum::extract::Query(q): axum::extract::Query<RuntimeQuery>,
) -> Result<StatusCode, ApiError> {
    match parse_runtime(&q.runtime) {
        horcrux_common::ContainerRuntime::Podman => {
            state.image_manager.podman.remove_image(&id, true).await
        }
        _ => state.image_manager.docker.remove_image(&id, true).await,
    }
    .map_err(ApiError::from)?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(any(feature = "docker", feature = "podman"))]
#[derive(serde::Deserialize)]
struct TagImageRequest {
    repo: String,
    tag: String,
    #[serde(default)]
    runtime: Option<String>,
}

#[cfg(any(feature = "docker", feature = "podman"))]
async fn tag_image(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<TagImageRequest>,
) -> Result<StatusCode, ApiError> {
    match parse_runtime(&req.runtime) {
        horcrux_common::ContainerRuntime::Podman => {
            state
                .image_manager
                .podman
                .tag_image(&id, &req.repo, &req.tag)
                .await
        }
        _ => {
            state
                .image_manager
                .docker
                .tag_image(&id, &req.repo, &req.tag)
                .await
        }
    }
    .map_err(ApiError::from)?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(any(feature = "docker", feature = "podman"))]
async fn list_volumes(
    State(state): State<Arc<AppState>>,
    axum::extract::Query(q): axum::extract::Query<RuntimeQuery>,
) -> Result<Json<Vec<container::volume::VolumeInfo>>, ApiError> {
    crate::api::unavailable::container_engine(match parse_runtime(&q.runtime) {
        horcrux_common::ContainerRuntime::Podman => "podman",
        _ => "docker",
    })?;
    let volumes = match parse_runtime(&q.runtime) {
        horcrux_common::ContainerRuntime::Podman => {
            state.volume_manager.podman.list_volumes().await
        }
        _ => state.volume_manager.docker.list_volumes().await,
    }
    .map_err(ApiError::from)?;
    Ok(Json(volumes))
}

#[cfg(any(feature = "docker", feature = "podman"))]
#[derive(serde::Deserialize)]
struct CreateContainerVolumeRequest {
    name: String,
    #[serde(default)]
    driver: Option<String>,
    #[serde(default)]
    runtime: Option<String>,
}

#[cfg(any(feature = "docker", feature = "podman"))]
async fn create_container_volume(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateContainerVolumeRequest>,
) -> Result<Json<container::volume::VolumeInfo>, ApiError> {
    let v = match parse_runtime(&req.runtime) {
        horcrux_common::ContainerRuntime::Podman => {
            state
                .volume_manager
                .podman
                .create_volume(&req.name, req.driver.as_deref())
                .await
        }
        _ => {
            state
                .volume_manager
                .docker
                .create_volume(&req.name, req.driver.as_deref())
                .await
        }
    }
    .map_err(ApiError::from)?;
    Ok(Json(v))
}

#[cfg(any(feature = "docker", feature = "podman"))]
async fn inspect_volume(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    axum::extract::Query(q): axum::extract::Query<RuntimeQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let value = match parse_runtime(&q.runtime) {
        horcrux_common::ContainerRuntime::Podman => {
            state.volume_manager.podman.inspect_volume(&name).await
        }
        _ => state.volume_manager.docker.inspect_volume(&name).await,
    }
    .map_err(ApiError::from)?;
    Ok(Json(value))
}

#[cfg(any(feature = "docker", feature = "podman"))]
async fn remove_volume(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    axum::extract::Query(q): axum::extract::Query<RuntimeQuery>,
) -> Result<StatusCode, ApiError> {
    match parse_runtime(&q.runtime) {
        horcrux_common::ContainerRuntime::Podman => {
            state.volume_manager.podman.remove_volume(&name, true).await
        }
        _ => state.volume_manager.docker.remove_volume(&name, true).await,
    }
    .map_err(ApiError::from)?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(any(feature = "docker", feature = "podman"))]
async fn list_container_networks(
    State(state): State<Arc<AppState>>,
    axum::extract::Query(q): axum::extract::Query<RuntimeQuery>,
) -> Result<Json<Vec<container::cnetwork::NetworkInfo>>, ApiError> {
    crate::api::unavailable::container_engine(match parse_runtime(&q.runtime) {
        horcrux_common::ContainerRuntime::Podman => "podman",
        _ => "docker",
    })?;
    let nets = match parse_runtime(&q.runtime) {
        horcrux_common::ContainerRuntime::Podman => {
            state.container_network_manager.podman.list_networks().await
        }
        _ => state.container_network_manager.docker.list_networks().await,
    }
    .map_err(ApiError::from)?;
    Ok(Json(nets))
}

#[cfg(any(feature = "docker", feature = "podman"))]
#[derive(serde::Deserialize)]
struct CreateContainerNetworkRequest {
    name: String,
    #[serde(default)]
    driver: Option<String>,
    #[serde(default)]
    runtime: Option<String>,
}

#[cfg(any(feature = "docker", feature = "podman"))]
async fn create_container_network(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateContainerNetworkRequest>,
) -> Result<Json<String>, ApiError> {
    let id = match parse_runtime(&req.runtime) {
        horcrux_common::ContainerRuntime::Podman => {
            state
                .container_network_manager
                .podman
                .create_network(&req.name, req.driver.as_deref())
                .await
        }
        _ => {
            state
                .container_network_manager
                .docker
                .create_network(&req.name, req.driver.as_deref())
                .await
        }
    }
    .map_err(ApiError::from)?;
    Ok(Json(id))
}

#[cfg(any(feature = "docker", feature = "podman"))]
async fn inspect_container_network(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    axum::extract::Query(q): axum::extract::Query<RuntimeQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let value = match parse_runtime(&q.runtime) {
        horcrux_common::ContainerRuntime::Podman => {
            state
                .container_network_manager
                .podman
                .inspect_network(&id)
                .await
        }
        _ => {
            state
                .container_network_manager
                .docker
                .inspect_network(&id)
                .await
        }
    }
    .map_err(ApiError::from)?;
    Ok(Json(value))
}

#[cfg(any(feature = "docker", feature = "podman"))]
async fn remove_container_network(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    axum::extract::Query(q): axum::extract::Query<RuntimeQuery>,
) -> Result<StatusCode, ApiError> {
    match parse_runtime(&q.runtime) {
        horcrux_common::ContainerRuntime::Podman => {
            state
                .container_network_manager
                .podman
                .remove_network(&id)
                .await
        }
        _ => {
            state
                .container_network_manager
                .docker
                .remove_network(&id)
                .await
        }
    }
    .map_err(ApiError::from)?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(any(feature = "docker", feature = "podman"))]
#[derive(serde::Deserialize)]
struct NetworkContainerRequest {
    container_id: String,
    #[serde(default)]
    runtime: Option<String>,
    #[serde(default)]
    force: bool,
}

#[cfg(any(feature = "docker", feature = "podman"))]
async fn connect_container_network(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<NetworkContainerRequest>,
) -> Result<StatusCode, ApiError> {
    match parse_runtime(&req.runtime) {
        horcrux_common::ContainerRuntime::Podman => {
            state
                .container_network_manager
                .podman
                .connect_container(&id, &req.container_id)
                .await
        }
        _ => {
            state
                .container_network_manager
                .docker
                .connect_container(&id, &req.container_id)
                .await
        }
    }
    .map_err(ApiError::from)?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(any(feature = "docker", feature = "podman"))]
async fn disconnect_container_network(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<NetworkContainerRequest>,
) -> Result<StatusCode, ApiError> {
    match parse_runtime(&req.runtime) {
        horcrux_common::ContainerRuntime::Podman => {
            state
                .container_network_manager
                .podman
                .disconnect_container(&id, &req.container_id, req.force)
                .await
        }
        _ => {
            state
                .container_network_manager
                .docker
                .disconnect_container(&id, &req.container_id, req.force)
                .await
        }
    }
    .map_err(ApiError::from)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Run a long, side-effecting operation (stack deploy/update/remove: image
/// pulls, networks, many containers) to completion even when the HTTP client
/// goes away. hyper drops a handler's future when its connection closes (a
/// browser aborts in-flight requests with `ERR_NETWORK_CHANGED` as soon as a
/// network interface changes - and a stack deploy creates a Docker bridge), which
/// left a half-built stack: a network and no containers, nothing recorded.
#[cfg(any(feature = "docker", feature = "podman"))]
async fn run_detached<T, E, F>(fut: F) -> Result<T, ApiError>
where
    T: Send + 'static,
    E: Into<ApiError> + Send + 'static,
    F: std::future::Future<Output = Result<T, E>> + Send + 'static,
{
    match tokio::spawn(fut).await {
        Ok(r) => r.map_err(Into::into),
        Err(e) => Err(ApiError::Internal(format!(
            "stack operation task failed: {e}"
        ))),
    }
}

#[cfg(all(test, any(feature = "docker", feature = "podman")))]
mod run_detached_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[tokio::test]
    async fn operation_finishes_after_the_request_future_is_dropped() {
        let done = Arc::new(AtomicBool::new(false));
        let d = done.clone();
        let req = run_detached(async move {
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            d.store(true, Ordering::SeqCst);
            Ok::<u32, ApiError>(1)
        });
        // the client disconnects: hyper drops the handler future mid-flight
        let _ = tokio::time::timeout(std::time::Duration::from_millis(20), req).await;
        assert!(!done.load(Ordering::SeqCst));
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        assert!(
            done.load(Ordering::SeqCst),
            "the deploy must run to completion"
        );
    }

    #[tokio::test]
    async fn result_and_error_pass_through() {
        assert_eq!(
            run_detached(async { Ok::<u32, ApiError>(7) })
                .await
                .unwrap(),
            7
        );
        let e = run_detached(async { Err::<u32, ApiError>(ApiError::Conflict("x".into())) })
            .await
            .unwrap_err();
        assert!(matches!(e, ApiError::Conflict(_)));
    }
}

#[cfg(any(feature = "docker", feature = "podman"))]
async fn list_stacks(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<container::stack::StackSummary>>, ApiError> {
    Ok(Json(state.stack_manager.list_stacks().await?))
}

#[cfg(any(feature = "docker", feature = "podman"))]
#[derive(serde::Deserialize)]
struct DeployStackRequest {
    name: String,
    compose_yaml: String,
    #[serde(default)]
    runtime: Option<String>,
}

#[cfg(any(feature = "docker", feature = "podman"))]
async fn deploy_stack(
    State(state): State<Arc<AppState>>,
    Json(req): Json<DeployStackRequest>,
) -> Result<Json<container::stack::StackSummary>, ApiError> {
    let runtime = parse_runtime(&req.runtime);
    let sm = state.stack_manager.clone();
    let summary =
        run_detached(async move { sm.deploy_stack(&req.name, &req.compose_yaml, runtime).await })
            .await?;
    Ok(Json(summary))
}

/// `PUT /api/stacks/:id`: update a deployed stack (`compose up -d`). Body:
/// `compose_yaml` (new compose file, default the current one), `env` (extra
/// environment merged into every service), `force_recreate`.
#[cfg(any(feature = "docker", feature = "podman"))]
#[derive(serde::Deserialize)]
struct UpdateStackRequest {
    #[serde(default)]
    compose_yaml: Option<String>,
    #[serde(default)]
    env: Option<std::collections::BTreeMap<String, String>>,
    #[serde(default)]
    force_recreate: bool,
}

#[cfg(any(feature = "docker", feature = "podman"))]
async fn update_stack(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<UpdateStackRequest>,
) -> Result<Json<container::stack::StackUpdateReport>, ApiError> {
    if req.compose_yaml.is_none()
        && req.env.as_ref().is_none_or(|e| e.is_empty())
        && !req.force_recreate
    {
        return Err(ApiError::BadRequest(
            "nothing to update: send compose_yaml, env or force_recreate".into(),
        ));
    }
    let sm = state.stack_manager.clone();
    let report = run_detached(async move {
        sm.update_stack(
            &id,
            req.compose_yaml.as_deref(),
            req.env.as_ref(),
            req.force_recreate,
        )
        .await
    })
    .await?;
    Ok(Json(report))
}

#[cfg(any(feature = "docker", feature = "podman"))]
async fn get_stack(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<container::stack::StackSummary>, ApiError> {
    Ok(Json(state.stack_manager.get_stack(&id).await?))
}

#[cfg(any(feature = "docker", feature = "podman"))]
async fn remove_stack(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let sm = state.stack_manager.clone();
    run_detached(async move { sm.remove_stack(&id).await }).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(any(feature = "docker", feature = "podman"))]
async fn start_stack(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.stack_manager.start_stack(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(any(feature = "docker", feature = "podman"))]
async fn stop_stack(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.stack_manager.stop_stack(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(any(
    feature = "docker",
    feature = "podman",
    feature = "lxc",
    feature = "lxd",
    feature = "incus"
))]
#[derive(serde::Serialize)]
struct WsTicketResponse {
    ticket: String,
    ws_path: String,
}

#[cfg(any(
    feature = "docker",
    feature = "podman",
    feature = "lxc",
    feature = "lxd",
    feature = "incus"
))]
async fn create_container_logs_ticket(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    axum::extract::Query(q): axum::extract::Query<RuntimeQuery>,
) -> Result<Json<WsTicketResponse>, ApiError> {
    let runtime = parse_runtime(&q.runtime);
    let target = ws_target(&state, &id, &runtime).await?;
    let ticket = state
        .container_ws_manager
        .create_ticket(
            &target,
            runtime,
            container::ws::ContainerWsKind::Logs,
            Vec::new(),
        )
        .await;
    Ok(Json(WsTicketResponse {
        ws_path: format!("/api/containers/ws/logs/{}", ticket.ticket_id),
        ticket: ticket.ticket_id,
    }))
}

#[cfg(any(
    feature = "docker",
    feature = "podman",
    feature = "lxc",
    feature = "lxd",
    feature = "incus"
))]
#[derive(serde::Deserialize)]
struct ExecTicketRequest {
    #[serde(default)]
    command: Vec<String>,
    #[serde(default)]
    runtime: Option<String>,
}

#[cfg(any(
    feature = "docker",
    feature = "podman",
    feature = "lxc",
    feature = "lxd",
    feature = "incus"
))]
async fn create_container_exec_ticket(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<ExecTicketRequest>,
) -> Result<Json<WsTicketResponse>, ApiError> {
    let runtime = parse_runtime(&req.runtime);
    let target = ws_target(&state, &id, &runtime).await?;
    let ticket = state
        .container_ws_manager
        .create_ticket(
            &target,
            runtime,
            container::ws::ContainerWsKind::Exec,
            req.command,
        )
        .await;
    Ok(Json(WsTicketResponse {
        ws_path: format!("/api/containers/ws/exec/{}", ticket.ticket_id),
        ticket: ticket.ticket_id,
    }))
}

/// Ticket for a container's interactive system console (LXC, LXD, Incus).
#[cfg(any(
    feature = "docker",
    feature = "podman",
    feature = "lxc",
    feature = "lxd",
    feature = "incus"
))]
async fn create_container_console_ticket(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    axum::extract::Query(q): axum::extract::Query<RuntimeQuery>,
) -> Result<Json<WsTicketResponse>, ApiError> {
    let runtime = parse_runtime(&q.runtime);
    if !matches!(
        runtime,
        horcrux_common::ContainerRuntime::Lxc
            | horcrux_common::ContainerRuntime::Lxd
            | horcrux_common::ContainerRuntime::Incus
    ) {
        return Err(ApiError::ValidationError(format!(
            "{runtime:?} containers have no system console: open the Terminal or Logs instead"
        )));
    }
    let target = ws_target(&state, &id, &runtime).await?;
    let ticket = state
        .container_ws_manager
        .create_ticket(
            &target,
            runtime,
            container::ws::ContainerWsKind::Console,
            Vec::new(),
        )
        .await;
    Ok(Json(WsTicketResponse {
        ws_path: format!("/api/containers/ws/console/{}", ticket.ticket_id),
        ticket: ticket.ticket_id,
    }))
}

/// What a container WebSocket session addresses: LXD/Incus sessions talk to
/// the daemon by instance name (the Horcrux id may differ from it); every
/// other runtime resolves the id itself.
#[cfg(any(
    feature = "docker",
    feature = "podman",
    feature = "lxc",
    feature = "lxd",
    feature = "incus"
))]
async fn ws_target(
    state: &AppState,
    id: &str,
    runtime: &horcrux_common::ContainerRuntime,
) -> Result<String, ApiError> {
    use horcrux_common::ContainerRuntime as R;
    // A runtime this build doesn't have would otherwise fall through to
    // the docker CLI path in the WebSocket handlers.
    features::require_container_runtime(runtime)?;
    valid_guest_ref(id)?;
    if matches!(runtime, R::Lxd | R::Incus) {
        if let Ok(c) = state.container_manager.get_container(id).await {
            return Ok(c.name);
        }
    }
    Ok(id.to_string())
}

#[cfg(any(
    feature = "docker",
    feature = "podman",
    feature = "lxc",
    feature = "lxd",
    feature = "incus"
))]
async fn create_container_events_ticket(
    State(state): State<Arc<AppState>>,
    axum::extract::Query(q): axum::extract::Query<RuntimeQuery>,
) -> Result<Json<WsTicketResponse>, ApiError> {
    let ticket = state
        .container_ws_manager
        .create_ticket(
            "*",
            parse_runtime(&q.runtime),
            container::ws::ContainerWsKind::Events,
            Vec::new(),
        )
        .await;
    Ok(Json(WsTicketResponse {
        ws_path: format!("/api/containers/ws/events/{}", ticket.ticket_id),
        ticket: ticket.ticket_id,
    }))
}

// Cluster API handlers

async fn list_cluster_nodes(State(state): State<Arc<AppState>>) -> Json<Vec<Node>> {
    // Includes this host even before it created/joined a cluster, like
    // `GET /api/cluster/local-usage`.
    let nodes = state.cluster_manager.list_nodes_with_local().await;
    Json(nodes)
}

async fn add_cluster_node(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    Json(request): Json<cluster::node::AddNodeRequest>,
) -> Result<StatusCode, ApiError> {
    let next_id = state
        .cluster_manager
        .list_nodes()
        .await
        .iter()
        .map(|n| n.id)
        .max()
        .unwrap_or(0)
        + 1;
    let node = request.into_node(name, next_id);
    let joined = node.name.clone();
    state.cluster_manager.add_node(node).await?;
    let _ = state
        .webhook_manager
        .trigger_event(
            webhooks::WebhookEventType::NodeJoined,
            serde_json::json!({"node": joined}),
        )
        .await;
    Ok(StatusCode::CREATED)
}

/// `DELETE /api/cluster/nodes/:name` -- 204, 404 for an unknown node, 409
/// for the local node.
async fn remove_cluster_node(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    // Members to tell, captured before the removal.
    #[cfg(feature = "cluster")]
    let others = state.cluster_manager.list_nodes().await;
    state.cluster_manager.remove_node(&name).await?;
    // The removal is cluster-wide: the other members forget the node too
    // (best effort, the same way a join is announced).
    #[cfg(feature = "cluster")]
    api::cluster_join::announce_member_removed(&state, &name, &others).await;
    let _ = state
        .webhook_manager
        .trigger_event(
            webhooks::WebhookEventType::NodeLeft,
            serde_json::json!({"node": name}),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/cluster/status` -- cluster-wide summary.
async fn get_cluster_status(
    State(state): State<Arc<AppState>>,
) -> Json<cluster::ClusterStatusReport> {
    let total_vms = state.vm_manager.list_vms().await.len();
    Json(state.cluster_manager.status_report(total_vms).await)
}

/// `GET /api/cluster/local-usage` -- this host's live CPU/memory usage.
/// Polled by the other nodes' usage monitors to fill in `cpu_usage` /
/// `memory_used` on their `GET /api/cluster/nodes`.
async fn get_local_node_usage(
    State(state): State<Arc<AppState>>,
) -> Result<Json<cluster::NodeUsage>, ApiError> {
    state
        .cluster_manager
        .local_usage()
        .await
        .map(Json)
        .ok_or_else(|| {
            ApiError::ServiceUnavailable("Host CPU/memory usage is not readable".to_string())
        })
}

async fn get_cluster_architecture(State(state): State<Arc<AppState>>) -> Json<ArchitectureSummary> {
    let summary = state.cluster_manager.get_architecture_summary().await;
    Json(summary)
}

#[derive(serde::Deserialize)]
struct FindNodeRequest {
    architecture: String,
    memory_mb: u64,
    cpu_cores: u32,
    /// Hard filter: only consider nodes whose placement weight (priority)
    /// is at least this value. Omit to consider all online, resource-
    /// compatible nodes regardless of weight.
    #[serde(default)]
    min_priority: Option<u32>,
}

async fn find_best_node_for_vm(
    State(state): State<Arc<AppState>>,
    Json(request): Json<FindNodeRequest>,
) -> Result<Json<String>, ApiError> {
    // Parse architecture string to enum
    let arch = match request.architecture.as_str() {
        "x86_64" => cluster::node::Architecture::X86_64,
        "aarch64" => cluster::node::Architecture::Aarch64,
        "riscv64" => cluster::node::Architecture::Riscv64,
        "ppc64le" => cluster::node::Architecture::Ppc64le,
        _ => {
            return Err(ApiError::Internal(format!(
                "Unknown architecture: {}",
                request.architecture
            )))
        }
    };

    let node_name = state
        .cluster_manager
        .find_best_node(
            &arch,
            request.memory_mb * 1024 * 1024,
            request.cpu_cores,
            request.min_priority,
        )
        .await?;

    Ok(Json(node_name))
}

#[derive(serde::Deserialize)]
struct SetNodePriorityRequest {
    priority: u32,
}

async fn set_node_priority(
    State(state): State<Arc<AppState>>,
    Path(node_name): Path<String>,
    Json(request): Json<SetNodePriorityRequest>,
) -> Result<StatusCode, ApiError> {
    state
        .cluster_manager
        .set_node_priority(&node_name, request.priority)
        .await?;
    Ok(StatusCode::OK)
}

#[derive(Debug, Deserialize)]
struct NicsQuery {
    /// Policy minimum link speed for storage/cluster NICs (default 10000).
    min_mbps: Option<u64>,
    /// Percent of the best link that migration/Ceph recovery may use (default 70).
    percent: Option<u64>,
}

/// `GET /api/cluster/cpu-groups` -- every node's CPU compatibility group
/// (`<vendor>-v1..v4`), the cluster-wide baseline and the QEMU CPU model that
/// is safe to give guests that must live-migrate anywhere in the cluster.
/// Read-only.
async fn get_cpu_groups(State(state): State<Arc<AppState>>) -> Json<serde_json::Value> {
    use crate::cluster::cpu_groups::{cluster_summary, CpuGroup};
    let nodes: Vec<(String, CpuGroup)> = state
        .cluster_manager
        .list_nodes_with_local()
        .await
        .into_iter()
        .map(|n| {
            (
                n.name.clone(),
                CpuGroup {
                    vendor: n.cpu_vendor.clone(),
                    level: n.cpu_level,
                },
            )
        })
        .collect();
    Json(serde_json::to_value(cluster_summary(&nodes)).unwrap_or_default())
}

/// `GET /api/cluster/nics` -- local NICs/bonds (1-100 GbE), per-NIC warnings
/// (down, below `min_mbps`, MTU < 9000, single-slave bond) and the suggested
/// background-traffic cap scaled to the fastest link. Read-only.
async fn get_local_nics(
    State(state): State<Arc<AppState>>,
    Query(q): Query<NicsQuery>,
) -> Json<serde_json::Value> {
    use crate::cluster::nic;
    let nics = nic::scan_nics(std::path::Path::new("/sys"));
    let min = q.min_mbps.unwrap_or(10_000);
    let mut warnings: Vec<String> = Vec::new();
    for n in &nics {
        warnings.extend(nic::check_storage_nic(n, min));
    }
    let best = nic::best_speed_mbps(&nics);
    let cap = best.map(|b| nic::background_cap_mbps(b, q.percent.unwrap_or(70)));
    // Other nodes' reported fastest link (the local node is covered above).
    let peers: Vec<(String, u64)> = state
        .cluster_manager
        .list_nodes_with_local()
        .await
        .into_iter()
        .filter(|n| !n.is_local)
        .map(|n| (n.name.clone(), n.uplink_mbps))
        .collect();
    let peer_warnings = nic::peer_link_warnings(&peers, min);
    Json(serde_json::json!({
        "peer_warnings": peer_warnings,
        "nics": nics,
        "best_speed_mbps": best,
        "background_cap_mbps": cap,
        "warnings": warnings,
    }))
}

#[derive(Debug, Deserialize)]
struct PowerPlanRequest {
    nodes: Vec<crate::cluster::power::PowerNode>,
    #[serde(default)]
    policy: crate::cluster::power::PowerPolicy,
    /// How many more guest-capable nodes are needed online (wake plan).
    #[serde(default)]
    wake_needed: usize,
}

/// `POST /api/cluster/power/plan` -- dry-run of the idle power-down / wake
/// planner (area 7). Stateless: returns which opt-in (`power-managed`) nodes
/// could be powered down quorum-safely and which to wake. Never acts.
async fn plan_cluster_power(Json(req): Json<PowerPlanRequest>) -> Json<serde_json::Value> {
    use crate::cluster::power;
    Json(serde_json::json!({
        "power_down": power::plan_power_down(&req.nodes, &req.policy),
        "wake": power::plan_wake(&req.nodes, req.wake_needed),
    }))
}

/// `GET /api/cluster/power/status` -- live idle-power view (area 7): samples
/// every node (CPU, running guests, role, BMC availability) and returns the
/// planner input plus which `power-managed` nodes could be powered down
/// quorum-safely right now. Read-only; never acts.
#[cfg(feature = "cluster")]
async fn get_cluster_power_status(State(state): State<Arc<AppState>>) -> Json<serde_json::Value> {
    let (_, nodes, policy) = crate::api::idle_power::power_view(&state).await;
    Json(serde_json::json!({
        "power_down": crate::cluster::power::plan_power_down(&nodes, &policy),
        "policy": policy,
        "nodes": nodes,
    }))
}

#[cfg(feature = "cluster")]
fn power_auto_json() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "enabled": crate::api::idle_power::enabled(),
        "forced_by_env": crate::api::idle_power::env_forced(),
    }))
}

/// `GET /api/cluster/power/auto` -- whether the automatic idle power-down loop is on.
#[cfg(feature = "cluster")]
async fn get_power_auto() -> Json<serde_json::Value> {
    power_auto_json()
}

#[cfg(feature = "cluster")]
#[derive(Debug, Deserialize)]
struct PowerAutoRequest {
    enabled: bool,
}

/// `PUT /api/cluster/power/auto` -- body `{"enabled":true}` switches the automatic
/// idle power-down loop on or off without a restart (persisted in
/// `/etc/horcrux/idle-power`). `HORCRUX_IDLE_POWER=1` in the environment keeps it on.
#[cfg(feature = "cluster")]
async fn set_power_auto(
    Json(req): Json<PowerAutoRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    crate::api::idle_power::save_enabled(&crate::api::idle_power::setting_file(), req.enabled)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("saving the idle power setting: {e}"),
            )
        })?;
    Ok(power_auto_json())
}

#[cfg(feature = "cluster")]
#[derive(Debug, Deserialize)]
struct PowerDownRequest {
    node: String,
}

/// `POST /api/cluster/power/down` -- gracefully power off one idle node
/// through its BMC (area 7). Refused (409) unless the planner currently lists
/// the node as a quorum-safe candidate (opt-in `power-managed`, no guests, no
/// OSDs, idle CPU, wake method, min online kept) and it is not this node.
#[cfg(feature = "cluster")]
async fn power_down_node(
    State(state): State<Arc<AppState>>,
    Json(req): Json<PowerDownRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    crate::api::idle_power::power_down(&state, &req.node).await?;
    Ok(Json(
        serde_json::json!({"shutdown_requested": true, "node": req.node}),
    ))
}

#[derive(Debug, Deserialize)]
struct WakeRequest {
    /// Target NIC MAC, e.g. "aa:bb:cc:dd:ee:ff".
    mac: String,
    /// Broadcast address (default 255.255.255.255:9).
    #[serde(default)]
    broadcast: Option<std::net::SocketAddr>,
}

/// `POST /api/cluster/power/wake` -- send a Wake-on-LAN magic packet to a
/// powered-off node (area 7). Sends only the packet; BMC power-on is separate.
async fn wake_cluster_node(
    Json(req): Json<WakeRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    use crate::cluster::power;
    let mac = power::parse_mac(&req.mac).ok_or((
        StatusCode::BAD_REQUEST,
        format!("invalid MAC '{}'", req.mac),
    ))?;
    let target = req
        .broadcast
        .unwrap_or_else(|| "255.255.255.255:9".parse().expect("static addr"));
    power::send_wol(mac, target)
        .map_err(|e| (StatusCode::BAD_GATEWAY, format!("WoL send failed: {e}")))?;
    Ok(Json(serde_json::json!({
        "sent": true,
        "mac": req.mac,
        "target": target.to_string(),
    })))
}

#[cfg(feature = "cluster")]
#[derive(Debug, Deserialize)]
struct BmcOnRequest {
    node: String,
}

/// `POST /api/cluster/power/bmc-on` -- power a node on through its configured
/// BMC fencing device (IPMI/iLO/DRAC/Redfish) (area 7).
#[cfg(feature = "cluster")]
async fn bmc_power_on_node(
    Json(req): Json<BmcOnRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    use crate::ha::fencing::FencingResult;
    match crate::api::ha_loop::fencing()
        .power_on_node(&req.node)
        .await
    {
        FencingResult::Success => Ok(Json(
            serde_json::json!({"powered_on": true, "node": req.node}),
        )),
        FencingResult::Failed(e) => Err((StatusCode::BAD_GATEWAY, e)),
        other => Err((
            StatusCode::BAD_GATEWAY,
            format!("BMC power-on not confirmed: {other:?}"),
        )),
    }
}

/// `GET /api/cluster/quorum/plan` -- dry-run quorum plan (area 3) for the
/// current membership (one vote per node unless the node's caps set quorum_votes): threshold, tolerated losses,
/// auto_tie_breaker for even totals (e.g. 10 voters), warnings, and the
/// corosync.conf that would be generated. Read-only; never writes config.
async fn get_quorum_plan(State(state): State<Arc<AppState>>) -> Json<serde_json::Value> {
    use crate::cluster::corosync::generate_multi_node_config;
    let nodes: Vec<(_, u32)> = state
        .cluster_manager
        .list_nodes_with_local()
        .await
        .into_iter()
        .map(|n| {
            let v = crate::cluster::roles::quorum_votes(n.caps.as_ref());
            (n, v)
        })
        .collect();
    let (config, plan) = generate_multi_node_config("horcrux", &nodes);
    Json(serde_json::json!({
        "nodes": nodes.len(),
        "total_votes": plan.total_votes,
        "quorum": plan.quorum,
        "tolerated_vote_loss": plan.tolerated_vote_loss,
        "split_brain_risk": plan.split_brain_risk,
        "auto_tie_breaker": plan.auto_tie_breaker,
        "qdevice_host": plan.qdevice.as_ref().map(|q| q.host.clone()),
        "qdevice_votes": plan.qdevice_votes,
        "warnings": plan.warnings,
        "corosync_conf": config,
    }))
}

#[derive(serde::Deserialize)]
struct QdeviceBody {
    host: String,
    #[serde(default)]
    algorithm: Option<String>,
}

/// `GET /api/cluster/quorum/qdevice` -- the configured external quorum device
/// (env or persisted), `{"host":null}` when none.
async fn get_qdevice() -> Json<serde_json::Value> {
    Json(match crate::cluster::quorum::QDevice::from_env() {
        Some(q) => serde_json::json!({"host": q.host, "algorithm": q.algorithm_name()}),
        None => serde_json::json!({"host": null, "algorithm": null}),
    })
}

/// `PUT /api/cluster/quorum/qdevice` -- body `{"host":"qnetd.lab","algorithm":"ffsplit|lms"}`
/// persists the qdevice for the next corosync.conf generation; `null` clears it.
/// 422 on a host with characters outside letters/digits/`.`/`-`/`:` or an unknown algorithm.
async fn set_qdevice(
    Json(body): Json<Option<QdeviceBody>>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    use crate::cluster::quorum::{qdevice_file, QAlgorithm, QDevice};
    let q = match body {
        None => None,
        Some(b) => {
            let algo = match b.algorithm.as_deref() {
                None | Some("ffsplit") => QAlgorithm::FfSplit,
                Some("lms") => QAlgorithm::Lms,
                Some(other) => {
                    return Err((
                        StatusCode::UNPROCESSABLE_ENTITY,
                        format!("unknown qdevice algorithm {other:?} (ffsplit or lms)"),
                    ))
                }
            };
            Some(
                QDevice::new(b.host.trim(), algo).ok_or((
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "qdevice host must be a hostname or IP (letters, digits, '.', '-', ':')"
                        .to_string(),
                ))?,
            )
        }
    };
    QDevice::save_to(&qdevice_file(), q.as_ref()).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("saving qdevice: {e}"),
        )
    })?;
    Ok(get_qdevice().await)
}

/// `GET /api/cluster/nodes/:name/migration-targets` -- for a guest running on
/// node `:name`, every other node with its CPU group and, when live migration
/// is blocked, the reason (vendor mismatch / older x86-64 level). Read-only;
/// feeds the UI "why ineligible" display (area 1).
async fn get_migration_targets(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
) -> Result<Json<Vec<crate::cluster::cpu_groups::TargetVerdict>>, (StatusCode, String)> {
    use crate::cluster::cpu_groups::{target_verdicts, CpuGroup};
    let nodes = state.cluster_manager.list_nodes_with_local().await;
    let grp = |n: &Node| CpuGroup {
        vendor: n.cpu_vendor.clone(),
        level: n.cpu_level,
    };
    let src = nodes
        .iter()
        .find(|n| n.name == name)
        .ok_or((StatusCode::NOT_FOUND, format!("unknown node {name}")))?;
    let src_g = grp(src);
    let all: Vec<(String, CpuGroup)> = nodes.iter().map(|n| (n.name.clone(), grp(n))).collect();
    Ok(Json(target_verdicts(&name, &src_g, &all)))
}

/// `PUT /api/cluster/nodes/:name/caps` -- body is a NodeCaps
/// (`{"role":"witness","labels":[..],"max_guest_vcpus":4,"max_guest_memory":N,"quorum_votes":0}`)
/// or `null` to clear.
async fn set_node_caps(
    State(state): State<Arc<AppState>>,
    Path(node_name): Path<String>,
    Json(caps): Json<Option<crate::cluster::roles::NodeCaps>>,
) -> Result<StatusCode, ApiError> {
    state
        .cluster_manager
        .set_node_caps(&node_name, caps)
        .await?;
    Ok(StatusCode::OK)
}

// Alert API handlers

async fn list_alert_rules(State(state): State<Arc<AppState>>) -> Json<Vec<AlertRule>> {
    let rules = state.alert_manager.list_rules().await;
    Json(rules)
}

async fn create_alert_rule(
    State(state): State<Arc<AppState>>,
    Json(rule): Json<AlertRule>,
) -> Result<StatusCode, ApiError> {
    state.alert_manager.add_rule(rule).await?;
    Ok(StatusCode::CREATED)
}

async fn delete_alert_rule(
    State(state): State<Arc<AppState>>,
    Path(rule_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.alert_manager.remove_rule(&rule_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_active_alerts(State(state): State<Arc<AppState>>) -> Json<Vec<Alert>> {
    let alerts = state.alert_manager.get_active_alerts().await;
    Json(alerts)
}

#[derive(serde::Deserialize)]
struct HistoryQuery {
    limit: Option<usize>,
}

async fn get_alert_history(
    State(state): State<Arc<AppState>>,
    axum::extract::Query(query): axum::extract::Query<HistoryQuery>,
) -> Json<Vec<Alert>> {
    let history = state.alert_manager.get_alert_history(query.limit).await;
    Json(history)
}

#[derive(serde::Deserialize)]
struct AcknowledgeRequest {
    user: String,
}

async fn acknowledge_alert(
    State(state): State<Arc<AppState>>,
    Path((rule_id, target)): Path<(String, String)>,
    Json(req): Json<AcknowledgeRequest>,
) -> Result<StatusCode, ApiError> {
    state
        .alert_manager
        .acknowledge_alert(&rule_id, &target, &req.user)
        .await?;
    Ok(StatusCode::OK)
}

async fn list_notification_channels(
    State(state): State<Arc<AppState>>,
) -> Json<Vec<NotificationChannel>> {
    let channels = state.alert_manager.list_notification_channels().await;
    Json(channels.iter().map(NotificationChannel::masked).collect())
}

async fn add_notification_channel(
    State(state): State<Arc<AppState>>,
    Json(channel): Json<NotificationChannel>,
) -> Result<StatusCode, ApiError> {
    state
        .alert_manager
        .add_notification_channel(channel)
        .await?;
    Ok(StatusCode::CREATED)
}

// OpenTelemetry handlers

async fn get_otel_config(State(state): State<Arc<AppState>>) -> Result<Json<OtelConfig>, ApiError> {
    let config = state.otel_manager.get_config().await;
    Ok(Json(config))
}

async fn update_otel_config(
    State(state): State<Arc<AppState>>,
    Json(config): Json<OtelConfig>,
) -> Result<StatusCode, ApiError> {
    state
        .otel_manager
        .update_config(config.clone())
        .await
        .map_err(ApiError::BadRequest)?;
    // Persisted: it used to be lost at every restart.
    crate::db::config_store::ConfigStore::new(&state.database)
        .put(OTEL_KIND, "default", &config)
        .await?;
    Ok(StatusCode::OK)
}

/// Config-store kind of the OpenTelemetry export settings.
const OTEL_KIND: &str = "otel_config";

/// Outcome of the last OTLP metrics export (periodic or "Export now").
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct OtelExportStatus {
    pub last_attempt: Option<String>,
    pub last_success: Option<String>,
    pub last_error: Option<String>,
    pub exports: u64,
}

fn otel_status() -> &'static std::sync::Mutex<OtelExportStatus> {
    static S: std::sync::OnceLock<std::sync::Mutex<OtelExportStatus>> = std::sync::OnceLock::new();
    S.get_or_init(Default::default)
}

async fn export_otel_once(state: &AppState) -> Result<(), String> {
    let metrics = observability::metrics::MetricsCollector::collect_system_metrics();
    let r = state.otel_manager.export_metrics(metrics).await;
    let now = chrono::Utc::now().to_rfc3339();
    let mut st = otel_status().lock().unwrap();
    st.last_attempt = Some(now.clone());
    match &r {
        Ok(()) => {
            st.last_success = Some(now);
            st.last_error = None;
            st.exports += 1;
        }
        Err(e) => st.last_error = Some(e.clone()),
    }
    r
}

/// Load the saved OpenTelemetry settings and export metrics every
/// `export_interval_secs` while export is enabled.
pub fn start_otel_exporter(state: Arc<AppState>) {
    tokio::spawn(async move {
        if let Some(cfg) = crate::db::config_store::ConfigStore::new(&state.database)
            .load_values::<OtelConfig>(OTEL_KIND)
            .await
            .ok()
            .and_then(|v| v.into_iter().next())
        {
            if let Err(e) = state.otel_manager.update_config(cfg).await {
                tracing::warn!("saved OpenTelemetry settings not applied: {e}");
            }
        }
        loop {
            let cfg = state.otel_manager.get_config().await;
            let wait = cfg.export_interval_secs.max(5);
            tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
            if state.otel_manager.get_config().await.enabled {
                if let Err(e) = export_otel_once(&state).await {
                    tracing::debug!("OTLP metrics export failed: {e}");
                }
            }
        }
    });
}

async fn get_otel_status() -> Json<OtelExportStatus> {
    Json(otel_status().lock().unwrap().clone())
}

async fn export_metrics_now(State(state): State<Arc<AppState>>) -> Result<StatusCode, ApiError> {
    export_otel_once(&state)
        .await
        .map_err(ApiError::ServiceUnavailable)?;
    Ok(StatusCode::OK)
}

// Vault handlers

async fn get_vault_config(State(state): State<Arc<AppState>>) -> Json<secrets::VaultConfig> {
    let config = state.vault_manager.get_config().await;
    Json(config)
}

async fn update_vault_config(
    State(state): State<Arc<AppState>>,
    Json(config): Json<secrets::VaultConfig>,
) -> Result<StatusCode, ApiError> {
    state
        .vault_manager
        .initialize(config)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    Ok(StatusCode::OK)
}

async fn read_vault_secret(
    State(state): State<Arc<AppState>>,
    Path(path): Path<String>,
) -> Result<Json<secrets::Secret>, ApiError> {
    let secret = state
        .vault_manager
        .read_secret(&path)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    Ok(Json(secret))
}

#[derive(serde::Deserialize)]
struct WriteSecretRequest {
    data: std::collections::HashMap<String, String>,
}

async fn write_vault_secret(
    State(state): State<Arc<AppState>>,
    Path(path): Path<String>,
    Json(req): Json<WriteSecretRequest>,
) -> Result<StatusCode, ApiError> {
    state
        .vault_manager
        .write_secret(&path, req.data)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    Ok(StatusCode::OK)
}

async fn delete_vault_secret(
    State(state): State<Arc<AppState>>,
    Path(path): Path<String>,
) -> Result<StatusCode, ApiError> {
    state
        .vault_manager
        .delete_secret(&path)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_vault_secrets(
    State(state): State<Arc<AppState>>,
    Path(path): Path<String>,
) -> Result<Json<Vec<String>>, ApiError> {
    let secrets = state
        .vault_manager
        .list_secrets(&path)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    Ok(Json(secrets))
}

// Storage handlers

async fn list_storage_pools(State(state): State<Arc<AppState>>) -> Json<Vec<serde_json::Value>> {
    let pools = state.storage_manager.list_pools().await;
    // `backing`: what the pool's space comes from, so the Storage page
    // counts pools that share one filesystem / zpool once in its totals.
    Json(
        pools
            .iter()
            .map(|p| {
                let mut v = serde_json::to_value(p).unwrap_or_default();
                if let (Some(o), Some(b)) = (v.as_object_mut(), storage::pool_backing(p)) {
                    o.insert("backing".into(), serde_json::Value::String(b));
                }
                v
            })
            .collect(),
    )
}

async fn get_storage_pool(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<storage::StoragePool>, ApiError> {
    let pool = state
        .storage_manager
        .get_pool(&id)
        .await
        .map_err(ApiError::from)?;
    Ok(Json(pool))
}

#[derive(serde::Deserialize)]
struct AddStoragePoolRequest {
    name: String,
    storage_type: String,
    path: String,
    /// LVM pools: `wipe_removed` / `discard_removed` / `shared`.
    #[serde(default)]
    lvm: Option<storage::lvm::LvmPoolOptions>,
}

async fn add_storage_pool(
    State(state): State<Arc<AppState>>,
    Json(req): Json<AddStoragePoolRequest>,
) -> Result<Json<storage::StoragePool>, ApiError> {
    // Parse storage type
    let storage_type = match req.storage_type.to_lowercase().as_str() {
        "zfs" => storage::StorageType::Zfs,
        "ceph" => storage::StorageType::Ceph,
        "lvm" => storage::StorageType::Lvm,
        "iscsi" => storage::StorageType::Iscsi,
        "directory" | "dir" => storage::StorageType::Directory,
        "cifs" => storage::StorageType::Cifs,
        "nfs" => storage::StorageType::Nfs,
        "glusterfs" => storage::StorageType::GlusterFs,
        "cephfs" => storage::StorageType::CephFs,
        "btrfs" => storage::StorageType::BtrFs,
        "s3" => storage::StorageType::S3,
        _ => {
            return Err(ApiError::Internal(format!(
                "Unknown storage type: {}",
                req.storage_type
            )))
        }
    };

    let pool = storage::StoragePool {
        id: uuid::Uuid::new_v4().to_string(),
        name: req.name,
        storage_type,
        path: req.path,
        available: 0, // Will be updated by backend
        total: 0,     // Will be updated by backend
        enabled: true,
        source: None,
        lvm: req.lvm,
    };

    let pool = state
        .storage_manager
        .add_pool(pool)
        .await
        .map_err(ApiError::from)?;
    let _ = state
        .webhook_manager
        .trigger_event(
            webhooks::WebhookEventType::StoragePoolAdded,
            serde_json::json!({
                "pool_id": pool.id, "name": pool.name, "path": pool.path,
                "storage_type": format!("{:?}", pool.storage_type),
            }),
        )
        .await;
    Ok(Json(pool))
}

/// `PUT /api/storage/pools/:id` `{name?, enabled?}`: rename or
/// enable/disable a pool (its location is fixed; re-add to move it).
async fn update_storage_pool(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<storage::PoolUpdate>,
) -> Result<Json<storage::StoragePool>, ApiError> {
    let pool = state
        .storage_manager
        .update_pool(&id, req)
        .await
        .map_err(ApiError::from)?;
    Ok(Json(pool))
}

async fn remove_storage_pool(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state
        .storage_manager
        .remove_pool(&id)
        .await
        .map_err(ApiError::from)?;
    let _ = state
        .webhook_manager
        .trigger_event(
            webhooks::WebhookEventType::StoragePoolRemoved,
            serde_json::json!({"pool_id": id}),
        )
        .await;
    Ok(StatusCode::OK)
}

// HA (High Availability) handlers

#[cfg(feature = "cluster")]
#[derive(serde::Serialize)]
struct HaResourceResponse {
    vm_id: String,
    vm_name: String,
    group: String,
    priority: u32,
    state: String,
}

#[cfg(feature = "cluster")]
async fn list_ha_resources(State(state): State<Arc<AppState>>) -> Json<Vec<HaResourceResponse>> {
    let resources = state.ha_manager.list_resources().await;

    let mut responses = Vec::new();
    for r in resources.iter() {
        // Try to get actual VM name from database
        let vm_name = state
            .database
            .get_vm(&r.vm_id.to_string())
            .await
            .ok()
            .map(|vm| vm.name)
            .unwrap_or_else(|| format!("vm-{}", r.vm_id));

        responses.push(HaResourceResponse {
            vm_id: r.vm_id.to_string(),
            vm_name,
            group: r.group.clone(),
            priority: r.max_restart, // Using max_restart as priority for now
            state: format!("{:?}", r.state),
        });
    }

    Json(responses)
}

#[cfg(feature = "cluster")]
#[derive(serde::Deserialize)]
struct AddHaResourceRequest {
    vm_id: String,
    group: String,
    priority: u32,
}

#[cfg(feature = "cluster")]
async fn add_ha_resource(
    State(state): State<Arc<AppState>>,
    Json(req): Json<AddHaResourceRequest>,
) -> Result<StatusCode, ApiError> {
    // HA manages real VMs: refuse ids that don't exist (it used to take a
    // numeric id that could never match the string ids VMs actually have).
    state.vm_manager.get_vm(&req.vm_id).await?;
    if state.ha_manager.get_resource(&req.vm_id).await.is_some() {
        return Err(ApiError::Conflict(format!(
            "VM {} is already managed by HA",
            req.vm_id
        )));
    }
    let vm_id_for_ha = req.vm_id.clone();
    let config = ha::HaConfig {
        vm_id: req.vm_id,
        group: req.group,
        max_restart: req.priority.min(10), // Use priority as max_restart, cap at 10
        max_relocate: 3,                   // Default max relocations
        state: ha::HaState::Started,
        architecture: Default::default(),
        required_passthrough_devices: Default::default(),
    };

    state.ha_manager.add_resource(config).await?;
    // The resource lives where the VM is; HA only acts once switched on
    // (adding the first resource is the operator asking for it).
    let local = state.cluster_manager.get_local_node_name().await?;
    state
        .ha_manager
        .update_resource_state(&vm_id_for_ha, ha::HaState::Started, Some(local))
        .await?;
    if !state.ha_manager.is_enabled().await {
        state.ha_manager.enable().await;
    }

    Ok(StatusCode::CREATED)
}

#[cfg(feature = "cluster")]
async fn remove_ha_resource(
    State(state): State<Arc<AppState>>,
    Path(vm_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    if state.ha_manager.get_resource(&vm_id).await.is_none() {
        return Err(ApiError::NotFound(format!(
            "VM {} is not managed by HA",
            vm_id
        )));
    }
    state
        .ha_manager
        .remove_resource(&vm_id)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;

    Ok(StatusCode::OK)
}

#[cfg(feature = "cluster")]
#[derive(serde::Serialize)]
struct HaStatusResponse {
    total_resources: usize,
    running: usize,
    stopped: usize,
    migrating: usize,
    /// Times HA moved a resource to another node (failover recoveries and
    /// relocations) since this node started; counted from the event log.
    total_failovers: usize,
    /// RFC 3339 time of the latest such move.
    last_failover: Option<String>,
    /// Per-resource state, so the HA dashboard can show what is running.
    resources: Vec<ha::HaResource>,
}

#[cfg(feature = "cluster")]
async fn get_ha_status(State(state): State<Arc<AppState>>) -> Json<HaStatusResponse> {
    let resources = state.ha_manager.list_resources().await;

    let mut running = 0;
    let mut stopped = 0;
    let mut migrating = 0;

    for resource in &resources {
        match resource.state {
            ha::HaState::Started => running += 1,
            ha::HaState::Stopped | ha::HaState::Disabled => stopped += 1,
            ha::HaState::Migrating => migrating += 1,
            _ => {}
        }
    }

    let moves: Vec<_> = state
        .ha_manager
        .get_events(None, Some(1000))
        .await
        .into_iter()
        .filter(|e| matches!(e.event_type, ha::HaEventType::Migrated))
        .collect();
    // get_events returns newest first.
    let last_failover = moves.first().map(|e| e.timestamp.to_rfc3339());

    Json(HaStatusResponse {
        total_resources: resources.len(),
        running,
        stopped,
        migrating,
        total_failovers: moves.len(),
        last_failover,
        resources,
    })
}

#[cfg(feature = "cluster")]
#[derive(serde::Deserialize)]
struct CreateHaGroupRequest {
    name: String,
    nodes: Vec<String>,
    #[serde(default)]
    restricted: bool,
    #[serde(default)]
    no_failback: bool,
}

#[cfg(feature = "cluster")]
async fn create_ha_group(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateHaGroupRequest>,
) -> Result<StatusCode, ApiError> {
    if req.name.trim().is_empty() {
        return Err(ApiError::ValidationError(
            "HA group name is required".into(),
        ));
    }
    let group = ha::HaGroup {
        name: req.name,
        nodes: req.nodes,
        restricted: req.restricted,
        no_failback: req.no_failback,
    };

    state.ha_manager.add_group(group.clone()).await?;
    crate::api::ha_loop::broadcast_group(&state, crate::api::ha_loop::GroupChange::Put { group })
        .await;

    Ok(StatusCode::CREATED)
}

#[cfg(feature = "cluster")]
#[derive(serde::Deserialize)]
struct UpdateHaGroupRequest {
    nodes: Vec<String>,
    #[serde(default)]
    restricted: bool,
    #[serde(default)]
    no_failback: bool,
}

#[cfg(feature = "cluster")]
async fn update_ha_group(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    Json(req): Json<UpdateHaGroupRequest>,
) -> Result<StatusCode, ApiError> {
    let group = ha::HaGroup {
        name,
        nodes: req.nodes,
        restricted: req.restricted,
        no_failback: req.no_failback,
    };
    state.ha_manager.update_group(group.clone()).await?;
    crate::api::ha_loop::broadcast_group(&state, crate::api::ha_loop::GroupChange::Put { group })
        .await;
    Ok(StatusCode::OK)
}

#[cfg(feature = "cluster")]
async fn delete_ha_group(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.ha_manager.remove_group(&name).await?;
    crate::api::ha_loop::broadcast_group(&state, crate::api::ha_loop::GroupChange::Delete { name })
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(feature = "cluster")]
#[derive(serde::Deserialize)]
struct AssignHaResourceRequest {
    resource_id: String,
    #[serde(default = "default_ha_priority")]
    priority: u32,
}

#[cfg(feature = "cluster")]
fn default_ha_priority() -> u32 {
    3
}

#[cfg(feature = "cluster")]
/// Put a VM under HA in this group (the UI's "assign to group" action).
async fn assign_ha_group_resource(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    Json(req): Json<AssignHaResourceRequest>,
) -> Result<StatusCode, ApiError> {
    add_ha_resource(
        State(state),
        Json(AddHaResourceRequest {
            vm_id: req.resource_id,
            group: name,
            priority: req.priority,
        }),
    )
    .await
}

#[cfg(feature = "cluster")]
async fn list_ha_groups(State(state): State<Arc<AppState>>) -> Json<Vec<ha::HaGroup>> {
    let groups = state.ha_manager.list_groups().await;
    Json(groups)
}

// Migration handlers

#[derive(serde::Deserialize)]
struct MigrateVmRequest {
    target_node: String,
    migration_type: Option<String>, // "live", "offline", "online"
    online: Option<bool>,
}

async fn migrate_vm(
    State(state): State<Arc<AppState>>,
    Path(vm_id): Path<String>,
    Json(req): Json<MigrateVmRequest>,
) -> Result<Json<String>, ApiError> {
    // Determine migration type
    let online = req.online.unwrap_or(true);
    let migration_type_str = req.migration_type.unwrap_or_else(|| {
        if online {
            "live".to_string()
        } else {
            "offline".to_string()
        }
    });

    let migration_type = match migration_type_str.as_str() {
        "live" => migration::MigrationType::Live,
        "offline" => migration::MigrationType::Offline,
        "online" => migration::MigrationType::Online,
        _ => {
            return Err(ApiError::BadRequest(format!(
                "Invalid migration type: {}",
                migration_type_str
            )))
        }
    };

    // The VM must exist (migration used to require a numeric id, which no
    // VM created through this API has, so every request failed with a 500).
    state.vm_manager.get_vm(&vm_id).await?;

    // Create migration config
    let config = migration::MigrationConfig {
        vm_id: vm_id.clone(),
        target_node: req.target_node.clone(),
        migration_type,
        bandwidth_limit: None,
        force: false,
        with_local_disks: false,
        timeout_secs: None,
    };

    let source_node = state
        .cluster_manager
        .get_local_node_name()
        .await
        .unwrap_or_else(|_| "localhost".to_string());
    let job_id = api::vm_migration::start(&state, config).await?;

    info!(
        "Started migration of VM {} to node {}, job ID: {}",
        vm_id, req.target_node, job_id
    );

    // Broadcast migration started event
    state
        .ws_state
        .broadcast_migration_started(vm_id.clone(), source_node, req.target_node.clone());

    Ok(Json(job_id))
}

async fn get_migration_status(
    State(state): State<Arc<AppState>>,
    Path(vm_id): Path<String>,
) -> Result<Json<migration::MigrationJob>, ApiError> {
    // Latest migration job for this VM (jobs are keyed by job id, so the
    // old `get_job(vm_id)` lookup could never find anything).
    let job = state
        .migration_manager
        .latest_job_for_vm(&vm_id)
        .await
        .ok_or_else(|| ApiError::NotFound(format!("No migration found for VM {}", vm_id)))?;

    Ok(Json(job))
}

// GPU Passthrough Endpoints

async fn list_gpu_devices(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<gpu::GpuDevice>>, ApiError> {
    let devices = state.gpu_manager.list_devices().await;
    Ok(Json(devices))
}

async fn scan_gpu_devices(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<gpu::GpuDevice>>, ApiError> {
    let devices = state
        .gpu_manager
        .scan_devices()
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    Ok(Json(devices))
}

async fn get_gpu_device(
    State(state): State<Arc<AppState>>,
    Path(pci_address): Path<String>,
) -> Result<Json<gpu::GpuDevice>, ApiError> {
    let device = state
        .gpu_manager
        .get_device(&pci_address)
        .await
        .map_err(|e| ApiError::NotFound(e.to_string()))?;
    Ok(Json(device))
}

async fn bind_gpu_to_vfio(
    State(state): State<Arc<AppState>>,
    Path(pci_address): Path<String>,
) -> Result<Json<&'static str>, ApiError> {
    state
        .gpu_manager
        .bind_to_vfio(&pci_address)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;

    info!("Bound GPU {} to vfio-pci", pci_address);
    Ok(Json("GPU bound to vfio-pci driver"))
}

async fn unbind_gpu_from_vfio(
    State(state): State<Arc<AppState>>,
    Path(pci_address): Path<String>,
) -> Result<Json<&'static str>, ApiError> {
    state
        .gpu_manager
        .unbind_from_vfio(&pci_address)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;

    info!("Unbound GPU {} from vfio-pci", pci_address);
    Ok(Json("GPU unbound from vfio-pci driver"))
}

async fn get_gpu_iommu_group(
    State(state): State<Arc<AppState>>,
    Path(pci_address): Path<String>,
) -> Result<Json<Vec<gpu::GpuDevice>>, ApiError> {
    let devices = state
        .gpu_manager
        .get_iommu_group_devices(&pci_address)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    Ok(Json(devices))
}

#[derive(Serialize)]
struct IommuStatus {
    enabled: bool,
    message: String,
}

async fn check_iommu_status(
    State(state): State<Arc<AppState>>,
) -> Result<Json<IommuStatus>, ApiError> {
    let enabled = state.gpu_manager.check_iommu_enabled().await;

    let message = if enabled {
        "IOMMU is enabled and ready for GPU passthrough".to_string()
    } else {
        "IOMMU is not enabled. Add intel_iommu=on or amd_iommu=on to kernel parameters".to_string()
    };

    Ok(Json(IommuStatus { enabled, message }))
}

// Prometheus Metrics Endpoint

async fn prometheus_metrics(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    // Fill the gauges from the live sources, then export
    api::prometheus_export::refresh(&state).await;
    let metrics = state.prometheus_manager.export_metrics().await;

    // Return as plain text with Prometheus content type
    (
        [(
            axum::http::header::CONTENT_TYPE,
            "text/plain; version=0.0.4",
        )],
        metrics,
    )
}

// Webhook Endpoints

// Responses carry the masked configuration (no secret, no header values)
// plus delivery counters: reading webhooks only needs Sys.Audit.
async fn list_webhooks(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<webhooks::WebhookSummary>>, ApiError> {
    Ok(Json(state.webhook_manager.summaries().await))
}

async fn create_webhook(
    State(state): State<Arc<AppState>>,
    Json(config): Json<webhooks::WebhookConfig>,
) -> Result<Json<webhooks::WebhookConfig>, ApiError> {
    let webhook = state
        .webhook_manager
        .add_webhook(config)
        .await
        .map_err(ApiError::from)?;

    info!("Created webhook: {} ({})", webhook.name, webhook.id);
    Ok(Json(webhook.masked()))
}

async fn get_webhook(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<webhooks::WebhookSummary>, ApiError> {
    let webhook = state
        .webhook_manager
        .summary(&id)
        .await
        .ok_or_else(|| ApiError::NotFound(format!("Webhook {} not found", id)))?;

    Ok(Json(webhook))
}

async fn update_webhook(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(config): Json<webhooks::WebhookConfig>,
) -> Result<Json<&'static str>, ApiError> {
    state
        .webhook_manager
        .update_webhook(&id, config)
        .await
        .map_err(ApiError::from)?;

    info!("Updated webhook: {}", id);
    Ok(Json("Webhook updated successfully"))
}

async fn delete_webhook(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<&'static str>, ApiError> {
    state
        .webhook_manager
        .remove_webhook(&id)
        .await
        .map_err(ApiError::from)?;

    info!("Deleted webhook: {}", id);
    Ok(Json("Webhook deleted successfully"))
}

/// Send one test event to this webhook (404 if there is none) and return
/// the delivery record. It used to broadcast a `custom: test` event to
/// whichever webhooks subscribed to it - usually none - and answer
/// "Test webhook sent" either way.
async fn test_webhook(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<webhooks::WebhookDelivery>, ApiError> {
    let delivery = state
        .webhook_manager
        .test_webhook(&id)
        .await
        .map_err(ApiError::from)?;
    Ok(Json(delivery))
}

async fn get_webhook_deliveries(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<Vec<webhooks::WebhookDelivery>>, ApiError> {
    let deliveries = state.webhook_manager.get_deliveries(Some(&id), 50).await;
    Ok(Json(deliveries))
}

// ============================================================================
// Kubernetes API handlers (conditionally compiled)
// ============================================================================

#[cfg(feature = "kubernetes")]
mod k8s_handlers;

// Re-export handlers for use in routes
#[cfg(feature = "kubernetes")]
use k8s_handlers::{
    connect_cluster as k8s_connect_cluster,
    cordon_node as k8s_cordon_node,
    create_configmap as k8s_create_configmap,
    create_ingress as k8s_create_ingress,
    create_namespace as k8s_create_namespace,
    create_pvc as k8s_create_pvc,
    create_secret as k8s_create_secret,
    create_service as k8s_create_service,
    delete_cluster as k8s_delete_cluster,
    delete_configmap as k8s_delete_configmap,
    delete_cronjob as k8s_delete_cronjob,
    delete_daemonset as k8s_delete_daemonset,
    delete_ingress as k8s_delete_ingress,
    delete_job as k8s_delete_job,
    delete_namespace as k8s_delete_namespace,
    delete_pod as k8s_delete_pod,
    delete_pvc as k8s_delete_pvc,
    delete_secret as k8s_delete_secret,
    delete_service as k8s_delete_service,
    delete_statefulset as k8s_delete_statefulset,
    drain_node as k8s_drain_node,
    get_cluster as k8s_get_cluster,
    get_cluster_health as k8s_get_cluster_health,
    get_cluster_version as k8s_get_cluster_version,
    get_configmap as k8s_get_configmap,
    get_cronjob as k8s_get_cronjob,
    get_daemonset as k8s_get_daemonset,
    get_deployment as k8s_get_deployment,
    get_ingress as k8s_get_ingress,
    get_job as k8s_get_job,
    get_namespace as k8s_get_namespace,
    get_node as k8s_get_node,
    // Metrics
    get_node_metrics as k8s_get_node_metrics,
    get_pod as k8s_get_pod,
    get_pod_logs as k8s_get_pod_logs,
    get_pod_metrics as k8s_get_pod_metrics,
    get_pvc as k8s_get_pvc,
    get_secret as k8s_get_secret,
    get_service as k8s_get_service,
    get_statefulset as k8s_get_statefulset,
    // Cluster
    list_clusters as k8s_list_clusters,
    // ConfigMaps
    list_configmaps as k8s_list_configmaps,
    list_cronjobs as k8s_list_cronjobs,
    // DaemonSets
    list_daemonsets as k8s_list_daemonsets,
    // Deployments
    list_deployments as k8s_list_deployments,
    // Events
    list_events as k8s_list_events,
    // Helm
    // Ingress
    list_ingresses as k8s_list_ingresses,
    // Jobs
    list_jobs as k8s_list_jobs,
    list_namespace_events as k8s_list_namespace_events,
    // Namespaces
    list_namespaces as k8s_list_namespaces,
    // Nodes
    list_nodes as k8s_list_nodes,
    // Pods
    list_pods as k8s_list_pods,
    // PVCs
    list_pvcs as k8s_list_pvcs,
    // Secrets
    list_secrets as k8s_list_secrets,
    // Services
    list_services as k8s_list_services,
    // StatefulSets
    list_statefulsets as k8s_list_statefulsets,
    reconnect_cluster as k8s_reconnect_cluster,
    restart_deployment as k8s_restart_deployment,
    scale_deployment as k8s_scale_deployment,
    scale_statefulset as k8s_scale_statefulset,
    uncordon_node as k8s_uncordon_node,
};

#[cfg(all(test, feature = "backup"))]
mod delete_purge_tests {
    use super::*;

    fn job(id: &str, targets: &[&str]) -> crate::backup::BackupJob {
        serde_json::from_value(
            serde_json::json!({"id": id, "schedule": "daily", "targets": targets}),
        )
        .unwrap()
    }

    #[test]
    fn purge_takes_the_vm_out_of_jobs_and_drops_jobs_left_empty() {
        let jobs = [
            job("a", &["vm-1", "vm-2"]),
            job("b", &["vm-1"]),
            job("c", &["vm-3"]),
        ];
        let plan = backup_job_purge_plan(&jobs, "vm-1");
        assert_eq!(
            plan,
            vec![
                ("a".to_string(), Some(vec!["vm-2".to_string()])),
                ("b".to_string(), None),
            ]
        );
        assert!(backup_job_purge_plan(&jobs, "vm-9").is_empty());
    }

    #[test]
    fn purge_flag_reads_proxmox_style_values() {
        let q = |s: &str| {
            let uri: axum::http::Uri = format!("/api/vms/x?{s}").parse().unwrap();
            Query::<DeleteVmQuery>::try_from_uri(&uri).unwrap().0.purge
        };
        assert!(q("purge=1") && q("purge=true"));
        assert!(!q("purge=0") && !q(""));
    }
}

#[cfg(test)]
mod next_vm_id_tests {
    use super::*;

    #[test]
    fn next_id_is_one_above_the_highest_number_and_at_least_100() {
        assert_eq!(next_free_vm_id([]), "vm-100");
        assert_eq!(next_free_vm_id(["vm-100", "vm-101"]), "vm-102");
        assert_eq!(next_free_vm_id(["vm-7"]), "vm-100");
        // bare numbers count, gaps are not refilled
        assert_eq!(next_free_vm_id(["250", "vm-101"]), "vm-251");
    }

    #[test]
    fn old_timestamp_ids_and_names_do_not_move_the_counter() {
        assert_eq!(
            next_free_vm_id(["vm-1797983571", "vm-101", "web", "vm-abc"]),
            "vm-102"
        );
        assert_eq!(vm_id_number("vm-1797983571"), None);
        assert_eq!(vm_id_number("104"), Some(104));
    }
}

#[cfg(test)]
mod delete_unused_disk_tests {
    use super::*;

    #[test]
    fn only_files_named_for_the_vm_count_as_its_disks() {
        assert!(owned_disk_name("vm-1", "vm-1.qcow2"));
        assert!(owned_disk_name("vm-1", "vm-1-disk3.qcow2"));
        assert!(!owned_disk_name("vm-1", "vm-10.qcow2"));
        assert!(!owned_disk_name("vm-1", "vm-1-disk.qcow2"));
        assert!(!owned_disk_name("vm-1", "vm-1-diskx.qcow2"));
        assert!(!owned_disk_name("vm-1", "vm-1-disk2.qcow2.bak"));
        assert!(!owned_disk_name("vm-1", "vm-1.serial.log"));
    }
}

/// A guest reference that ends up as an argument of a runtime CLI (`podman
/// exec -it <id> ...`, `lxc-attach -n <id>`): never an option, never a path.
/// Console rights are granted per guest, but a grant on a whole class
/// (`/containers`) covers whatever string the URL carries.
pub(crate) fn valid_guest_ref(id: &str) -> Result<(), ApiError> {
    let ok = !id.is_empty()
        && id.len() <= 128
        && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
    if ok {
        Ok(())
    } else {
        Err(ApiError::ValidationError(
            "invalid guest id: letters, digits, '_', '.', '-' and not starting with a symbol"
                .into(),
        ))
    }
}

#[cfg(test)]
mod guest_ref_tests {
    use super::valid_guest_ref;

    #[test]
    fn options_paths_and_separators_are_refused() {
        for bad in [
            "",
            "--privileged",
            "-u",
            "a b",
            "a/b",
            "../x",
            "a;b",
            "a\nb",
            ".hidden",
            &"x".repeat(129),
        ] {
            assert!(valid_guest_ref(bad).is_err(), "{bad:?}");
        }
        for good in ["web", "web-1", "ct_01", "a.b", "0123456789abcdef", "Web1"] {
            assert!(valid_guest_ref(good).is_ok(), "{good:?}");
        }
    }
}
