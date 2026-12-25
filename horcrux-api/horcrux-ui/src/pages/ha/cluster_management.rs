//! Cluster management (`/ha/cluster`).
//!
//! Everything here reads/writes exactly what horcrux-api's cluster
//! endpoints send and accept:
//! - `GET  /api/cluster/nodes`               -> `Vec<ClusterNode>`
//! - `GET  /api/cluster/architecture`        -> `ClusterArchitecture`
//! - `POST /api/cluster/nodes/:name`         <- `AddNodeRequest` (201, no body)
//! - `DELETE /api/cluster/nodes/:name`       (Remove button; 204)
//! - `PATCH /api/cluster/nodes/:name/priority` <- `{priority}`
//! - `POST /api/cluster/find-node`           <- `FindNodeRequest` -> node name
use crate::api::{
    add_cluster_node, find_best_node_for_vm, get_cluster_architecture, get_cluster_nodes,
    get_cluster_power_status, get_cpu_groups, get_local_nics, get_power_auto, get_quorum_plan,
    get_vms, power_down_node, power_node_note, put_power_auto, put_qdevice, remove_cluster_node,
    set_node_caps, set_node_priority, AddNodeRequest, ClusterArchitecture, ClusterNode,
    CpuGroupsView, FindNodeRequest, NicView, NicsView, NodeCaps, PowerAuto, PowerStatus,
    QuorumPlanView,
};
use crate::pages::ha::maintenance::NodeMaintenancePanel;
use horcrux_common::VmConfig;
use leptos::*;

/// Highest placement/HA weight the API/CLI convention allows.
const MAX_NODE_WEIGHT: u32 = 1000;

/// Human-readable size for a byte count (the node API reports RAM in bytes).
pub(crate) fn format_memory(bytes: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.1} GB", b / GIB)
    } else {
        format!("{:.0} MB", b / MIB)
    }
}

/// Parse a weight typed into the UI, enforcing the documented 0-1000 range.
pub(crate) fn parse_weight(input: &str) -> Result<u32, String> {
    match input.trim().parse::<u32>() {
        Ok(w) if w <= MAX_NODE_WEIGHT => Ok(w),
        _ => Err(format!(
            "Weight must be a whole number from 0 to {}",
            MAX_NODE_WEIGHT
        )),
    }
}

/// Build the `NodeCaps` body from the role/labels/limit fields typed into the
/// node row. Labels are comma/space separated, 1-63 chars, max 16 (same rule
/// as a guest's required labels); empty limits mean unlimited. The memory
/// limit is typed in GiB and sent in bytes. A plain compute node with no
/// labels and no limits returns `None` (clears the record).
pub(crate) fn parse_caps_form(
    role: &str,
    labels: &str,
    max_vcpus: &str,
    max_mem_gib: &str,
    quorum_votes: &str,
) -> Result<Option<NodeCaps>, String> {
    if !matches!(role, "storage" | "compute" | "witness") {
        return Err("Role must be storage, compute or witness".into());
    }
    let labels: Vec<String> = labels
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|l| !l.is_empty())
        .map(|l| l.to_string())
        .collect();
    if labels.len() > 16 || labels.iter().any(|l| l.len() > 63) {
        return Err("Labels: up to 16 labels of 1-63 characters".into());
    }
    let max_guest_vcpus = match max_vcpus.trim() {
        "" => None,
        v => match v.parse::<u32>() {
            Ok(n) if n > 0 => Some(n),
            _ => return Err("Max guest vCPUs must be a whole number above 0".into()),
        },
    };
    let max_guest_memory = match max_mem_gib.trim() {
        "" => None,
        v => match v.parse::<f64>() {
            Ok(g) if g.is_finite() && g > 0.0 && g < 1_048_576.0 => {
                Some((g * 1024.0 * 1024.0 * 1024.0) as u64)
            }
            _ => return Err("Max guest memory must be a number of GiB above 0".into()),
        },
    };
    let quorum_votes = match quorum_votes.trim() {
        "" => None,
        v => match v.parse::<u32>() {
            Ok(n) if n <= 10 => Some(n),
            _ => return Err("Quorum votes must be a whole number from 0 to 10".into()),
        },
    };
    let plain = labels.is_empty()
        && max_guest_vcpus.is_none()
        && max_guest_memory.is_none()
        && quorum_votes.is_none();
    if role == "compute" && plain {
        return Ok(None);
    }
    Ok(Some(NodeCaps {
        role: role.to_string(),
        labels,
        max_guest_vcpus,
        max_guest_memory,
        quorum_votes,
    }))
}

/// One-line guidance under the CPU groups table: which CPU model to give guests
/// that must live-migrate anywhere, or why none is safe.
pub(crate) fn cpu_baseline_note(g: &CpuGroupsView) -> String {
    match (&g.common_baseline, &g.recommended_cpu_model) {
        (Some(b), Some(m)) => format!(
            "Cluster baseline {b}: give guests that must live-migrate anywhere the CPU model {m}."
        ),
        (Some(b), None) => format!(
            "Cluster baseline {b}: no QEMU model is defined for it, so guests keep the host CPU."
        ),
        (None, _) if g.mixed_vendors => {
            "AMD and Intel nodes: no common CPU level is known, live migration stays inside one vendor."
                .to_string()
        }
        (None, _) => "No node has reported a CPU group yet.".to_string(),
    }
}

/// `VmArchitecture` -> the architecture string the find-node API expects
/// ("x86_64", "aarch64", ...). Uses the type's own serde names.
/// "25 GbE", "2.5 GbE", "100 Mb/s"; "link down / unknown" without a speed.
pub(crate) fn nic_speed_label(speed_mbps: Option<u64>) -> String {
    match speed_mbps {
        None => "link down / unknown".to_string(),
        Some(m) if m >= 1000 && m.is_multiple_of(1000) => format!("{} GbE", m / 1000),
        Some(m) if m >= 1000 => format!("{:.1} GbE", m as f64 / 1000.0),
        Some(m) => format!("{} Mb/s", m),
    }
}

/// One-line detail for a NIC row: bond mode + members, MTU, driver, SR-IOV.
pub(crate) fn nic_detail(n: &NicView) -> String {
    let mut parts: Vec<String> = Vec::new();
    if n.is_bond {
        let mode = n.bond_mode.clone().unwrap_or_else(|| "bond".to_string());
        parts.push(format!("{} of {}", mode, n.slaves.join("+")));
    }
    parts.push(format!("MTU {}", n.mtu));
    if let Some(d) = &n.driver {
        parts.push(format!("driver {}", d));
    }
    if n.sriov_vfs > 0 {
        parts.push(format!("{} SR-IOV VFs", n.sriov_vfs));
    }
    parts.join(", ")
}

fn vm_arch_string(vm: &VmConfig) -> String {
    serde_json::to_value(&vm.architecture)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| "x86_64".to_string())
}

