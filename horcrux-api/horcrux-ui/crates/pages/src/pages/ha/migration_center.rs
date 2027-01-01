use crate::api::*;
use leptos::*;
use wasm_bindgen::JsCast;
use web_sys::MouseEvent;

#[component]
pub fn MigrationCenterPage() -> impl IntoView {
    let (migration_jobs, set_migration_jobs) = create_signal(Vec::<MigrationJob>::new());
    let (vms, set_vms) = create_signal(Vec::<VirtualMachine>::new());
    let (containers, set_containers) = create_signal(Vec::<Container>::new());
    let (cluster_nodes, set_cluster_nodes) = create_signal(Vec::<ClusterNode>::new());
    // Last manual container move per container (the API keeps them).
    let (ct_moves, set_ct_moves) = create_signal(Vec::<MoveOutcome>::new());
    // Online nodes other than this one: the only possible targets.
    let peers = move || {
        cluster_nodes
            .get()
            .into_iter()
            .filter(|n| n.status == "online" && !n.is_local)
            .collect::<Vec<_>>()
    };
    let has_peers = move || !peers().is_empty();
    // Live-migration verdicts (CPU vendor/level) for the selected guest's source node.
    let (targets, set_targets) = create_signal(Vec::<MigrationTarget>::new());
    let (show_migration_modal, set_show_migration_modal) = create_signal(false);
    let (show_bulk_modal, set_show_bulk_modal) = create_signal(false);
    let (selected_resource, set_selected_resource) = create_signal(None::<(String, String)>); // (type, id)
    let (loading, set_loading) = create_signal(false);
    let (error_message, set_error_message) = create_signal(None::<String>);

    // Migration form fields
    let (target_node, set_target_node) = create_signal(String::new());
    let (migration_type, set_migration_type) = create_signal("online".to_string());
    let (force_migration, set_force_migration) = create_signal(false);
    let (migration_timeout, set_migration_timeout) = create_signal(3600u32);
    let (bandwidth_limit, set_bandwidth_limit) = create_signal(None::<u64>);
    let (with_local_disks, set_with_local_disks) = create_signal(false);

    // Bulk migration
    let (selected_resources, set_selected_resources) =
        create_signal(Vec::<(String, String)>::new());
    let (bulk_target_node, set_bulk_target_node) = create_signal(String::new());
    let (bulk_max_workers, set_bulk_max_workers) = create_signal(2);

    // Auto-refresh timer
    let refresh_interval = create_signal(5000); // 5 seconds

    // Clear migration form
    let clear_migration_form = move || {
        set_target_node.set(String::new());
        set_migration_type.set("online".to_string());
        set_force_migration.set(false);
        set_migration_timeout.set(3600);
        set_bandwidth_limit.set(None);
        set_with_local_disks.set(false);
    };

    // Load data
    // `true` = user-visible load (spinner); the 5 s auto-refresh passes
    // `false` so the job list doesn't flash "Loading..." and every button
    // isn't disabled for a moment every 5 seconds.
    let load_data_owner = store_value(());
    let load_data = create_action(move |show_loading: &bool| {
        let show_loading = *show_loading;
        async move {
            if show_loading {
                set_loading.set(true);
            }
            set_error_message.set(None);

            match get_migration_jobs().await {
                Ok(jobs) => set_migration_jobs.set(jobs),
                Err(e) => {
                    set_error_message.set(Some(format!("Failed to load migration jobs: {}", e)))
                }
            }

            if let Ok(nodes) = get_cluster_nodes().await {
                set_cluster_nodes.set(nodes)
            }
            let local = local_node_name(&horcrux_ui_base::while_mounted!(
                cluster_nodes.try_get_untracked()
            ));

            if let Ok(mut vm_list) = get_virtual_machines().await {
                for v in vm_list.iter_mut() {
                    if v.node.is_empty() || v.node == "local" {
                        v.node = local.clone();
                    }
                }
                set_vms.set(vm_list)
            }

            if let Ok(mut container_list) = get_containers().await {
                for c in container_list.iter_mut() {
                    normalize_container(c, &local);
                }
                set_containers.set(container_list)
            }
            // A container move runs in the background: show the last one.
            let mut moves = Vec::new();
            for c in horcrux_ui_base::while_mounted!(containers.try_get_untracked()) {
                if let Ok(Some(m)) = container_migration(&c.id).await {
                    moves.push(m);
                }
            }
            set_ct_moves.set(moves);

            if show_loading {
                set_loading.set(false);
            }
        }
    });

    // Create migration job
    let create_migration = create_action(move |_: &()| async move {
        if let Some((resource_type, resource_id)) = selected_resource.get() {
            set_loading.set(true);
            set_error_message.set(None);
            if resource_type == "container" {
                match migrate_container(&resource_id, &target_node.get()).await {
                    Ok(_) => {
                        set_show_migration_modal.set(false);
                        set_selected_resource.set(None);
                        set_target_node.set(String::new());
                        if load_data_owner.try_get_value().is_some() {
                            load_data.dispatch(true)
                        };
                    }
                    Err(e) => {
                        set_error_message.set(Some(format!("Could not move the container: {}", e)))
                    }
                }
                set_loading.set(false);
                return;
            }

            let migration_job = MigrationJob {
                job_id: format!("migration-{}", chrono::Utc::now().timestamp()),
                resource_type: resource_type.clone(),
                resource_id: resource_id.clone(),
                source_node: "".to_string(), // Will be determined by backend
                target_node: target_node.get(),
                migration_type: migration_type.get(),
                status: "pending".to_string(),
                progress: 0,
                start_time: chrono::Utc::now(),
                end_time: None,
                error: None,
                bandwidth_limit: bandwidth_limit.get(),
                timeout: migration_timeout.get(),
                force: force_migration.get(),
                with_local_disks: with_local_disks.get(),
                estimated_duration: None,
                transferred_bytes: 0,
                remaining_bytes: None,
            };

            match create_migration_job(migration_job).await {
                Ok(_) => {
                    set_show_migration_modal.set(false);
                    set_selected_resource.set(None);
                    clear_migration_form();
                    if load_data_owner.try_get_value().is_some() {
                        load_data.dispatch(true)
                    };
                }
                Err(e) => set_error_message.set(Some(format!("Failed to create migration: {}", e))),
            }

            set_loading.set(false);
        }
    });

    // Bulk migration
    let create_bulk_migration = create_action(move |_: &()| async move {
        set_loading.set(true);
        set_error_message.set(None);

        let bulk_job = BulkMigrationJob {
            job_id: format!("bulk-migration-{}", chrono::Utc::now().timestamp()),
            target_node: bulk_target_node.get(),
            resources: selected_resources.get(),
            max_workers: bulk_max_workers.get(),
            // Live/online needs every selected VM running; otherwise offline.
            migration_type: {
                let running: Vec<String> = horcrux_ui_base::while_mounted!(vms.try_get_untracked())
                    .into_iter()
                    .filter(|v| v.status == "running")
                    .map(|v| v.vmid)
                    .collect();
                if horcrux_ui_base::while_mounted!(selected_resources.try_get_untracked())
                    .iter()
                    .all(|(_, id)| running.contains(id))
                {
                    "online".to_string()
                } else {
                    "offline".to_string()
                }
            },
            status: "pending".to_string(),
            start_time: chrono::Utc::now(),
            end_time: None,
            completed_count: 0,
            failed_count: 0,
            total_count: selected_resources.get().len(),
        };

        match create_bulk_migration_job(bulk_job).await {
            Ok(_) => {
                set_show_bulk_modal.set(false);
                set_selected_resources.set(Vec::new());
                if load_data_owner.try_get_value().is_some() {
                    load_data.dispatch(true)
                };
            }
            Err(e) => {
                set_error_message.set(Some(format!("Failed to create bulk migration: {}", e)))
            }
        }

        set_loading.set(false);
    });

    // Cancel migration
    let cancel_migration = create_action(move |job_id: &String| {
        let job_id = job_id.clone();
        async move {
            set_loading.set(true);
            set_error_message.set(None);

            match cancel_migration_job(job_id).await {
                Ok(_) => {
                    if load_data_owner.try_get_value().is_some() {
                        load_data.dispatch(true)
                    }
                }
                Err(e) => set_error_message.set(Some(format!("Failed to cancel migration: {}", e))),
            }

            set_loading.set(false);
        }
    });

    // Helper functions
    let clear_migration_form = move || {
        set_target_node.set(String::new());
        set_migration_type.set("online".to_string());
        set_force_migration.set(false);
        set_migration_timeout.set(3600);
        set_bandwidth_limit.set(None);
        set_with_local_disks.set(false);
    };

    let selected_is_stopped = move || {
        selected_resource
            .get()
            .and_then(|(_, id)| vms.get().into_iter().find(|v| v.vmid == id))
            .map(|v| v.status != "running")
            .unwrap_or(false)
    };

    // Whenever a guest is picked, ask the API which nodes it may live-migrate to.
    create_effect(move |_| {
        let source = selected_resource.get().and_then(|(t, id)| {
            if t == "vm" {
                vms.with(|l| l.iter().find(|v| v.vmid == id).map(|v| v.node.clone()))
            } else {
                containers.with(|l| l.iter().find(|c| c.vmid == id).map(|c| c.node.clone()))
            }
        });
        match source {
            Some(src) if !src.is_empty() => spawn_local(async move {
                set_targets.set(get_migration_targets(&src).await.unwrap_or_default());
            }),
            _ => set_targets.set(Vec::new()),
        }
    });

    // Chosen target blocks live migration (CPU vendor/level) -> reason, else None.
    let live_block_reason = move || {
        if migration_type.get() != "online" {
            return None;
        }
        let tn = target_node.get();
        targets
            .get()
            .into_iter()
            .find(|t| t.node == tn && !t.live_migration_allowed)
            .map(|t| t.reason.unwrap_or_else(|| "CPU incompatible".to_string()))
    };

    let get_resource_name = move |resource_type: &str, resource_id: &str| {
        if resource_type == "vm" {
            vms.get()
                .iter()
                .find(|vm| vm.vmid == resource_id)
                .map(|vm| vm.name.clone())
                .unwrap_or_else(|| format!("VM {}", resource_id))
        } else {
            containers
                .get()
                .iter()
                .find(|ct| ct.vmid == resource_id)
                .map(|ct| ct.hostname.clone())
                .unwrap_or_else(|| format!("CT {}", resource_id))
        }
    };

    // Pre-select the least-loaded online node (by the live CPU/RAM usage
    // each node reports through the cluster heartbeat), never the node the
    // resource is already on. Nodes with unknown usage are never auto-picked;
    // if none report usage the selection is left empty for the operator.
    let get_optimal_target_node = move |source_node: &str| {
        pick_migration_target(&cluster_nodes.get(), Some(source_node)).unwrap_or_default()
    };

    // Auto-refresh every 5 s while the page is open. The interval used to
    // be leaked (Closure::forget, never cleared), so every visit added one
    // more timer that kept polling after leaving the page.
    let interval = refresh_interval.0.get_untracked();
    if interval > 0 {
        if let Ok(handle) = set_interval_with_handle(
            move || {
                if load_data_owner.try_get_value().is_some() {
                    load_data.dispatch(false)
                }
            },
            std::time::Duration::from_millis(interval as u64),
        ) {
            on_cleanup(move || handle.clear());
        }
    }

    // Initial load
    create_effect(move |_| {
        load_data.dispatch(true);
    });

    // `/ha/migration?guest=<id>&type=vm|container` (the Migrate buttons on
    // the VM page and the container list): open the dialog for that guest
    // once the lists are in and a target exists.
    let query = leptos_router::use_query_map();
    let (preselected, set_preselected) = create_signal(false);
    create_effect(move |_| {
        if preselected.get_untracked() {
            return;
        }
        let q = query.get();
        let Some(id) = q.get("guest").cloned().filter(|g| !g.is_empty()) else {
            return;
        };
        let kind = q.get("type").cloned().unwrap_or_else(|| "vm".into());
        if cluster_nodes.get().is_empty() {
            return;
        }
        let source = if kind == "container" {
            containers
                .get()
                .into_iter()
                .find(|c| c.vmid == id)
                .map(|c| (c.node, false))
        } else {
            vms.get()
                .into_iter()
                .find(|v| v.vmid == id)
                .map(|v| (v.node, v.status == "running"))
        };
        let Some((node, running)) = source else {
            return;
        };
        set_preselected.set(true);
        if !has_peers() {
            return;
        }
        set_selected_resource.set(Some((kind.clone(), id)));
        set_target_node.set(get_optimal_target_node(&node));
        if kind == "vm" {
            set_migration_type.set(if running { "online" } else { "offline" }.to_string());
        }
        set_show_migration_modal.set(true);
    });

    view! {
        <div class="migration-center-page">
            <div class="page-header">
                <h1>"Migration Center"</h1>
                <div class="header-actions">
                    <button
                        class="btn btn-secondary"
                        on:click=move |_| set_show_bulk_modal.set(true)
                        disabled=loading
                    >
                        "Bulk Migration"
                    </button>
                    <button
                        class="btn btn-secondary"
                        on:click=move |_| load_data.dispatch(true)
                        disabled=loading
                    >
                        "Refresh"
                    </button>
                </div>
            </div>

            {move || error_message.get().map(|msg| view! {
                <div class="alert alert-error">{msg}</div>
            })}
            {move || (!cluster_nodes.get().is_empty() && !has_peers()).then(|| view! {
                <div class="alert alert-info" id="migration-no-peers">
                    "Migration moves a VM or container to another node of the cluster. "
                    {move || {
                        let n = local_node_name(&cluster_nodes.get());
                        let others = cluster_nodes.get().iter().filter(|x| !x.is_local).count();
                        if others == 0 {
                            format!("{n} is not part of a cluster yet, so there is no node to move guests to. ")
                        } else {
                            "No other node of this cluster is online right now. ".to_string()
                        }
                    }}
                    <a href="/ha/cluster">"Add or join a node"</a>
                </div>
            })}

            <div class="migration-dashboard">
                // Active Migrations
                <div class="migration-section">
                    <h2>"Active Migrations"</h2>
                    {move || if loading.get() {
                        view! { <div class="loading">"Loading migrations..."</div> }.into_view()
                    } else if migration_jobs.get().is_empty() {
                        view! { <div class="empty-state">"No active migrations"</div> }.into_view()
                    } else {
                        view! {
                            <div class="migration-jobs">
                                {migration_jobs.get().into_iter().map(|job| {
                                    let job_clone = job.clone();
                                    let progress_width = format!("{}%", job.progress);
                                    let is_active = job.status == "running" || job.status == "pending";
                                    let duration = job.end_time.map(|end| {
                                        let duration = end.signed_duration_since(job.start_time);
                                        format!("{}s", duration.num_seconds())
                                    }).unwrap_or_else(|| {
                                        let duration = chrono::Utc::now().signed_duration_since(job.start_time);
                                        format!("{}s", duration.num_seconds())
                                    });
                                    let resource_name = get_resource_name(&job.resource_type, &job.resource_id);
                                    let resource_type_upper = job.resource_type.to_uppercase();
                                    let resource_id = job.resource_id.clone();
                                    let source_node = job.source_node.clone();
                                    let target_node = job.target_node.clone();
                                    let migration_type = job.migration_type.clone();
                                    let status = job.status.clone();
                                    let status_lower = job.status.to_lowercase();
                                    let error = job.error.clone();
                                    let progress = job.progress;
                                    let estimated_duration = job.estimated_duration;
                                    let transferred_bytes = job.transferred_bytes;
                                    let remaining_bytes = job.remaining_bytes;

                                    view! {
                                        <div class="migration-job-card">
                                            <div class="job-header">
                                                <div class="resource-info">
                                                    <h3>{resource_name}</h3>
                                                    <span class="resource-id">
                                                        {resource_type_upper}" "{resource_id}
                                                    </span>
                                                </div>
                                                <div class="migration-route">
                                                    <span class="source-node">{source_node}</span>
                                                    <span class="arrow">"->"</span>
                                                    <span class="target-node">{target_node}</span>
                                                </div>
                                                <div class="job-actions">
                                                    {if is_active {
                                                        view! {
                                                            <button
                                                                class="btn btn-sm btn-danger"
                                                                on:click=move |_| {
                                                                    if web_sys::window()
                                                                        .unwrap()
                                                                        .confirm_with_message("Cancel this migration?")
                                                                        .unwrap_or(false)
                                                                    {
                                                                        cancel_migration.dispatch(job_clone.job_id.clone());
                                                                    }
                                                                }
                                                            >
                                                                "Cancel"
                                                            </button>
                                                        }.into_view()
                                                    } else {
                                                        view! {}.into_view()
                                                    }}
                                                </div>
                                            </div>

                                            <div class="job-details">
                                                <div class="detail-row">
                                                    <span class="label">"Type:"</span>
                                                    <span class="value">{migration_type}</span>
                                                    <span class="label">"Status:"</span>
                                                    <span class={format!("status-badge status-{}", status_lower)}>
                                                        {status}
                                                    </span>
                                                    <span class="label">"Duration:"</span>
                                                    <span class="value">{duration}</span>
                                                </div>

                                                {error.map(|e| view! {
                                                    <div class="error-message">{e}</div>
                                                })}
                                            </div>

                                            <div class="progress-section">
                                                <div class="progress-info">
                                                    <span class="progress-text">{format!("{}%", progress)}</span>
                                                    {estimated_duration.map(|est| view! {
                                                        <span class="estimated-time">
                                                            "ETA: "{est}" min"
                                                        </span>
                                                    })}
                                                </div>
                                                <div class="progress-bar">
                                                    <div
                                                        class="progress-fill"
                                                        style=format!("width: {}", progress_width)
                                                    ></div>
                                                </div>
                                                {if transferred_bytes > 0 {
                                                    view! {
                                                        <div class="transfer-info">
                                                            "Transferred: "{format!("{:.1} GB", transferred_bytes as f64 / 1024.0 / 1024.0 / 1024.0)}
                                                            {remaining_bytes.map(|remaining| view! {
                                                                <span>" / Remaining: "{format!("{:.1} GB", remaining as f64 / 1024.0 / 1024.0 / 1024.0)}</span>
                                                            })}
                                                        </div>
                                                    }.into_view()
                                                } else {
                                                    view! {}.into_view()
                                                }}
                                            </div>
                                        </div>
                                    }
                                }).collect::<Vec<_>>()}
                            </div>
                        }.into_view()
                    }}
                </div>

                // Resource Selection for Migration
                <div class="resource-section">
                    <h2>"Available Resources"</h2>

                    <div class="resource-tabs">
                        <div class="tab-content">
                            <h3>"Virtual Machines"</h3>
                            {move || vms.get().is_empty().then(|| view! { <p class="empty-state" id="migration-vm-empty">"No virtual machines to migrate. "<a href="/vms">"Go to the VM list"</a></p> })}
                            <div class="resource-grid" id="migration-vm-grid">
                                // Reactive: the lists are filled after mount by
                                // load_data (they used to be read once, empty).
                                {move || vms.get().into_iter().map(|vm| {
                                    let vm_clone = vm.clone();
                                    let vm_clone2 = vm.clone();
                                    let vmid = vm.vmid;
                                    let vmid_str = vmid.to_string();
                                    let vmid_str2 = vmid_str.clone();
                                    let vmid_str3 = vmid_str.clone();
                                    let vm_name = vm.name.clone();
                                    let status = vm.status.clone();
                                    let status_lower = vm.status.to_lowercase();
                                    let node = vm.node.clone();
                                    let maxcpu = vm.maxcpu;
                                    let memory_gb = format!("{:.1} GB", vm.maxmem as f64 / 1024.0 / 1024.0 / 1024.0);
                                    // Running VMs migrate live/online, stopped ones
                                    // offline; not while a job for it is active.
                                    let is_running = vm.status == "running";
                                    let can_migrate = has_peers() && !migration_jobs.get()
                                        .iter().any(|job| job.resource_id == vmid_str &&
                                                  (job.status == "running" || job.status == "pending"));

                                    view! {
                                        <div class="resource-card">
                                            <div class="resource-header">
                                                <h4>{vm_name}</h4>
                                                <span class="resource-id">"VM " {vmid}</span>
                                            </div>
                                            <div class="resource-info">
                                                <div class="info-row">
                                                    <span class="label">"Status:"</span>
                                                    <span class={format!("status-badge status-{}", status_lower)}>
                                                        {status}
                                                    </span>
                                                </div>
                                                <div class="info-row">
                                                    <span class="label">"Node:"</span>
                                                    <span class="value">{node}</span>
                                                </div>
                                                <div class="info-row">
                                                    <span class="label">"CPU:"</span>
                                                    <span class="value">{maxcpu}" cores"</span>
                                                </div>
                                                <div class="info-row">
                                                    <span class="label">"Memory:"</span>
                                                    <span class="value">{memory_gb}</span>
                                                </div>
                                            </div>
                                            <div class="resource-actions" hidden=move || !has_peers()>
                                                <button
                                                    class="btn btn-sm btn-primary"
                                                    disabled=!can_migrate
                                                    on:click=move |_| {
                                                        set_selected_resource.set(Some(("vm".to_string(), vm_clone.vmid.to_string())));
                                                        set_target_node.set(get_optimal_target_node(&vm_clone.node));
                                                        set_migration_type.set(if is_running { "online" } else { "offline" }.to_string());
                                                        set_show_migration_modal.set(true);
                                                    }
                                                >
                                                    "Migrate"
                                                </button>
                                                <button
                                                    class="btn btn-sm btn-secondary"
                                                    disabled=!can_migrate
                                                    on:click=move |_| {
                                                        let mut resources = selected_resources.get();
                                                        let resource = ("vm".to_string(), vm_clone2.vmid.to_string());
                                                        if resources.contains(&resource) {
                                                            resources.retain(|r| r != &resource);
                                                        } else {
                                                            resources.push(resource);
                                                        }
                                                        set_selected_resources.set(resources);
                                                    }
                                                >
                                                    {move || if selected_resources.get().contains(&("vm".to_string(), vmid_str2.clone())) {
                                                        "✓ Selected"
                                                    } else {
                                                        "Select"
                                                    }}
                                                </button>
                                            </div>
                                        </div>
                                    }
                                }).collect_view()}
                            </div>

                            <h3>"Containers"</h3>
                            {move || containers.get().is_empty().then(|| view! { <p class="empty-state" id="migration-co-empty">"No containers to migrate. "<a href="/containers">"Go to the container list"</a></p> })}
                            <div class="resource-grid" id="migration-ct-grid">
                                {move || containers.get().into_iter().map(|container| {
                                    let container_clone = container.clone();
                                    let container_clone2 = container.clone();
                                    let vmid = container.vmid;
                                    let vmid_str2 = vmid.to_string();
                                    let hostname = container.hostname.clone();
                                    let status = container.status.clone();
                                    let status_lower = container.status.to_lowercase();
                                    let node = container.node.clone();
                                    let cpus = if container.cpus == 0 { "no limit".to_string() } else { format!("{} cores", container.cpus) };
                                    let memory_gb = if container.maxmem == 0 {
                                        "no limit".to_string()
                                    } else {
                                        format!("{:.1} GB", container.maxmem as f64 / 1024.0 / 1024.0 / 1024.0)
                                    };
                                    let runtime = container.runtime.clone();
                                    let last_move = ct_moves.get().into_iter().find(|m| m.guest_id == container.id);
                                    let moving = last_move.as_ref().is_some_and(|m| m.status == "running");
                                    // Containers move with the drain/rebalance engine
                                    // (POST /api/containers/:id/migrate).
                                    let can_migrate = has_peers() && !moving;

                                    view! {
                                        <div class="resource-card">
                                            <div class="resource-header">
                                                <h4>{hostname}</h4>
                                                <span class="resource-id">{runtime}" container"</span>
                                            </div>
                                            <div class="resource-info">
                                                <div class="info-row">
                                                    <span class="label">"Status:"</span>
                                                    <span class={format!("status-badge status-{}", status_lower)}>
                                                        {status}
                                                    </span>
                                                </div>
                                                <div class="info-row">
                                                    <span class="label">"Node:"</span>
                                                    <span class="value">{node}</span>
                                                </div>
                                                <div class="info-row">
                                                    <span class="label">"CPU:"</span>
                                                    <span class="value">{cpus}</span>
                                                </div>
                                                <div class="info-row">
                                                    <span class="label">"Memory:"</span>
                                                    <span class="value">{memory_gb}</span>
                                                </div>
                                            </div>
                                            {last_move.map(|m| {
                                                let text = match m.status.as_str() {
                                                    "running" => format!("Moving to {}...", m.to),
                                                    "done" => format!("Moved to {}", m.to),
                                                    _ => format!("Move to {} failed: {}", m.to, m.error.unwrap_or_default()),
                                                };
                                                let cls = if m.status == "failed" { "ct-move-status alert alert-error" } else { "ct-move-status form-help" };
                                                view! { <p class=cls>{text}</p> }
                                            })}
                                            <div class="resource-actions" hidden=move || !has_peers()>
                                                <button
                                                    class="btn btn-sm btn-primary"
                                                    disabled=!can_migrate
                                                    on:click=move |_| {
                                                        set_selected_resource.set(Some(("container".to_string(), container_clone.vmid.to_string())));
                                                        set_target_node.set(get_optimal_target_node(&container_clone.node));
                                                        set_show_migration_modal.set(true);
                                                    }
                                                >
                                                    {if moving { "Moving..." } else { "Migrate" }}
                                                </button>
                                                <button
                                                    class="btn btn-sm btn-secondary"
                                                    disabled=!can_migrate
                                                    on:click=move |_| {
                                                        let mut resources = selected_resources.get();
                                                        let resource = ("container".to_string(), container_clone2.vmid.to_string());
                                                        if resources.contains(&resource) {
                                                            resources.retain(|r| r != &resource);
                                                        } else {
                                                            resources.push(resource);
                                                        }
                                                        set_selected_resources.set(resources);
                                                    }
                                                >
                                                    {move || if selected_resources.get().contains(&("container".to_string(), vmid_str2.clone())) {
                                                        "✓ Selected"
                                                    } else {
                                                        "Select"
                                                    }}
                                                </button>
                                            </div>
                                        </div>
                                    }
                                }).collect_view()}
                            </div>
                        </div>
                    </div>
                </div>
            </div>

            // Migration Modal
            {move || if show_migration_modal.get() {
                view! {
                    <div class="modal-overlay" on:click=move |e: MouseEvent| {
                        if e.target().and_then(|t| t.dyn_ref::<web_sys::Element>().map(|el| el.class_name())).unwrap_or_default() == "modal-overlay" {
                            set_show_migration_modal.set(false);
                            set_selected_resource.set(None);
                            clear_migration_form();
                        }
                    }>
                        <div class="modal-content">
                            <div class="modal-header">
                                <h2>"Migrate Resource"</h2>
                                <button
                                    class="modal-close"
                                    on:click=move |_| {
                                        set_show_migration_modal.set(false);
                                        set_selected_resource.set(None);
                                        clear_migration_form();
                                    }
                                >"x"</button>
                            </div>
                            <div class="modal-body">
                                {selected_resource.get().map(|(resource_type, resource_id)| view! {
                                    <div class="migration-summary">
                                        <h3>"Migrating: "{get_resource_name(&resource_type, &resource_id)}</h3>
                                        <p class="resource-detail">{resource_type.to_uppercase()}" "{resource_id}</p>
                                    </div>
                                })}

                                <div class="form-group">
                                    <label>"Target Node"</label>
                                    <select
                                        prop:value=target_node
                                        on:change=move |ev| set_target_node.set(event_target_value(&ev))
                                    >
                                        <option value="">"Select target node"</option>
                                        {peers().into_iter().map(|node| {
                                            let node_name = node.name.clone();
                                            let node_name_val = node.name.clone();
                                            let usage = node.usage_label();
                                            let note = migration_target_note(&targets.get(), &node.name);
                                            view! {
                                                <option value={node_name_val}>
                                                    {node_name}" ("{usage}")"{note}
                                                </option>
                                            }
                                        }).collect::<Vec<_>>()}
                                    </select>
                                </div>

                                {move || live_block_reason().map(|r| view! {
                                    <p class="live-block-reason text-sm text-red-600">
                                        "Live migration to this node is blocked: "{r}". Choose Offline (Stop & Start)."
                                    </p>
                                })}

                                <div class="form-group">
                                    <label>"Migration Type"</label>
                                    <select
                                        prop:value=migration_type
                                        on:change=move |ev| set_migration_type.set(event_target_value(&ev))
                                    >
                                        <option value="online" disabled=move || migration_type.get() == "offline" && selected_is_stopped()>"Online (Live Migration)"</option>
                                        <option value="offline">"Offline (Stop & Start)"</option>
                                    </select>
                                </div>

                                <div class="form-row">
                                    <div class="form-group">
                                        <label>"Timeout (seconds, 0 = none)"</label>
                                        <input
                                            type="number"
                                            prop:value=migration_timeout
                                            on:input=move |ev| set_migration_timeout.set(event_target_value(&ev).parse().unwrap_or(0))
                                            min="0"
                                            title="The job fails and is rolled back (the VM stays here) when it takes longer"
                                        />
                                    </div>
                                    <div class="form-group">
                                        <label>"Bandwidth Limit (MB/s)"</label>
                                        <input
                                            type="number"
                                            prop:value=move || bandwidth_limit.get().unwrap_or(0)
                                            on:input=move |ev| {
                                                let value = event_target_value(&ev).parse().ok();
                                                set_bandwidth_limit.set(value.filter(|&v| v > 0));
                                            }
                                            placeholder="No limit"
                                            min="0"
                                        />
                                    </div>
                                </div>

                                <div class="form-group">
                                    <label class="checkbox-label">
                                        <input
                                            type="checkbox"
                                            prop:checked=force_migration
                                            on:input=move |ev| set_force_migration.set(event_target_checked(&ev))
                                        />
                                        "Force migration (ignore safety checks)"
                                    </label>
                                </div>

                                <div class="form-group">
                                    <label class="checkbox-label">
                                        <input
                                            type="checkbox"
                                            prop:checked=with_local_disks
                                            on:input=move |ev| set_with_local_disks.set(event_target_checked(&ev))
                                        />
                                        "Migrate with local disks"
                                    </label>
                                </div>
                            </div>
                            <div class="modal-footer">
                                <button
                                    class="btn btn-secondary"
                                    on:click=move |_| {
                                        set_show_migration_modal.set(false);
                                        set_selected_resource.set(None);
                                        clear_migration_form();
                                    }
                                >"Cancel"</button>
                                <button
                                    class="btn btn-primary"
                                    on:click=move |_| create_migration.dispatch(())
                                    disabled=move || target_node.get().is_empty() || loading.get() || live_block_reason().is_some()
                                >"Start Migration"</button>
                            </div>
                        </div>
                    </div>
                }.into_view()
            } else {
                view! {}.into_view()
            }}

            // Bulk Migration Modal
            {move || if show_bulk_modal.get() {
                view! {
                    <div class="modal-overlay" on:click=move |e: MouseEvent| {
                        if e.target().and_then(|t| t.dyn_ref::<web_sys::Element>().map(|el| el.class_name())).unwrap_or_default() == "modal-overlay" {
                            set_show_bulk_modal.set(false);
                            set_selected_resources.set(Vec::new());
                        }
                    }>
                        <div class="modal-content large">
                            <div class="modal-header">
                                <h2>"Bulk Migration"</h2>
                                <button
                                    class="modal-close"
                                    on:click=move |_| {
                                        set_show_bulk_modal.set(false);
                                        set_selected_resources.set(Vec::new());
                                    }
                                >"x"</button>
                            </div>
                            <div class="modal-body">
                                <div class="bulk-summary">
                                    <p>"Selected "{selected_resources.get().len()}" resources for bulk migration"</p>
                                </div>

                                <div class="form-group">
                                    <label>"Target Node"</label>
                                    <select
                                        prop:value=bulk_target_node
                                        on:change=move |ev| set_bulk_target_node.set(event_target_value(&ev))
                                    >
                                        <option value="">"Select target node"</option>
                                        {peers().into_iter().map(|node| {
                                            let node_name = node.name.clone();
                                            let node_name_val = node.name.clone();
                                            let usage = node.usage_label();
                                            view! {
                                                <option value={node_name_val}>
                                                    {node_name}" ("{usage}")"
                                                </option>
                                            }
                                        }).collect::<Vec<_>>()}
                                    </select>
                                </div>

                                <div class="form-group">
                                    <label>"Max Concurrent Migrations"</label>
                                    <input
                                        type="number"
                                        prop:value=bulk_max_workers
                                        on:input=move |ev| set_bulk_max_workers.set(event_target_value(&ev).parse().unwrap_or(2))
                                        min="1"
                                        max="10"
                                    />
                                    <small>"Recommended: 1-3 concurrent migrations"</small>
                                </div>

                                <div class="selected-resources">
                                    <h3>"Selected Resources:"</h3>
                                    <div class="resource-list">
                                        {selected_resources.get().into_iter().map(|(resource_type, resource_id)| {
                                            let res_name = get_resource_name(&resource_type, &resource_id);
                                            let res_type_upper = resource_type.to_uppercase();
                                            view! {
                                                <div class="bulk-resource-item">
                                                    <span class="resource-name">{res_name}</span>
                                                    <span class="resource-id">{res_type_upper}" "{resource_id}</span>
                                                </div>
                                            }
                                        }).collect::<Vec<_>>()}
                                    </div>
                                </div>
                            </div>
                            <div class="modal-footer">
                                <button
                                    class="btn btn-secondary"
                                    on:click=move |_| {
                                        set_show_bulk_modal.set(false);
                                        set_selected_resources.set(Vec::new());
                                    }
                                >"Cancel"</button>
                                <button
                                    class="btn btn-primary"
                                    on:click=move |_| create_bulk_migration.dispatch(())
                                    disabled=move || bulk_target_node.get().is_empty() || selected_resources.get().is_empty() || loading.get()
                                >{format!("Migrate {} Resources", selected_resources.get().len())}</button>
                            </div>
                        </div>
                    </div>
                }.into_view()
            } else {
                view! {}.into_view()
            }}
        </div>
    }
}

/// This node's name in the cluster list ("" before the list loaded).
fn local_node_name(nodes: &[ClusterNode]) -> String {
    nodes
        .iter()
        .find(|n| n.is_local)
        .map(|n| n.name.clone())
        .unwrap_or_default()
}

/// The container list answers `id`/`name` only: fill what the cards and
/// the migration dialog key on.
fn normalize_container(c: &mut Container, local: &str) {
    if c.vmid.is_empty() {
        c.vmid = c.id.clone();
    }
    if c.hostname.is_empty() {
        c.hostname = c.name.clone();
    }
    if c.node.is_empty() || c.node == "local" {
        c.node = local.to_string();
    }
    if c.maxmem == 0 && c.memory > 0 {
        c.maxmem = c.memory * 1024 * 1024;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_rows_get_id_name_and_node() {
        let mut c: Container = serde_json::from_str(
            r#"{"id":"web1","name":"web1","runtime":"docker","rootfs":"nginx","status":"running","created_at":null}"#,
        )
        .unwrap();
        normalize_container(&mut c, "node-a");
        assert_eq!(
            (c.vmid.as_str(), c.hostname.as_str(), c.node.as_str()),
            ("web1", "web1", "node-a")
        );
    }
}
