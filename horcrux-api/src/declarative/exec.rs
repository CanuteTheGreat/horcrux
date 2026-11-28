//! Reading the live state and carrying a plan out. Everything goes through
//! the same managers and handlers the HTTP API uses, so apply has exactly
//! the validation and side effects of the individual calls.
use super::{plan, pool_type, to_disk, Action, Change, Live, Plan, Spec};
use crate::api::sdn_zones as sdn;
use crate::AppState;
use axum::extract::{Path, State};
use axum::Json;
use horcrux_common::{VmConfig, VmStatus};
use serde::Serialize;
use std::sync::Arc;

/// One apply at a time on a node.
static APPLY_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub async fn gather(state: &Arc<AppState>) -> Live {
    let ceph = crate::api::ceph_install::catalog(
        &crate::api::system_admin::sysroot(),
        crate::api::system_admin::portage_tree::portage_arch(),
    );
    Live {
        pools: state.storage_manager.list_pools().await,
        zones: sdn::list_zones(State(state.clone())).await.0,
        vnets: sdn::list_vnets(State(state.clone())).await.0,
        subnets: sdn::list_subnets(State(state.clone())).await.0,
        vms: state.vm_manager.list_vms().await,
        console: crate::console::hxc_settings::get(),
        remote_play: crate::api::remote_play::load_settings(state).await,
        security: crate::api::security::load_settings(state).await,
        logs: crate::api::system_admin::logs::load_settings(state).await,
        guest_secrets: guest_secret_meta(state).await,
        provisioning: provisioning_by_name(state).await,
        matchers: matchers_by_name().await,
        channel_names: match crate::api::notifications::store() {
            Some(s) => s.channel_names().await.into_iter().map(|c| c.1).collect(),
            None => Vec::new(),
        },
        power_node: crate::api::guest_state::policy::load_node(state).await,
        power_vms: power_vms(state).await,
        #[cfg(feature = "san")]
        san: crate::api::san::live_spec(state).await,
        #[cfg(not(feature = "san"))]
        san: Default::default(),
        #[cfg(feature = "backup")]
        backup_jobs: state.backup_manager.list_jobs().await.unwrap_or_default(),
        #[cfg(not(feature = "backup"))]
        backup_jobs: Vec::new(),
        management_network: tokio::fs::read_to_string(&state.config.management_network.record_path)
            .await
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok()),
        kernel_line: crate::api::system_admin::kernel_line::load().line,
        ceph_major: ceph.installed_major,
        ceph_pinned: ceph.pinned,
        ceph_available: ceph.releases.iter().map(|r| r.major).collect(),
        web: {
            let cfg = crate::config::HorcruxConfig::load();
            crate::web_settings::WebSettings::from(&cfg.server)
        },
        ..maintenance_live(state).await
    }
}

/// The cluster's and every member's maintenance (USE=cluster).
#[cfg(feature = "cluster")]
async fn maintenance_live(state: &Arc<AppState>) -> Live {
    use super::{ClusterMaintenanceSpec, NodeMaintenanceSpec};
    let view = crate::api::drain::cluster_maintenance(state).await;
    let mut live = Live {
        cluster_maintenance: Some(ClusterMaintenanceSpec {
            return_policy: view.settings.return_policy,
        }),
        ..Default::default()
    };
    for row in view.nodes {
        match row.maintenance {
            Some(m) => {
                live.node_maintenance.insert(
                    row.node,
                    NodeMaintenanceSpec {
                        enabled: m.m.enabled,
                        return_policy: m.m.return_policy,
                    },
                );
            }
            None => {
                live.nodes_unreachable.insert(row.node);
            }
        }
    }
    live
}

#[cfg(not(feature = "cluster"))]
async fn maintenance_live(_state: &Arc<AppState>) -> Live {
    Live::default()
}