/// Ask the user to confirm (the browser's own dialog).
fn confirm(msg: &str) -> bool {
    web_sys::window()
        .and_then(|w| w.confirm_with_message(msg).ok())
        .unwrap_or(false)
}

#[component]
pub fn ClusterManagementPage() -> impl IntoView {
    let (cluster_nodes, set_cluster_nodes) = create_signal(Vec::<ClusterNode>::new());
    let (cluster_architecture, set_cluster_architecture) =
        create_signal(None::<ClusterArchitecture>);
    let (vms, set_vms) = create_signal(Vec::<VmConfig>::new());
    let (power_status, set_power_status) = create_signal(None::<PowerStatus>);
    let (power_auto, set_power_auto) = create_signal(None::<PowerAuto>);
    let (quorum_plan, set_quorum_plan) = create_signal(None::<QuorumPlanView>);
    let (nics_view, set_nics_view) = create_signal(None::<NicsView>);
    let (cpu_groups, set_cpu_groups) = create_signal(None::<CpuGroupsView>);
    let (qdev_host, set_qdev_host) = create_signal(String::new());
    let (qdev_algo, set_qdev_algo) = create_signal("ffsplit".to_string());
    let (loading, set_loading) = create_signal(false);
    let (error, set_error) = create_signal(None::<String>);
    let (success_message, set_success_message) = create_signal(None::<String>);
    let (show_add_node_modal, set_show_add_node_modal) = create_signal(false);
    let (show_node_finder_modal, set_show_node_finder_modal) = create_signal(false);
    let (search_query, set_search_query) = create_signal(String::new());
    // Every member's maintenance state (badge, Enter/Exit) and the member
    // whose maintenance panel is open.
    let (maint_rows, set_maint_rows) = create_signal(Vec::<crate::api::NodeMaintenanceRow>::new());
    let maint_open = create_rw_signal(None::<String>);
    let load_maint = move || {
        spawn_local(async move {
            if let Ok(c) = crate::api::get_cluster_maintenance().await {
                set_maint_rows.set(c.nodes);
            }
        });
    };

    // Add node form state
    let (node_name, set_node_name) = create_signal(String::new());
    let (node_address, set_node_address) = create_signal(String::new());
    let (node_architecture, set_node_architecture) = create_signal(String::new());
    let (node_weight, set_node_weight) = create_signal("100".to_string());

    // Node finder state
    let (selected_vm_id, set_selected_vm_id) = create_signal(String::new());
    let (min_weight, set_min_weight) = create_signal(String::new());
    let (recommended_node, set_recommended_node) = create_signal(None::<String>);

    let load_cluster_data = move || {
        set_loading.set(true);
        set_error.set(None);

        spawn_local(async move {
            let mut errors = Vec::new();

            match get_cluster_nodes().await {
                Ok(nodes) => set_cluster_nodes.set(nodes),
                Err(e) => errors.push(format!("Failed to load cluster nodes: {}", e)),
            }

            match get_cluster_architecture().await {
                Ok(arch) => set_cluster_architecture.set(Some(arch)),
                Err(e) => errors.push(format!("Failed to load cluster architecture: {}", e)),
            }

            match get_cluster_power_status().await {
                Ok(p) => set_power_status.set(Some(p)),
                Err(e) => errors.push(format!("Failed to load power status: {}", e)),
            }

            // The automatic-loop switch is informational for the page: a failure must not raise the page error.
            if let Ok(a) = get_power_auto().await {
                set_power_auto.set(Some(a));
            }

            match get_quorum_plan().await {
                Ok(q) => set_quorum_plan.set(Some(q)),
                Err(e) => errors.push(format!("Failed to load quorum plan: {}", e)),
            }

            // Link report is informational: a failure must not raise the page error.
            if let Ok(n) = get_local_nics().await {
                set_nics_view.set(Some(n));
            }

            // CPU groups are informational too.
            if let Ok(g) = get_cpu_groups().await {
                set_cpu_groups.set(Some(g));
            }

            match get_vms().await {
                Ok(vm_list) => set_vms.set(vm_list),
                Err(e) => errors.push(format!("Failed to load VMs: {}", e)),
            }

            if !errors.is_empty() {
                set_error.set(Some(errors.join("; ")));
            }
            set_loading.set(false);
        });
    };

    let flash = move |msg: String| {
        set_success_message.set(Some(msg));
        set_timeout(
            move || set_success_message.set(None),
            std::time::Duration::from_secs(3),
        );
    };

    // Load data on mount
    create_effect(move |_| {
        load_cluster_data();
        load_maint();
    });
    // Badges follow a running drain / return.
    crate::poll::poll_every(std::time::Duration::from_secs(5), load_maint);

    // Auto-refresh every 60 seconds
    crate::poll::poll_every(std::time::Duration::from_secs(60), load_cluster_data);

    let filtered_nodes = move || {
        let query = search_query.get().to_lowercase();
        let nodes = cluster_nodes.get();
        if query.is_empty() {
            nodes
        } else {
            nodes
                .into_iter()
                .filter(|node| {
                    node.name.to_lowercase().contains(&query)
                        || node.ip.to_lowercase().contains(&query)
                        || node.architecture.to_lowercase().contains(&query)
                })
                .collect()
        }
    };

    let reset_add_node_form = move || {
        set_node_name.set(String::new());
        set_node_address.set(String::new());
        set_node_architecture.set(String::new());
        set_node_weight.set("100".to_string());
    };

    let add_node = move || {
        let priority = match parse_weight(&node_weight.get()) {
            Ok(w) => w,
            Err(e) => {
                set_error.set(Some(e));
                return;
            }
        };
        let arch = node_architecture.get();
        let request = AddNodeRequest {
            address: node_address.get().trim().to_string(),
            architecture: if arch.is_empty() { None } else { Some(arch) },
            priority: Some(priority),
        };
        let name = node_name.get().trim().to_string();

        spawn_local(async move {
            match add_cluster_node(&name, &request).await {
                Ok(()) => {
                    set_show_add_node_modal.set(false);
                    reset_add_node_form();
                    load_cluster_data();
                    flash(format!("Node '{}' added", name));
                }
                Err(e) => set_error.set(Some(format!("Failed to add node: {}", e))),
            }
        });
    };

    let save_weight = move |name: String, raw: String| match parse_weight(&raw) {
        Err(e) => set_error.set(Some(e)),
        Ok(weight) => spawn_local(async move {
            match set_node_priority(&name, weight).await {
                Ok(()) => {
                    load_cluster_data();
                    flash(format!("Node '{}' weight set to {}", name, weight));
                }
                Err(e) => set_error.set(Some(format!("Failed to set weight: {}", e))),
            }
        }),
    };

    let save_caps = move |name: String, form: (String, String, String, String, String)| {
        let parsed = parse_caps_form(&form.0, &form.1, &form.2, &form.3, &form.4);
        match parsed {
            Err(e) => set_error.set(Some(e)),
            Ok(caps) => spawn_local(async move {
                match set_node_caps(&name, caps.as_ref()).await {
                    Ok(()) => {
                        load_cluster_data();
                        flash(format!("Node '{}' role and limits saved", name));
                    }
                    Err(e) => set_error.set(Some(format!("Failed to save role: {}", e))),
                }
            }),
        }
    };

    let remove_node = move |name: String| {
        if !confirm(&format!(
            "Remove node {name} from the cluster? Its registration is deleted; the machine itself is not touched."
        )) {
            return;
        }
        spawn_local(async move {
            match remove_cluster_node(&name).await {
                Ok(()) => {
                    load_cluster_data();
                    flash(format!("Node '{}' removed", name));
                }
                Err(e) => set_error.set(Some(format!("Failed to remove node: {}", e))),
            }
        });
    };

    let power_off_node = move |name: String| {
        if !confirm(&format!(
            "Power off {name}? It has no guests and is idle; the BMC sends a graceful shutdown. Wake it again with the method in the Wake column (BMC power-on or Wake-on-LAN)."
        )) {
            return;
        }
        spawn_local(async move {
            match power_down_node(&name).await {
                Ok(()) => {
                    load_cluster_data();
                    flash(format!("Shutdown requested for '{}'", name));
                }
                Err(e) => set_error.set(Some(format!("Failed to power off node: {}", e))),
            }
        });
    };

    let find_best_node = move || {
        let Some(vm) = vms
            .get()
            .into_iter()
            .find(|vm| vm.id == selected_vm_id.get())
        else {
            return;
        };
        let min_priority = match min_weight.get().trim() {
            "" => None,
            raw => match parse_weight(raw) {
                Ok(w) => Some(w),
                Err(e) => {
                    set_error.set(Some(e));
                    return;
                }
            },
        };
        let request = FindNodeRequest {
            architecture: vm_arch_string(&vm),
            memory_mb: vm.memory.max(1),
            cpu_cores: vm.cpus.max(1),
            min_priority,
        };
        set_recommended_node.set(None);
        spawn_local(async move {
            match find_best_node_for_vm(&request).await {
                Ok(node) => set_recommended_node.set(Some(node)),
                Err(e) => set_error.set(Some(format!("Failed to find best node: {}", e))),
            }
        });
    };

    let node_status_color = |status: &str| match status.to_lowercase().as_str() {
        "online" => "bg-green-100 text-green-800",
        "offline" => "bg-red-100 text-red-800",
        _ => "bg-gray-100 text-gray-800",
    };

    view! {
        <div class="ha-page p-6">
            <div class="flex justify-between items-center mb-6">
                <div>
                    <h1 class="text-2xl font-bold">"Cluster Management"</h1>
                    <p class="text-gray-600">
                        "Manage cluster nodes, placement weights, and VM placement"
                    </p>
                </div>
                <div class="flex space-x-3">
                    <button
                        on:click=move |_| load_cluster_data()
                        class="bg-gray-500 hover:bg-gray-600 text-white px-4 py-2 rounded-lg"
                    >
                        "Refresh"
                    </button>
                    <button
                        on:click=move |_| set_show_node_finder_modal.set(true)
                        class="bg-purple-500 hover:bg-purple-600 text-white px-4 py-2 rounded-lg"
                    >
                        "Find Best Node"
                    </button>
                    <button
                        on:click=move |_| {
                            reset_add_node_form();
                            set_show_add_node_modal.set(true);
                        }
                        class="bg-blue-500 hover:bg-blue-600 text-white px-4 py-2 rounded-lg"
                    >
                        "Add Node"
                    </button>
                </div>
            </div>

            {move || success_message.get().map(|msg| view! {
                <div class="bg-green-50 border border-green-200 text-green-700 px-4 py-3 rounded mb-6">
                    {msg}
                </div>
            })}

            {move || error.get().map(|e| view! {
                <div class="bg-red-50 border border-red-200 text-red-700 px-4 py-3 rounded mb-6">
                    {e}
                </div>
            })}

            // Cluster overview: architecture summary from the API plus real
            // node/VM counts from the lists this page already loads.
            {move || cluster_architecture.get().map(|arch| {
                let online = cluster_nodes
                    .get()
                    .iter()
                    .filter(|n| n.status.eq_ignore_ascii_case("online"))
                    .count();
                let total_vms = vms.get().len();
                view! {
                    <div class="bg-white rounded-lg shadow mb-6">
                        <div class="p-6 border-b border-gray-200">
                            <h2 class="text-lg font-semibold">"Cluster Architecture Overview"</h2>
                        </div>
                        <div class="p-6">
                            <div class="grid grid-cols-2 md:grid-cols-4 gap-6 mb-6">
                                <div class="text-center">
                                    <div class="text-2xl font-semibold text-blue-600">{arch.total_nodes()}</div>
                                    <div class="text-sm text-gray-500">"Total Nodes"</div>
                                </div>
                                <div class="text-center">
                                    <div class="text-2xl font-semibold text-green-600">{online}</div>
                                    <div class="text-sm text-gray-500">"Online Nodes"</div>
                                </div>
                                <div class="text-center">
                                    <div class="text-2xl font-semibold text-purple-600">{total_vms}</div>
                                    <div class="text-sm text-gray-500">"Total VMs"</div>
                                </div>
                                <div class="text-center">
                                    <div class="text-2xl font-semibold text-gray-600">
                                        {if arch.is_mixed { "Mixed" } else { "Uniform" }}
                                    </div>
                                    <div class="text-sm text-gray-500">"Architecture Mix"</div>
                                </div>
                            </div>
                            <h3 class="font-medium text-gray-900 mb-3">"Architecture Distribution"</h3>
                            <div class="space-y-2">
                                <div class="flex justify-between items-center text-sm">
                                    <span class="font-medium">"x86_64"</span>
                                    <span class="text-gray-600">{arch.x86_64_nodes} " nodes"</span>
                                </div>
                                <div class="flex justify-between items-center text-sm">
                                    <span class="font-medium">"aarch64"</span>
                                    <span class="text-gray-600">{arch.aarch64_nodes} " nodes"</span>
                                </div>
                                <div class="flex justify-between items-center text-sm">
                                    <span class="font-medium">"other"</span>
                                    <span class="text-gray-600">{arch.other_nodes} " nodes"</span>
                                </div>
                            </div>
                        </div>
                    </div>
                }
            })}

            // Search
            <div class="bg-white rounded-lg shadow p-4 mb-6">
                <div class="flex items-center space-x-4">
                    <div class="flex-1">
                        <label for="node-search" class="block text-sm font-medium text-gray-700 mb-1">
                            "Search Nodes"
                        </label>
                        <input
                            id="node-search"
                            type="text"
                            placeholder="Search nodes"
                            on:input=move |ev| set_search_query.set(event_target_value(&ev))
                            class="w-full px-3 py-2 border border-gray-300 rounded-lg"
                        />
                    </div>
                    <div class="text-sm text-gray-600">
                        {move || {
                            let filtered = filtered_nodes().len();
                            let total = cluster_nodes.get().len();
                            if filtered == total {
                                format!("{} nodes", total)
                            } else {
                                format!("{} of {} nodes", filtered, total)
                            }
                        }}
                    </div>
                </div>
            </div>

            // Cluster Nodes Table
            {move || if loading.get() && cluster_nodes.get().is_empty() {
                view! {
                    <div class="bg-white rounded-lg shadow p-8 text-center">
                        <p class="text-gray-600">"Loading cluster nodes..."</p>
                    </div>
                }.into_view()
            } else {
                view! {
                    <div class="bg-white rounded-lg shadow overflow-hidden">
                        <div class="p-6 border-b border-gray-200">
                            <h2 class="text-lg font-semibold">"Cluster Nodes"</h2>
                            <p class="text-sm text-gray-500">
                                "Weight (0-1000, default 100): higher-weighted nodes are preferred for VM placement and HA failover."
                            </p>
                        </div>
                        <div class="overflow-x-auto">
                            <table id="cluster-node-table" class="min-w-full divide-y divide-gray-200">
                                <thead class="bg-gray-50">
                                    <tr>
                                        <th class="px-6 py-3 text-left text-xs font-medium text-gray-500 uppercase tracking-wider">"Node"</th>
                                        <th class="px-6 py-3 text-left text-xs font-medium text-gray-500 uppercase tracking-wider">"Status"</th>
                                        <th class="px-6 py-3 text-left text-xs font-medium text-gray-500 uppercase tracking-wider">"Resources"</th>
                                        <th class="px-6 py-3 text-left text-xs font-medium text-gray-500 uppercase tracking-wider">"Weight / Priority"</th>
                                        <th class="px-6 py-3 text-left text-xs font-medium text-gray-500 uppercase tracking-wider">"Role / labels / guest limits"</th>
                                        <th class="px-6 py-3 text-left text-xs font-medium text-gray-500 uppercase tracking-wider">"Actions"</th>
                                    </tr>
                                </thead>
                                <tbody class="bg-white divide-y divide-gray-200">
                                    {move || {
                                        let nodes = filtered_nodes();
                                        if nodes.is_empty() {
                                            let msg = if cluster_nodes.get().is_empty() {
                                                "No cluster nodes configured"
                                            } else {
                                                "No nodes match your search"
                                            };
                                            view! {
                                                <tr>
                                                    <td colspan="6" class="px-6 py-8 text-center text-gray-500">{msg}</td>
                                                </tr>
                                            }.into_view()
                                        } else {
                                            nodes.into_iter().map(|node| {
                                                let status_color = node_status_color(&node.status);
                                                let (weight_input, set_weight_input) =
                                                    create_signal(node.priority.to_string());
                                                let name_for_save = node.name.clone();
                                                let name_for_remove = node.name.clone();
                                                let name_for_caps = node.name.clone();
                                                let caps0 = node.caps.clone().unwrap_or_else(|| NodeCaps {
                                                    role: "compute".into(),
                                                    ..NodeCaps::default()
                                                });
                                                let role_sig = create_rw_signal(if caps0.role.is_empty() { "compute".to_string() } else { caps0.role.clone() });
                                                let labels_sig = create_rw_signal(caps0.labels.join(", "));
                                                let vcpus_sig = create_rw_signal(caps0.max_guest_vcpus.map(|v| v.to_string()).unwrap_or_default());
                                                let mem_sig = create_rw_signal(caps0.max_guest_memory.map(|b| format!("{}", (b as f64) / 1073741824.0)).unwrap_or_default());
                                                let votes_sig = create_rw_signal(caps0.quorum_votes.map(|v| v.to_string()).unwrap_or_default());
                                                let is_local = node.is_local;
                                                let name_for_badge = node.name.clone();
                                                let name_for_maint = node.name.clone();
                                                let name_attr = node.name.clone();
                                                let badge = move || {
                                                    let n = name_for_badge.clone();
                                                    maint_rows.get().into_iter().find(|r| r.node == n).and_then(|r| {
                                                        let moved = r.maintenance.as_ref().map(|m| m.origins.len()).unwrap_or(0);
                                                        crate::api::maintenance_badge(&r).map(|b| (b, moved))
                                                    }).map(|(b, moved)| view! {
                                                        <a class="node-maint-badge ml-2 px-2 py-1 text-xs font-medium rounded bg-yellow-100 text-yellow-800"
                                                            href=format!("/ha/maintenance?node={n}") data-state=b>
                                                            {if moved > 0 { format!("{b} ({moved} moved away)") } else { b.to_string() }}
                                                        </a>
                                                    })
                                                };
                                                let in_maint = create_memo(move |_| {
                                                    let n = name_attr.clone();
                                                    maint_rows.get().into_iter().find(|r| r.node == n).and_then(|r| r.maintenance).is_some_and(|m| m.enabled)
                                                });
                                                view! {
                                                    <tr>
                                                        <td class="px-6 py-4 whitespace-nowrap">
                                                            <div class="text-sm font-medium text-gray-900">
                                                                {node.name.clone()}
                                                                {node.is_local.then(|| view! {
                                                                    <span class="ml-2 text-xs text-blue-600">"(this node)"</span>
                                                                })}
                                                            </div>
                                                            <div class="text-sm text-gray-500">{node.ip.clone()}</div>
                                                        </td>
                                                        <td class="px-6 py-4 whitespace-nowrap">
                                                            <span class=format!("px-2 py-1 text-xs font-medium rounded {}", status_color)>
                                                                {node.status.clone()}
                                                            </span>
                                                            {badge}
                                                            {node.status_reason.clone().map(|why| view! {
                                                                <div class="mt-1 text-xs text-gray-500 whitespace-normal max-w-xs">{why}</div>
                                                            })}
                                                        </td>
                                                        <td class="px-6 py-4 whitespace-nowrap">
                                                            <div class="text-sm text-gray-900">
                                                                <div>{node.cpu_cores} " CPU cores"</div>
                                                                <div>{format_memory(node.memory_total)} " RAM"</div>
                                                            </div>
                                                            <div class="text-xs text-gray-700">{node.usage_label()}</div>
                                                            <div class="text-xs text-gray-500">{node.architecture.clone()}</div>
                                                            <div class="text-xs text-gray-500 node-hardware">{node.hardware_label()}</div>
                                                        </td>
                                                        <td class="px-6 py-4 whitespace-nowrap">
                                                            <div class="flex items-center space-x-2">
                                                                <span class="text-sm font-semibold">{node.priority}</span>
                                                                <input
                                                                    type="number"
                                                                    min="0"
                                                                    max=MAX_NODE_WEIGHT.to_string()
                                                                    class="w-24 px-2 py-1 border border-gray-300 rounded"
                                                                    aria-label="Node weight"
                                                                    prop:value=move || weight_input.get()
                                                                    on:input=move |ev| set_weight_input.set(event_target_value(&ev))
                                                                />
                                                                <button
                                                                    class="text-blue-600 hover:text-blue-900 px-2 py-1 rounded hover:bg-blue-50"
                                                                    on:click=move |_| save_weight(name_for_save.clone(), weight_input.get())
                                                                >
                                                                    "Set"
                                                                </button>
                                                            </div>
                                                        </td>
                                                        <td class="px-6 py-4">
                                                            <div class="flex flex-wrap items-center gap-2">
                                                                <select class="node-role px-2 py-1 border border-gray-300 rounded" aria-label="Node role"
                                                                    prop:value=move || role_sig.get()
                                                                    on:change=move |ev| role_sig.set(event_target_value(&ev))>
                                                                    <option value="compute">"compute"</option>
                                                                    <option value="storage">"storage (Ceph OSD + guests)"</option>
                                                                    <option value="witness">"witness (quorum only, no guests)"</option>
                                                                </select>
                                                                <input class="node-labels w-40 px-2 py-1 border border-gray-300 rounded" type="text" aria-label="Node labels" placeholder="nvme, lab"
                                                                    prop:value=move || labels_sig.get()
                                                                    on:input=move |ev| labels_sig.set(event_target_value(&ev))/>
                                                                <input class="node-max-vcpus w-28 px-2 py-1 border border-gray-300 rounded" type="number" min="1" aria-label="Max vCPUs" placeholder="vCPUs"
                                                                    prop:value=move || vcpus_sig.get()
                                                                    on:input=move |ev| vcpus_sig.set(event_target_value(&ev))/>
                                                                <input class="node-max-mem w-28 px-2 py-1 border border-gray-300 rounded" type="number" min="0" step="any" aria-label="Max RAM in GiB" placeholder="GiB"
                                                                    prop:value=move || mem_sig.get()
                                                                    on:input=move |ev| mem_sig.set(event_target_value(&ev))/>
                                                                <input class="node-votes w-28 px-2 py-1 border border-gray-300 rounded" type="number" min="0" max="10" aria-label="Quorum votes" placeholder="1"
                                                                    title="Corosync quorum votes: empty = 1, 0 = never counts toward quorum"
                                                                    prop:value=move || votes_sig.get()
                                                                    on:input=move |ev| votes_sig.set(event_target_value(&ev))/>
                                                                <button class="node-caps-save text-blue-600 hover:text-blue-900 px-2 py-1 rounded hover:bg-blue-50"
                                                                    on:click=move |_| save_caps(name_for_caps.clone(), (role_sig.get(), labels_sig.get(), vcpus_sig.get(), mem_sig.get(), votes_sig.get()))>
                                                                    "Save"
                                                                </button>
                                                            </div>
                                                        </td>
                                                        <td class="px-6 py-4 whitespace-nowrap">
                                                            <button class="node-maint-toggle text-yellow-700 hover:text-yellow-900 px-2 py-1 rounded hover:bg-yellow-50"
                                                                data-node=name_for_maint.clone()
                                                                on:click=move |_| maint_open.set(Some(name_for_maint.clone()))>
                                                                {move || if in_maint.get() { "Exit maintenance..." } else { "Enter maintenance..." }}
                                                            </button>
                                                            {if is_local {
                                                                view! { <span class="text-xs text-gray-400" title="The node you are connected to cannot be removed">"this node"</span> }.into_view()
                                                            } else {
                                                                view! {
                                                                    <button
                                                                        class="text-red-600 hover:text-red-900 px-2 py-1 rounded hover:bg-red-50"
                                                                        on:click=move |_| remove_node(name_for_remove.clone())
                                                                    >
                                                                        "Remove"
                                                                    </button>
                                                                }.into_view()
                                                            }}
                                                        </td>
                                                    </tr>
                                                }
                                            }).collect_view()
                                        }
                                    }}
                                </tbody>
                            </table>
                        </div>
                    </div>
                }.into_view()
            }}

            // Maintenance of the member picked in the table (plan preview,
            // Enter / Exit, live progress).
            {move || maint_open.get().map(|n| view! {
                <div class="bg-white rounded-lg shadow p-6 mt-4" id="node-maint-dialog">
                    <button class="btn btn-secondary btn-sm float-right" id="node-maint-close"
                        on:click=move |_| { maint_open.set(None); load_maint(); }>"Close"</button>
                    <NodeMaintenancePanel node=n/>
                </div>
            })}

            // Idle power-down (area 7): read-only view of the planner.
            {move || power_status.get().map(|p| {
                let candidates = p.power_down.clone();
                let summary = if candidates.is_empty() {
                    "No node can be powered down right now.".to_string()
                } else {
                    format!("Can be powered down now: {}", candidates.join(", "))
                };
                view! {
                    <div id="power-panel" class="bg-white rounded-lg shadow overflow-hidden mt-6">
                        <div class="px-6 py-4 border-b">
                            <h2 class="text-lg font-semibold">"Idle power-down"</h2>
                            <p class="text-sm text-gray-600">
                                {format!(
                                    "Only nodes labelled power-managed are considered; a node is idle below {}% CPU with no guests, and at least {} nodes stay online while quorum holds. A candidate node can be powered off from here (graceful BMC shutdown, asked to confirm).",
                                    p.policy.idle_cpu_percent, p.policy.min_online
                                )}
                            </p>
                            <p id="power-summary" class="text-sm font-medium mt-1">{summary}</p>
                            {move || power_auto.get().map(|a| {
                                let forced = a.forced_by_env;
                                let on = a.enabled;
                                let state = if forced {
                                    "Automatic power-down: on (forced by HORCRUX_IDLE_POWER=1 in this node's environment)".to_string()
                                } else if on {
                                    "Automatic power-down: on (the cluster leader powers off one idle power-managed node at a time)".to_string()
                                } else {
                                    "Automatic power-down: off".to_string()
                                };
                                view! {
                                    <div id="power-auto" class="flex flex-wrap items-center gap-2 mt-2">
                                        <span id="power-auto-state" class="text-sm">{state}</span>
                                        <button id="power-auto-toggle" class="px-3 py-1 bg-blue-600 text-white rounded text-sm"
                                            disabled=forced
                                            on:click=move |_| {
                                                spawn_local(async move {
                                                    match put_power_auto(!on).await {
                                                        Ok(_) => {
                                                            flash(if on { "Automatic power-down switched off on this node".to_string() } else { "Automatic power-down switched on on this node (set it on every node)".to_string() });
                                                            load_cluster_data();
                                                        }
                                                        Err(e) => set_error.set(Some(format!("Failed to change automatic power-down: {}", e))),
                                                    }
                                                });
                                            }>
                                            {if on { "Turn off" } else { "Turn on" }}
                                        </button>
                                    </div>
                                }
                            })}
                        </div>
                        <table class="min-w-full divide-y divide-gray-200">
                            <thead class="bg-gray-50">
                                <tr>
                                    <th class="px-6 py-2 text-left text-xs font-medium text-gray-500 uppercase">"Node"</th>
                                    <th class="px-6 py-2 text-left text-xs font-medium text-gray-500 uppercase">"CPU"</th>
                                    <th class="px-6 py-2 text-left text-xs font-medium text-gray-500 uppercase">"Guests"</th>
                                    <th class="px-6 py-2 text-left text-xs font-medium text-gray-500 uppercase">"Votes"</th>
                                    <th class="px-6 py-2 text-left text-xs font-medium text-gray-500 uppercase">"Wake"</th>
                                    <th class="px-6 py-2 text-left text-xs font-medium text-gray-500 uppercase">"Status"</th>
                                </tr>
                            </thead>
                            <tbody class="divide-y divide-gray-200">
                                {p.nodes.iter().map(|n| {
                                    let cand = candidates.contains(&n.name);
                                    let note = power_node_note(n, cand);
                                    let wake = match &n.wake {
                                        None => "none".to_string(),
                                        Some(serde_json::Value::String(s)) => s.clone(),
                                        Some(_) => "Wake-on-LAN".to_string(),
                                    };
                                    let node_name = n.name.clone();
                                    view! {
                                        <tr class="power-row" data-node=n.name.clone()>
                                            <td class="px-6 py-2 text-sm font-medium">{n.name.clone()}</td>
                                            <td class="px-6 py-2 text-sm">{format!("{:.0}%", n.cpu_percent)}</td>
                                            <td class="px-6 py-2 text-sm">{n.running_guests}</td>
                                            <td class="px-6 py-2 text-sm">{n.votes}</td>
                                            <td class="px-6 py-2 text-sm">{wake}</td>
                                            <td class="px-6 py-2 text-sm power-note">
                                                {note}
                                                {cand.then(|| view! {
                                                    <button
                                                        class="power-off-btn ml-3 px-2 py-1 bg-red-600 text-white rounded text-xs"
                                                        on:click=move |_| power_off_node(node_name.clone())
                                                    >
                                                        "Power off"
                                                    </button>
                                                })}
                                            </td>
                                        </tr>
                                    }
                                }).collect_view()}
                            </tbody>
                        </table>
                    </div>
                }
            })}

            // Quorum plan (area 3): votes, threshold, qdevice, warnings.
            {move || quorum_plan.get().map(|q| {
                let tie = if q.auto_tie_breaker { "on" } else { "off" };
                let qdev = match &q.qdevice_host {
                    Some(h) => format!("{} (+{} votes)", h, q.qdevice_votes),
                    None => "none (set one below for a 2-node cluster)".to_string(),
                };
                let risk = q.split_brain_risk;
                view! {
                    <div id="quorum-panel" class="bg-white rounded-lg shadow overflow-hidden mt-6">
                        <div class="px-6 py-4 border-b">
                            <h2 class="text-lg font-semibold">"Quorum"</h2>
                            <p id="quorum-summary" class="text-sm font-medium mt-1">
                                {format!(
                                    "{} voting nodes, {} votes in total; quorum needs {}; the cluster survives losing {} votes.",
                                    q.nodes, q.total_votes, q.quorum, q.tolerated_vote_loss
                                )}
                            </p>
                            <p class="text-sm text-gray-600">{format!("auto_tie_breaker: {}; external quorum device: {}", tie, qdev)}</p>
                            <div id="qdevice-form" class="flex flex-wrap items-center gap-2 mt-2">
                                <input id="qdevice-host" type="text" aria-label="Quorum device host" placeholder="qnetd host or IP"
                                    prop:value=move || qdev_host.get()
                                    on:input=move |ev| set_qdev_host.set(event_target_value(&ev))
                                    class="px-3 py-1 border border-gray-300 rounded text-sm" />
                                <select id="qdevice-algo" aria-label="Quorum device algorithm"
                                    on:change=move |ev| set_qdev_algo.set(event_target_value(&ev))
                                    class="px-2 py-1 border border-gray-300 rounded text-sm">
                                    <option value="ffsplit">"ffsplit"</option>
                                    <option value="lms">"lms"</option>
                                </select>
                                <button id="qdevice-save" class="px-3 py-1 bg-blue-600 text-white rounded text-sm"
                                    on:click=move |_| {
                                        let host = qdev_host.get_untracked();
                                        let algo = qdev_algo.get_untracked();
                                        spawn_local(async move {
                                            match put_qdevice(Some((host.trim(), algo.as_str()))).await {
                                                Ok(()) => { flash("Quorum device saved (applies to the next corosync.conf)".to_string()); load_cluster_data(); }
                                                Err(e) => set_error.set(Some(format!("Failed to save quorum device: {}", e))),
                                            }
                                        });
                                    }>"Save"</button>
                                <button id="qdevice-clear" class="px-3 py-1 border border-gray-300 rounded text-sm"
                                    on:click=move |_| {
                                        spawn_local(async move {
                                            match put_qdevice(None).await {
                                                Ok(()) => { flash("Quorum device cleared".to_string()); load_cluster_data(); }
                                                Err(e) => set_error.set(Some(format!("Failed to clear quorum device: {}", e))),
                                            }
                                        });
                                    }>"Clear"</button>
                            </div>
                            {risk.then(|| view! { <p class="text-sm text-red-700 font-medium">"Split-brain risk: an even split leaves no side with quorum."</p> })}
                            {q.warnings.iter().map(|w| view! { <p class="quorum-warning text-sm text-yellow-700">{w.clone()}</p> }).collect_view()}
                        </div>
                    </div>
                }
            })}

            // Network links (area 5): speed, bonds, MTU, background-traffic cap.
            {move || nics_view.get().map(|n| {
                let cap = match n.background_cap_mbps {
                    Some(c) => format!(
                        "Live migration and Ceph recovery are capped at {} ({} MB/s) so they cannot saturate the fastest link.",
                        nic_speed_label(Some(c)),
                        c / 8
                    ),
                    None => "No link speed known: migration and recovery are left unlimited.".to_string(),
                };
                view! {
                    <div id="nic-panel" class="bg-white rounded-lg shadow overflow-hidden mt-6">
                        <div class="px-6 py-4 border-b">
                            <h2 class="text-lg font-semibold">"Network links (this node)"</h2>
                            <p id="nic-cap" class="text-sm text-gray-600 mt-1">{cap}</p>
                        </div>
                        <table class="min-w-full text-sm">
                            <thead>
                                <tr class="text-left text-gray-500">
                                    <th class="px-6 py-2">"Interface"</th>
                                    <th class="px-6 py-2">"Speed"</th>
                                    <th class="px-6 py-2">"State"</th>
                                    <th class="px-6 py-2">"Detail"</th>
                                </tr>
                            </thead>
                            <tbody>
                                {n.nics.iter().map(|nic| view! {
                                    <tr class="nic-row border-t">
                                        <td class="px-6 py-2 font-medium">{nic.name.clone()}</td>
                                        <td class="px-6 py-2">{nic_speed_label(nic.speed_mbps)}</td>
                                        <td class="px-6 py-2">{if nic.up { "up" } else { "down" }}</td>
                                        <td class="px-6 py-2 text-gray-600">{nic_detail(nic)}</td>
                                    </tr>
                                }).collect_view()}
                            </tbody>
                        </table>
                        <div class="px-6 py-3">
                            {n.warnings.iter().map(|w| view! { <p class="nic-warning text-sm text-yellow-700">{w.clone()}</p> }).collect_view()}
                            {n.peer_warnings.iter().map(|w| view! { <p class="nic-peer-warning text-sm text-yellow-700">{w.clone()}</p> }).collect_view()}
                        </div>
                    </div>
                }
            })}

            // CPU compatibility groups (area 1): per-node group and cluster baseline.
            {move || cpu_groups.get().map(|g| {
                let note = cpu_baseline_note(&g);
                view! {
                    <div id="cpu-group-panel" class="bg-white rounded-lg shadow overflow-hidden mt-6">
                        <div class="px-6 py-4 border-b">
                            <h2 class="text-lg font-semibold">"CPU compatibility groups"</h2>
                            <p id="cpu-baseline" class="text-sm text-gray-600 mt-1">{note}</p>
                        </div>
                        <table class="min-w-full text-sm">
                            <thead>
                                <tr class="text-left text-gray-500">
                                    <th class="px-6 py-2">"Node"</th>
                                    <th class="px-6 py-2">"CPU group"</th>
                                </tr>
                            </thead>
                            <tbody>
                                {g.nodes.iter().map(|(n, grp)| view! {
                                    <tr class="cpu-group-row border-t">
                                        <td class="px-6 py-2 font-medium">{n.clone()}</td>
                                        <td class="px-6 py-2">{grp.clone()}</td>
                                    </tr>
                                }).collect_view()}
                            </tbody>
                        </table>
                        <div class="px-6 py-3">
                            {g.warnings.iter().map(|w| view! { <p class="cpu-group-warning text-sm text-yellow-700">{w.clone()}</p> }).collect_view()}
                        </div>
                    </div>
                }
            })}

            // Add Node Modal
            {move || show_add_node_modal.get().then(|| view! {
                <div class="fixed inset-0 bg-black bg-opacity-50 flex items-center justify-center z-50 p-4">
                    <div class="bg-white rounded-lg w-full max-w-lg">
                        <div class="p-6 border-b border-gray-200">
                            <h2 class="text-xl font-semibold">"Add Cluster Node"</h2>
                        </div>
                        <div class="p-6 space-y-4">
                            <div class="grid grid-cols-1 md:grid-cols-2 gap-4">
                                <div>
                                    <label class="block text-sm font-medium text-gray-700 mb-1">"Node Name"</label>
                                    <input
                                        type="text"
                                        placeholder="node-02"
                                        prop:value=move || node_name.get()
                                        on:input=move |ev| set_node_name.set(event_target_value(&ev))
                                        class="w-full px-3 py-2 border border-gray-300 rounded-lg"
                                    />
                                </div>
                                <div>
                                    <label class="block text-sm font-medium text-gray-700 mb-1">"IP Address"</label>
                                    <input
                                        type="text"
                                        placeholder="192.168.1.100"
                                        prop:value=move || node_address.get()
                                        on:input=move |ev| set_node_address.set(event_target_value(&ev))
                                        class="w-full px-3 py-2 border border-gray-300 rounded-lg"
                                    />
                                </div>
                            </div>
                            <div class="grid grid-cols-1 md:grid-cols-2 gap-4">
                                <div>
                                    <label class="block text-sm font-medium text-gray-700 mb-1">"Architecture"</label>
                                    <select
                                        on:change=move |ev| set_node_architecture.set(event_target_value(&ev))
                                        class="w-full px-3 py-2 border border-gray-300 rounded-lg"
                                    >
                                        <option value="" selected=move || node_architecture.get().is_empty()>"Unknown"</option>
                                        <option value="x86_64">"x86_64"</option>
                                        <option value="aarch64">"ARM64 (aarch64)"</option>
                                        <option value="riscv64">"RISC-V 64"</option>
                                        <option value="ppc64le">"POWER (ppc64le)"</option>
                                    </select>
                                </div>
                                <div>
                                    <label class="block text-sm font-medium text-gray-700 mb-1">"Weight (0-1000)"</label>
                                    <input
                                        type="number"
                                        min="0"
                                        max=MAX_NODE_WEIGHT.to_string()
                                        prop:value=move || node_weight.get()
                                        on:input=move |ev| set_node_weight.set(event_target_value(&ev))
                                        class="w-full px-3 py-2 border border-gray-300 rounded-lg"
                                    />
                                </div>
                            </div>
                        </div>
                        <div class="p-6 border-t border-gray-200 flex justify-end space-x-3">
                            <button
                                on:click=move |_| set_show_add_node_modal.set(false)
                                class="px-4 py-2 text-gray-700 border border-gray-300 rounded-lg hover:bg-gray-50"
                            >
                                "Cancel"
                            </button>
                            <button
                                on:click=move |_| add_node()
                                class="px-4 py-2 bg-blue-500 text-white rounded-lg hover:bg-blue-600"
                                disabled=move || node_name.get().trim().is_empty() || node_address.get().trim().is_empty()
                            >
                                "Add Node"
                            </button>
                        </div>
                    </div>
                </div>
            })}

            // Node Finder Modal
            {move || show_node_finder_modal.get().then(|| view! {
                <div class="fixed inset-0 bg-black bg-opacity-50 flex items-center justify-center z-50 p-4">
                    <div class="bg-white rounded-lg w-full max-w-lg">
                        <div class="p-6 border-b border-gray-200">
                            <h2 class="text-xl font-semibold">"Find Best Node for VM"</h2>
                        </div>
                        <div class="p-6 space-y-4">
                            <div>
                                <label class="block text-sm font-medium text-gray-700 mb-1">"Select VM"</label>
                                <select
                                    on:change=move |ev| set_selected_vm_id.set(event_target_value(&ev))
                                    class="w-full px-3 py-2 border border-gray-300 rounded-lg"
                                >
                                    <option value="">"Select a VM..."</option>
                                    {vms.get().into_iter().map(|vm| {
                                        let display = format!(
                                            "{} ({}, {} vCPU, {} MB)",
                                            vm.name,
                                            vm_arch_string(&vm),
                                            vm.cpus,
                                            vm.memory
                                        );
                                        view! { <option value=vm.id.clone()>{display}</option> }
                                    }).collect_view()}
                                </select>
                            </div>
                            <div>
                                <label class="block text-sm font-medium text-gray-700 mb-1">
                                    "Minimum node weight (optional)"
                                </label>
                                <input
                                    type="number"
                                    min="0"
                                    max=MAX_NODE_WEIGHT.to_string()
                                    placeholder="any"
                                    prop:value=move || min_weight.get()
                                    on:input=move |ev| set_min_weight.set(event_target_value(&ev))
                                    class="w-full px-3 py-2 border border-gray-300 rounded-lg"
                                />
                            </div>
                            <button
                                on:click=move |_| find_best_node()
                                class="w-full bg-purple-500 hover:bg-purple-600 text-white px-4 py-2 rounded-lg"
                                disabled=move || selected_vm_id.get().is_empty()
                            >
                                "Find Best Node"
                            </button>
                            {move || recommended_node.get().map(|node| view! {
                                <div class="border border-gray-200 rounded-lg p-4 bg-green-50">
                                    <p class="text-sm text-gray-700">"Recommended node:"</p>
                                    <h4 class="font-medium text-gray-900">{node}</h4>
                                </div>
                            })}
                        </div>
                        <div class="p-6 border-t border-gray-200 flex justify-end space-x-3">
                            <button
                                on:click=move |_| {
                                    set_show_node_finder_modal.set(false);
                                    set_recommended_node.set(None);
                                    set_selected_vm_id.set(String::new());
                                    set_min_weight.set(String::new());
                                }
                                class="px-4 py-2 text-gray-700 border border-gray-300 rounded-lg hover:bg-gray-50"
                            >
                                "Close"
                            </button>
                        </div>
                    </div>
                </div>
            })}
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_memory_treats_api_value_as_bytes() {
        assert_eq!(format_memory(8 * 1024 * 1024 * 1024), "8.0 GB");
        assert_eq!(format_memory(512 * 1024 * 1024), "512 MB");
        assert_eq!(format_memory(0), "0 MB");
    }

    #[test]
    fn caps_form_builds_body_and_clears_plain_compute() {
        let c = parse_caps_form("witness", "lab, old-hw nvme", "4", "30", "0")
            .unwrap()
            .unwrap();
        assert_eq!(c.role, "witness");
        assert_eq!(c.labels, vec!["lab", "old-hw", "nvme"]);
        assert_eq!(c.max_guest_vcpus, Some(4));
        assert_eq!(c.max_guest_memory, Some(30 * 1024 * 1024 * 1024));
        assert_eq!(c.quorum_votes, Some(0));
        assert!(parse_caps_form("compute", "", "", "", "11").is_err());
        assert!(parse_caps_form("compute", "", "", "", "x").is_err());
        assert!(parse_caps_form("compute", "", "", "", "3")
            .unwrap()
            .is_some());
        assert_eq!(parse_caps_form("compute", " ", "", "", "").unwrap(), None);
        assert!(parse_caps_form("storage", "", "", "", "")
            .unwrap()
            .is_some());
        assert!(parse_caps_form("boss", "", "", "", "").is_err());
        assert!(parse_caps_form("compute", "", "0", "", "").is_err());
        assert!(parse_caps_form("compute", "", "", "-1", "").is_err());
        assert!(parse_caps_form("compute", &"x".repeat(64), "", "", "").is_err());
    }

    #[test]
    fn nic_labels_cover_every_supported_speed() {
        assert_eq!(nic_speed_label(None), "link down / unknown");
        assert_eq!(nic_speed_label(Some(100)), "100 Mb/s");
        assert_eq!(nic_speed_label(Some(1_000)), "1 GbE");
        assert_eq!(nic_speed_label(Some(2_500)), "2.5 GbE");
        assert_eq!(nic_speed_label(Some(20_000)), "20 GbE");
        assert_eq!(nic_speed_label(Some(100_000)), "100 GbE");
    }

    #[test]
    fn nic_detail_names_bond_members_mtu_driver_and_vfs() {
        let n = NicView {
            name: "bond0".into(),
            speed_mbps: Some(20_000),
            mtu: 9000,
            up: true,
            driver: Some("ixgbe".into()),
            is_bond: true,
            bond_mode: Some("802.3ad".into()),
            slaves: vec!["enp1s0f0".into(), "enp1s0f1".into()],
            sriov_vfs: 4,
        };
        assert_eq!(
            nic_detail(&n),
            "802.3ad of enp1s0f0+enp1s0f1, MTU 9000, driver ixgbe, 4 SR-IOV VFs"
        );
        let plain = NicView {
            is_bond: false,
            slaves: vec![],
            driver: None,
            sriov_vfs: 0,
            ..n
        };
        assert_eq!(nic_detail(&plain), "MTU 9000");
    }

    #[test]
    fn cpu_baseline_note_covers_each_case() {
        let mut g = CpuGroupsView {
            nodes: vec![],
            mixed_vendors: false,
            common_baseline: Some("amd-v3".into()),
            recommended_cpu_model: Some("x86-64-v3".into()),
            warnings: vec![],
        };
        assert!(cpu_baseline_note(&g).contains("x86-64-v3"));
        g.recommended_cpu_model = None;
        assert!(cpu_baseline_note(&g).contains("host CPU"));
        g.common_baseline = None;
        g.mixed_vendors = true;
        assert!(cpu_baseline_note(&g).contains("inside one vendor"));
        g.common_baseline = Some("generic-v1".into());
        g.recommended_cpu_model = Some("qemu64".into());
        assert!(cpu_baseline_note(&g).contains("qemu64"));
        g.common_baseline = None;
        g.mixed_vendors = false;
        assert!(cpu_baseline_note(&g).contains("No node"));
    }

    #[test]
    fn parse_weight_enforces_range() {
        assert_eq!(parse_weight("0"), Ok(0));
        assert_eq!(parse_weight(" 300 "), Ok(300));
        assert_eq!(parse_weight("1000"), Ok(1000));
        assert!(parse_weight("1001").is_err());
        assert!(parse_weight("-1").is_err());
        assert!(parse_weight("abc").is_err());
    }

    #[test]
    fn power_note_explains_each_state() {
        use crate::api::PowerNodeStatus;
        let mut n = PowerNodeStatus {
            name: "a".into(),
            labels: vec![],
            powered_on: true,
            running_guests: 0,
            cpu_percent: 1.0,
            hosts_osds: false,
            pinned: false,
            votes: 1,
            wake: None,
        };
        assert_eq!(power_node_note(&n, true), "idle: can be powered down");
        assert!(power_node_note(&n, false).contains("not opted in"));
        n.labels.push("power-managed".into());
        n.running_guests = 2;
        assert_eq!(power_node_note(&n, false), "2 running guest(s)");
        n.hosts_osds = true;
        assert_eq!(power_node_note(&n, false), "hosts Ceph OSDs");
        n.pinned = true;
        assert!(power_node_note(&n, false).contains("pinned"));
        n.powered_on = false;
        assert_eq!(power_node_note(&n, false), "powered off");
    }
}