async fn guest_secret_meta(
    state: &Arc<AppState>,
) -> Vec<horcrux_common::guest_secrets::GuestSecretMeta> {
    match crate::api::security::guest_secrets::Vault::open(state).await {
        Ok(v) => v.list().await.unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

/// Stored provisioning (references only) by VM name.
async fn provisioning_by_name(
    state: &Arc<AppState>,
) -> std::collections::BTreeMap<String, horcrux_common::guest_secrets::GuestProvisioning> {
    let mut out = std::collections::BTreeMap::new();
    let Ok(v) = crate::api::security::guest_secrets::Vault::open(state).await else {
        return out;
    };
    let vms = state.vm_manager.list_vms().await;
    for (id, p) in v.all_provisioning().await.unwrap_or_default() {
        if let Some(vm) = vms.iter().find(|x| x.id == id) {
            out.insert(vm.name.clone(), p);
        }
    }
    out
}

/// Live matchers with their targets as channel names (the spec's form).
async fn matchers_by_name() -> Vec<horcrux_common::notify::Matcher> {
    let Some(store) = crate::api::notifications::store() else {
        return Vec::new();
    };
    let names = store.channel_names().await;
    store
        .list_matchers()
        .await
        .into_iter()
        .map(|mut m| {
            m.targets = m
                .targets
                .iter()
                .filter_map(|t| names.iter().find(|c| &c.0 == t).map(|c| c.1.clone()))
                .collect();
            m
        })
        .collect()
}

/// Per-VM power overrides by VM name.
async fn power_vms(
    state: &Arc<AppState>,
) -> std::collections::BTreeMap<String, crate::api::guest_state::GuestOverride> {
    use crate::api::guest_state::{engine::GuestKind, policy};
    let mut out = std::collections::BTreeMap::new();
    for v in state.vm_manager.list_vms().await {
        let o = policy::load_override(state, GuestKind::Vm, &v.id).await;
        if o != Default::default() {
            out.insert(v.name.clone(), o);
        }
    }
    out
}

#[derive(Debug, Clone, Serialize)]
pub struct ChangeResult {
    #[serde(flatten)]
    pub change: Change,
    /// applied | failed | skipped
    pub status: &'static str,
    pub message: String,
}

#[derive(Debug, Serialize)]
pub struct ApplyReport {
    pub ok: bool,
    pub plan: Plan,
    pub results: Vec<ChangeResult>,
}

/// Plan against the live node, then apply. `dry_run` stops after the plan.
/// `Err` = another apply is running.
pub async fn apply(
    state: &Arc<AppState>,
    spec: &Spec,
    prune: bool,
    dry_run: bool,
) -> Result<ApplyReport, String> {
    let _guard = APPLY_LOCK
        .try_lock()
        .map_err(|_| "another apply is already running on this node".to_string())?;
    let live = gather(state).await;
    let p = plan(spec, &live, prune);
    let mut results = Vec::new();
    if dry_run {
        return Ok(ApplyReport {
            ok: p.errors.is_empty() && !p.changes.iter().any(|c| c.action == Action::Blocked),
            plan: p,
            results,
        });
    }
    if !p.errors.is_empty() {
        return Ok(ApplyReport {
            ok: false,
            plan: p,
            results,
        });
    }
    let mut ok = true;
    for c in &p.changes {
        let r = run_change(state, spec, &live, c).await;
        let (status, message) = match r {
            Ok(Some(m)) => ("applied", m),
            Ok(None) => ("applied", String::new()),
            Err(e) if c.action == Action::Blocked => ("skipped", e),
            Err(e) => ("failed", e),
        };
        ok &= status == "applied";
        results.push(ChangeResult {
            change: c.clone(),
            status,
            message,
        });
    }
    Ok(ApplyReport {
        ok,
        plan: p,
        results,
    })
}

async fn run_change(
    state: &Arc<AppState>,
    spec: &Spec,
    live: &Live,
    c: &Change,
) -> Result<Option<String>, String> {
    let e = |e: &dyn std::fmt::Debug| format!("{e:?}");
    let api = api_msg;
    match (c.kind.as_str(), c.action) {
        (_, Action::Blocked) => Err(c.details.join("; ")),

        ("system", Action::Update) => {
            use crate::api::system_admin::kernel_line as kl;
            let line = spec
                .system
                .as_ref()
                .and_then(|s| s.kernel_line)
                .ok_or("not in spec")?;
            let st = kl::save(&kl::KernelLineSettings { line, ..kl::load() })?;
            Ok(Some(match (line, st.held_back) {
                (kl::KernelLine::Newest, Some(h)) => format!("kernel line saved; {h}"),
                _ => {
                    "kernel line saved; the kernel arrives with the next update (reboot when ready)"
                        .into()
                }
            }))
        }

        ("ceph", Action::Create | Action::Update) => {
            let c = spec.ceph.as_ref().ok_or("not in spec")?;
            let major = crate::api::ceph_install::parse_release(&c.release)?;
            let upid =
                crate::api::ceph_install::start_packages(major, "declarative").map_err(api)?;
            Ok(Some(format!("package task {upid} started")))
        }

        ("console", Action::Update) => {
            let w = spec.console.clone().ok_or("not in spec")?;
            let saved = crate::console::hxc_settings::set(w)?;
            #[cfg(feature = "qemu")]
            crate::console::hxc::relay::apply_spawn(&saved);
            #[cfg(not(feature = "qemu"))]
            let _ = saved;
            Ok(Some(
                "applies to new console sessions; enabling/disabling the D-Bus display \
                 takes effect at each VM's next start"
                    .into(),
            ))
        }

        #[cfg(feature = "san")]
        (k @ ("san_settings" | "san_target" | "san_lvm" | "san_nvme_target"), a) => {
            let w = spec.san.as_ref().ok_or("not in spec")?;
            crate::api::san::declarative_apply(state, w, k, &c.name, a).await?;
            Ok(Some(
                "replicated to every cluster member and applied on each".into(),
            ))
        }

        #[cfg(feature = "backup")]
        ("backup_job", a) => {
            let id = c.name.clone();
            match a {
                Action::Delete => state.backup_manager.delete_job(&id).await,
                Action::Create | Action::Update => {
                    let job = spec
                        .backup_jobs
                        .iter()
                        .flatten()
                        .find(|j| super::backup_job_id(j) == id)
                        .ok_or("not in spec")?
                        .clone();
                    if a == Action::Create {
                        state.backup_manager.create_job(job).await.map(|_| ())
                    } else {
                        state.backup_manager.update_job(&id, job).await.map(|_| ())
                    }
                }
                _ => return Err(format!("unsupported action {a:?} for a backup job")),
            }
            .map_err(|x| x.to_string())?;
            Ok(None)
        }

        #[cfg(feature = "cluster")]
        ("cluster", Action::Update) => {
            let w = spec.cluster.as_ref().ok_or("not in spec")?;
            crate::api::drain::set_maintenance_settings(
                state,
                &crate::api::drain::MaintenanceSettings {
                    return_policy: w.maintenance.return_policy,
                },
            )
            .await
            .map_err(api)?;
            Ok(None)
        }
        #[cfg(feature = "cluster")]
        ("node_maintenance", Action::Update) => {
            let w = spec
                .nodes
                .as_ref()
                .and_then(|n| n.get(&c.name))
                .and_then(|n| n.maintenance.clone())
                .ok_or("not in spec")?;
            let v = crate::api::drain::set_any_node_maintenance(
                state,
                &c.name,
                crate::api::drain::SetMaintenance {
                    enabled: w.enabled,
                    // already in maintenance: only the return policy changes
                    drain: !live
                        .node_maintenance
                        .get(&c.name)
                        .is_some_and(|l| l.enabled),
                    return_policy: w.return_policy,
                    force: false,
                    requested_by: Some("declarative apply".into()),
                },
            )
            .await
            .map_err(api)?;
            Ok(Some(if w.enabled {
                format!(
                    "{} is in maintenance; its guests are moving to other members",
                    v.node
                )
            } else {
                format!(
                    "{} left maintenance (return policy {})",
                    v.node,
                    w.return_policy
                        .unwrap_or(v.effective_return_policy)
                        .as_str()
                )
            }))
        }
        ("management_network", Action::Update) => {
            let w = spec.management_network.clone().ok_or("not in spec")?;
            crate::api::mgmt_net::run_tool(&state.config.management_network, &w, false)
                .await
                .map_err(|e| format!("{e:?}"))?;
            Ok(Some(
                "written for the node's init system; takes effect at the next boot".into(),
            ))
        }

        ("remote_play", Action::Update) => {
            let w = spec.remote_play.clone().ok_or("not in spec")?;
            crate::api::remote_play::set_settings(state, w).await?;
            Ok(Some(
                "applied at once (listeners, relay and port forwards)".into(),
            ))
        }

        ("security", Action::Update) => {
            let w = spec.security.clone().ok_or("not in spec")?;
            crate::api::security::set_settings(state, w).await?;
            Ok(Some(
                "applied at once; the next scheduled scan and check use it".into(),
            ))
        }

        ("logs", Action::Update) => {
            let w = spec.logs.clone().ok_or("not in spec")?;
            crate::api::system_admin::logs::set_settings(state, w).await?;
            Ok(Some(
                "applied at once (new requests and new live streams)".into(),
            ))
        }

        ("web", Action::Update) => {
            let w = spec.web.clone().ok_or("not in spec")?;
            crate::web_settings::save(&state.config.paths.data_dir, &w)?;
            Ok(Some(
                "stored; the listeners are re-bound at the next horcrux-api restart".into(),
            ))
        }

        ("notification_matcher", Action::Create | Action::Update) => {
            let store = crate::api::notifications::store()
                .ok_or("notification channels are not available on this node")?;
            let mut m = spec
                .notification_matchers
                .iter()
                .flatten()
                .find(|m| m.name == c.name)
                .ok_or("not in spec")?
                .clone();
            let names = store.channel_names().await;
            m.targets = m
                .targets
                .iter()
                .map(|t| {
                    names
                        .iter()
                        .find(|c| &c.1 == t)
                        .map(|c| c.0.clone())
                        .ok_or(format!("no notification channel named '{t}'"))
                })
                .collect::<Result<_, _>>()?;
            let existing = store
                .list_matchers()
                .await
                .into_iter()
                .find(|x| x.name == c.name);
            match existing {
                Some(x) => store.update_matcher(&x.id, m).await,
                None => store.create_matcher(m).await,
            }
            .map(|_| None)
            .map_err(|e| format!("{e:?}"))
        }
        ("notification_matcher", Action::Delete) => {
            let store = crate::api::notifications::store()
                .ok_or("notification channels are not available on this node")?;
            let id = store
                .list_matchers()
                .await
                .into_iter()
                .find(|x| x.name == c.name)
                .map(|x| x.id)
                .ok_or("matcher is already gone")?;
            store
                .delete_matcher(&id)
                .await
                .map_err(|e| format!("{e:?}"))?;
            Ok(None)
        }

        ("storage_pool", Action::Create) => {
            let w = spec
                .storage_pools
                .iter()
                .flatten()
                .find(|p| p.name == c.name)
                .ok_or("not in spec")?;
            let pool = crate::storage::StoragePool {
                id: uuid::Uuid::new_v4().to_string(),
                name: w.name.clone(),
                storage_type: pool_type(&w.storage_type)?,
                path: w.path.clone(),
                available: 0,
                total: 0,
                enabled: w.enabled,
                source: None,
                lvm: None,
            };
            state
                .storage_manager
                .add_pool(pool)
                .await
                .map_err(|x| e(&x))?;
            Ok(None)
        }
        ("storage_pool", Action::Delete) => {
            let id = live
                .pools
                .iter()
                .find(|p| p.name == c.name)
                .map(|p| p.id.clone())
                .ok_or("pool is gone")?;
            state
                .storage_manager
                .remove_pool(&id)
                .await
                .map_err(|x| e(&x))?;
            Ok(None)
        }

        ("zone", Action::Create) | ("zone", Action::Update) => {
            let z = spec
                .networks
                .iter()
                .flat_map(|n| n.zones.iter().flatten())
                .find(|z| z.id == c.name)
                .ok_or("not in spec")?
                .clone();
            if c.action == Action::Create {
                sdn::create_zone(State(state.clone()), Json(z))
                    .await
                    .map(|_| ())
            } else {
                sdn::update_zone(State(state.clone()), Path(c.name.clone()), Json(z))
                    .await
                    .map(|_| ())
            }
            .map_err(api)?;
            Ok(None)
        }
        ("zone", Action::Delete) => {
            let _ = sdn::delete_zone(State(state.clone()), Path(c.name.clone()))
                .await
                .map_err(api)?;
            Ok(None)
        }
        ("vnet", Action::Create) => {
            let v = spec
                .networks
                .iter()
                .flat_map(|n| n.vnets.iter().flatten())
                .find(|v| v.id == c.name)
                .ok_or("not in spec")?
                .clone();
            let _ = sdn::create_vnet(State(state.clone()), Json(v))
                .await
                .map_err(api)?;
            Ok(None)
        }
        ("vnet", Action::Delete) => {
            let _ = sdn::delete_vnet(State(state.clone()), Path(c.name.clone()))
                .await
                .map_err(api)?;
            Ok(None)
        }
        ("subnet", Action::Create) => {
            let s = spec
                .networks
                .iter()
                .flat_map(|n| n.subnets.iter().flatten())
                .find(|s| s.id == c.name)
                .ok_or("not in spec")?
                .clone();
            let _ = sdn::create_subnet(State(state.clone()), Path(s.vnet.clone()), Json(s))
                .await
                .map_err(api)?;
            Ok(None)
        }
        ("subnet", Action::Delete) => {
            let _ = sdn::delete_subnet(State(state.clone()), Path(c.name.clone()))
                .await
                .map_err(api)?;
            Ok(None)
        }

        ("vm", Action::Create) => create_vm(state, spec, &c.name).await.map(Some),
        ("vm", Action::Start) => {
            let id = vm_id(state, spec, &c.name).await?;
            state.vm_manager.start_vm(&id).await.map_err(|x| e(&x))?;
            Ok(None)
        }
        ("vm", Action::Stop) => {
            let id = vm_id(state, spec, &c.name).await?;
            state.vm_manager.stop_vm(&id).await.map_err(|x| e(&x))?;
            Ok(None)
        }
        ("vm", Action::Delete) => {
            let id = live
                .vms
                .iter()
                .find(|v| v.name == c.name)
                .map(|v| v.id.clone())
                .ok_or("VM is gone")?;
            state.vm_manager.delete_vm(&id).await.map_err(|x| e(&x))?;
            if let Err(x) = state
                .firewall_manager
                .remove_guest_rules(crate::firewall::FirewallScope::Vm(id.clone()))
                .await
            {
                return Ok(Some(format!("deleted, but its firewall rules stayed: {x}")));
            }
            Ok(None)
        }
        ("guest_secret", Action::Update) => {
            let d = spec
                .guest_secrets
                .as_ref()
                .and_then(|g| g.secrets.as_ref())
                .and_then(|l| l.iter().find(|x| x.name == c.name))
                .ok_or("not in spec")?;
            let v = crate::api::security::guest_secrets::Vault::open(state)
                .await
                .map_err(|x| e(&x))?;
            v.update(
                "declarative",
                &c.name,
                &horcrux_common::guest_secrets::GuestSecretPut {
                    kind: Some(d.kind),
                    description: Some(d.description.clone()),
                    ..Default::default()
                },
            )
            .await
            .map_err(|x| e(&x))?;
            Ok(None)
        }

        ("vm_provisioning", Action::Update | Action::Delete) => {
            let id = vm_id(state, spec, &c.name).await?;
            let v = crate::api::security::guest_secrets::Vault::open(state)
                .await
                .map_err(|x| e(&x))?;
            if c.action == Action::Delete {
                v.clear_provisioning(&id).await.map_err(|x| e(&x))?;
            } else {
                let w = spec
                    .guest_secrets
                    .as_ref()
                    .and_then(|g| g.provisioning.as_ref())
                    .and_then(|m| m.get(&c.name))
                    .ok_or("not in spec")?;
                v.set_provisioning(&id, w).await.map_err(|x| e(&x))?;
            }
            Ok(None)
        }

        ("guest_power", Action::Update | Action::Delete) => {
            use crate::api::guest_state::{engine::GuestKind, policy};
            let gp = spec.guest_power.as_ref().ok_or("not in spec")?;
            if c.name == super::NODE_POWER {
                policy::save_node(state, &gp.node)
                    .await
                    .map_err(|x| e(&x))?;
                return Ok(None);
            }
            let id = vm_id(state, spec, &c.name).await?;
            let o = if c.action == Action::Delete {
                Default::default()
            } else {
                gp.vms.get(&c.name).cloned().unwrap_or_default()
            };
            policy::save_override(state, GuestKind::Vm, &id, &o)
                .await
                .map_err(|x| e(&x))?;
            Ok(None)
        }
        (k, a) => Err(format!("no executor for {k} {a:?}")),
    }
}

/// The id of the VM called `name` (created earlier in this apply, or live).
async fn vm_id(state: &Arc<AppState>, spec: &Spec, name: &str) -> Result<String, String> {
    if let Some(v) = state
        .vm_manager
        .list_vms()
        .await
        .into_iter()
        .find(|v| v.name == name)
    {
        return Ok(v.id);
    }
    spec.vms
        .iter()
        .flatten()
        .find(|v| v.name == name)
        .map(|v| v.vm_id())
        .ok_or_else(|| format!("VM {name} not found"))
}

async fn create_vm(state: &Arc<AppState>, spec: &Spec, name: &str) -> Result<String, String> {
    let w = spec
        .vms
        .iter()
        .flatten()
        .find(|v| v.name == name)
        .ok_or("not in spec")?;
    if let Some(t) = w.template.as_deref() {
        return create_from_template(state, w, t).await;
    }
    let pools = state.storage_manager.list_pools().await;
    let mut disks = Vec::new();
    for d in &w.disks {
        let id = match d.storage.as_deref() {
            None => None,
            Some(n) => Some(
                pools
                    .iter()
                    .find(|p| p.name == n)
                    .map(|p| p.id.clone())
                    .ok_or_else(|| format!("storage pool {n} does not exist"))?,
            ),
        };
        disks.push(to_disk(d, id));
    }
    let mut cfg = VmConfig {
        id: w.vm_id(),
        name: w.name.clone(),
        hypervisor: w.hypervisor.clone(),
        memory: w.memory,
        cpus: w.cpus,
        disk_size: w.disks.first().map(|d| d.size_gb).unwrap_or(10),
        status: VmStatus::Stopped,
        architecture: w.architecture.clone().unwrap_or_default(),
        disks,
        display: w.display.clone().unwrap_or_default(),
        hardware: w.hardware.clone().unwrap_or_default(),
    };
    let api = api_msg;
    crate::api::storage_volumes::place_vm_disks(state, &mut cfg)
        .await
        .map_err(api)?;
    crate::api::vm_hw::check_host_hardware(state, &cfg.hardware)
        .await
        .map_err(api)?;
    let vm = state
        .vm_manager
        .create_vm_from_image(cfg, w.image.clone())
        .await
        .map_err(|e| format!("{e:?}"))?;
    Ok(format!("id {}", vm.id))
}

/// A VM named by a pentest template: the library creates it (the image must
/// be downloaded already; `security.pentest.prefetch` does that).
async fn create_from_template(
    state: &Arc<AppState>,
    w: &super::VmSpec,
    template: &str,
) -> Result<String, String> {
    use crate::api::security::pentest;
    pentest::image_state(state, template).await?;
    let pools = state.storage_manager.list_pools().await;
    let storage = match w.disks.first().and_then(|d| d.storage.as_deref()) {
        None => String::new(),
        Some(n) => pools
            .iter()
            .find(|p| p.name == n)
            .map(|p| p.id.clone())
            .ok_or_else(|| format!("storage pool {n} does not exist"))?,
    };
    let o = horcrux_common::pentest::CreateOptions {
        name: w.name.clone(),
        id: w.vm_id(),
        network: w.network.clone().unwrap_or_default(),
        cpus: w.cpus,
        memory_mb: w.memory,
        disk_gb: w.disks.first().map(|d| d.size_gb).unwrap_or(0),
        storage,
        start: false,
    };
    let r = pentest::create_from_template(state, template, o)
        .await
        .map_err(api_msg)?;
    Ok(format!("id {} from template {template}", r.vm.id))
}

/// The message inside an `ApiError`.
fn api_msg(e: crate::error::ApiError) -> String {
    use crate::error::ApiError as E;
    match e {
        E::Internal(m)
        | E::NotFound(m)
        | E::Forbidden(m)
        | E::BadRequest(m)
        | E::Conflict(m)
        | E::ValidationError(m)
        | E::ServiceUnavailable(m)
        | E::RateLimited(m) => m,
        other => format!("{other:?}"),
    }
}
