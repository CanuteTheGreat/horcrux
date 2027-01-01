//! One shared live-data store for the whole v2 shell (tree, dock, top bar, overview, pages).
//!
//! One poll loop, started once by `provide()`, fills signals; every component reads them. Nothing else polls.
//! Cadence: guests, node and tasks every 5 s, pools and alerts every 15 s, host facts and "why it did not start" every
//! 60 s. The loop pauses while the tab is hidden and catches up when it shows again. `kick()` refreshes at once
//! (after an action). `online` turns false after two transport failures in a row and back on the first answer.

use super::tasks::{self, Task};
use crate::api::{self, ActiveAlert, MemoryHeadroom, NodeMetrics, StoragePoolInfo, SystemHealth};
use horcrux_common::VmStatus;
use leptos::*;
use serde::Deserialize;
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Vm,
    Ct,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GState {
    Running,
    Stopped,
    Paused,
    /// Stopped, and the last start or run ended with an error the node recorded.
    Failed,
    Unknown,
}

impl GState {
    pub fn label(self) -> &'static str {
        match self {
            GState::Running => "Running",
            GState::Stopped => "Stopped",
            GState::Paused => "Paused",
            GState::Failed => "Failed to start",
            GState::Unknown => "Unknown",
        }
    }
    pub fn class(self) -> &'static str {
        match self {
            GState::Running => "running",
            GState::Stopped => "stopped",
            GState::Paused => "paused",
            GState::Failed => "failed",
            GState::Unknown => "stopped",
        }
    }
}

/// A VM or container as the shell shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Guest {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    pub state: GState,
    pub cpus: u32,
    /// Configured memory, MiB (0 = no limit known).
    pub mem_mb: u64,
    /// Measured by the node: CPU use as a share of the guest's own vCPUs (0..100) and memory in use in MiB. `None` = not measured.
    pub cpu_cores_pct: Option<f64>,
    pub mem_used_mb: Option<u64>,
    /// Why the last start failed (one line from the node), when it did.
    pub failed: Option<String>,
}

impl Guest {
    pub fn kind_icon(&self) -> &'static str {
        match self.kind {
            Kind::Vm => "vm",
            Kind::Ct => "ct",
        }
    }
}

/// Container runtimes report free-form status text.
pub fn container_state(status: &str) -> GState {
    let s = status.to_ascii_lowercase();
    if s.contains("running") || s.starts_with("up") {
        GState::Running
    } else if s.contains("paus") {
        GState::Paused
    } else if s.is_empty() {
        GState::Unknown
    } else {
        GState::Stopped
    }
}

pub fn vm_state(s: &VmStatus) -> GState {
    match s {
        VmStatus::Running => GState::Running,
        VmStatus::Stopped => GState::Stopped,
        VmStatus::Paused => GState::Paused,
        VmStatus::Unknown => GState::Unknown,
    }
}

#[derive(Deserialize, Clone, Debug)]
struct MetricsWire {
    id: String,
    cpu: CpuWire,
    memory: MemWire,
}
#[derive(Deserialize, Clone, Debug)]
struct CpuWire {
    usage_percent: f64,
}
#[derive(Deserialize, Clone, Debug)]
struct MemWire {
    used_bytes: u64,
}

#[derive(Deserialize)]
struct LastExitWire {
    last_exit: Option<horcrux_common::VmLastExit>,
}

/// Merge the guest lists, measurements and failure notes into one list (pure; tested).
pub fn merge_guests(
    vms: &[horcrux_common::VmConfig],
    cts: &[api::Container],
    vm_use: &HashMap<String, (f64, u64)>,
    ct_use: &HashMap<String, (f64, u64)>,
    failed: &HashMap<String, String>,
) -> Vec<Guest> {
    let mut out = Vec::with_capacity(vms.len() + cts.len());
    for v in vms {
        let mut state = vm_state(&v.status);
        let why = failed.get(&v.id).cloned();
        if state == GState::Stopped && why.is_some() {
            state = GState::Failed;
        }
        let u = vm_use.get(&v.id).filter(|_| state == GState::Running);
        out.push(Guest {
            id: v.id.clone(),
            name: v.name.clone(),
            kind: Kind::Vm,
            state,
            cpus: v.cpus,
            mem_mb: v.memory,
            cpu_cores_pct: u.map(|x| x.0),
            mem_used_mb: u.map(|x| x.1 / (1024 * 1024)),
            failed: why,
        });
    }
    for c in cts {
        let state = container_state(&c.status);
        let u = ct_use
            .get(&c.id)
            .or_else(|| ct_use.get(&c.name))
            .filter(|_| state == GState::Running);
        out.push(Guest {
            id: c.id.clone(),
            name: c.name.clone(),
            kind: Kind::Ct,
            state,
            cpus: c.cpus,
            mem_mb: c.memory,
            cpu_cores_pct: u.map(|x| x.0),
            mem_used_mb: u.map(|x| x.1 / (1024 * 1024)),
            failed: None,
        });
    }
    out
}

#[derive(Clone, Copy)]
pub struct Live {
    /// False after two transport failures in a row (the node does not answer).
    pub online: RwSignal<bool>,
    /// Browser clock (ms) of the last good answer.
    pub last_ok_ms: RwSignal<Option<f64>>,
    pub loaded: RwSignal<bool>,
    pub node: RwSignal<Option<NodeMetrics>>,
    pub memory: RwSignal<Option<MemoryHeadroom>>,
    pub host: RwSignal<Option<SystemHealth>>,
    pub guests: RwSignal<Vec<Guest>>,
    pub pools: RwSignal<Option<Vec<StoragePoolInfo>>>,
    pub tasks: RwSignal<Vec<Task>>,
    pub alerts: RwSignal<Vec<ActiveAlert>>,
    pub kick: RwSignal<u32>,
}

fn visible() -> bool {
    web_sys::window()
        .and_then(|w| w.document())
        .is_none_or(|d| !d.hidden())
}

fn now_ms() -> f64 {
    js_sys::Date::now()
}

impl Live {
    /// Refresh everything now (after an action).
    pub fn refresh(&self) {
        self.kick.update(|k| *k += 1);
    }
    pub fn guest(&self, kind: Kind, id: &str) -> Option<Guest> {
        self.guests
            .with(|g| g.iter().find(|x| x.kind == kind && x.id == id).cloned())
    }
}

/// Create the store and start its loop. Call once, inside the app's reactive owner.
pub fn provide() -> Live {
    let live = Live {
        online: create_rw_signal(true),
        last_ok_ms: create_rw_signal(None),
        loaded: create_rw_signal(false),
        node: create_rw_signal(None),
        memory: create_rw_signal(None),
        host: create_rw_signal(None),
        guests: create_rw_signal(Vec::new()),
        pools: create_rw_signal(None),
        tasks: create_rw_signal(Vec::new()),
        alerts: create_rw_signal(Vec::new()),
        kick: create_rw_signal(0),
    };
    provide_context(live);
    let fails = store_value(0u32);
    let ok = move || {
        fails.set_value(0);
        live.last_ok_ms.set(Some(now_ms()));
        live.online.set(true);
    };
    let bad = move |e: &api::ApiError| {
        if e.message.starts_with("HTTP 401") {
            // the session ended: sign in again and come back to this page
            api::clear_auth_token();
            if let Some(w) = web_sys::window() {
                let _ = w.location().set_href(&crate::pages::login::login_href());
            }
        }
        if api::is_transport_error(&e.message) {
            let count = fails.try_update_value(|f| {
                *f += 1;
                *f
            });
            if count.is_some_and(|n| n >= 2) {
                live.online.set(false);
            }
        }
    };
    let vm_use = store_value(HashMap::<String, (f64, u64)>::new());
    let ct_use = store_value(HashMap::<String, (f64, u64)>::new());
    let failed = store_value(HashMap::<String, String>::new());
    let vms = store_value(Vec::<horcrux_common::VmConfig>::new());
    let cts = store_value(Vec::<api::Container>::new());
    let rebuild = move || {
        if vms.try_with_value(|_| ()).is_none() {
            return;
        }
        let g = vms.with_value(|v| {
            cts.with_value(|c| {
                vm_use.with_value(|vu| {
                    ct_use.with_value(|cu| failed.with_value(|f| merge_guests(v, c, vu, cu, f)))
                })
            })
        });
        if live.guests.with_untracked(|old| *old != g) {
            live.guests.set(g);
        }
    };

    let alive = store_value(true);
    on_cleanup(move || alive.set_value(false));

    spawn_local(async move {
        let mut n: u64 = 0;
        let mut seen_kick = 0u32;
        let mut last_run = 0.0f64;
        while alive.try_get_value().unwrap_or(false) {
            let kick = live.kick.get_untracked();
            let due = now_ms() - last_run >= 5000.0 || kick != seen_kick;
            if due && (visible() || kick != seen_kick) {
                seen_kick = kick;
                last_run = now_ms();
                let slow15 = n.is_multiple_of(3);
                let slow60 = n.is_multiple_of(12);
                n += 1;
                // node and guests: every tick
                spawn_local(async move {
                    match api::get_node_metrics().await {
                        Ok(m) => {
                            live.node.set(m);
                            ok();
                        }
                        Err(e) => bad(&e),
                    }
                });
                spawn_local(async move {
                    match api::get_memory_headroom().await {
                        Ok(m) => {
                            live.memory.set(Some(m));
                            ok();
                        }
                        Err(e) => bad(&e),
                    }
                });
                spawn_local(async move {
                    match api::get_vms().await {
                        Ok(v) => {
                            vms.set_value(v);
                            ok();
                            rebuild();
                            live.loaded.set(true);
                        }
                        Err(e) => bad(&e),
                    }
                    if let Ok(c) = api::get_containers().await {
                        cts.set_value(c);
                        rebuild();
                    }
                });
                spawn_local(async move {
                    if let Ok(m) = api::fetch_json::<Vec<MetricsWire>>("/monitoring/vms").await {
                        vm_use.set_value(
                            m.into_iter()
                                .map(|x| (x.id, (x.cpu.usage_percent, x.memory.used_bytes)))
                                .collect(),
                        );
                        rebuild();
                    }
                    if let Ok(m) =
                        api::fetch_json::<Vec<MetricsWire>>("/monitoring/containers").await
                    {
                        ct_use.set_value(
                            m.into_iter()
                                .map(|x| (x.id, (x.cpu.usage_percent, x.memory.used_bytes)))
                                .collect(),
                        );
                        rebuild();
                    }
                });
                spawn_local(async move {
                    if let Ok(t) = api::fetch_json::<serde_json::Value>("/tasks").await {
                        let list = tasks::parse_list(&t);
                        if horcrux_ui_base::while_mounted!(live
                            .tasks
                            .try_with_untracked(|old| *old != list))
                        {
                            live.tasks.set(list);
                        }
                    }
                });
                if slow15 {
                    spawn_local(async move {
                        if let Ok(p) = api::get_storage_pools().await {
                            live.pools.set(Some(p));
                        }
                    });
                    spawn_local(async move {
                        if let Ok(a) = api::get_active_alerts().await {
                            live.alerts.set(a);
                        }
                    });
                }
                if slow60 {
                    spawn_local(async move {
                        if let Ok(h) = api::get_system_health().await {
                            live.host.set(Some(h));
                        }
                    });
                    // why a stopped VM did not start (the node keeps QEMU's own error); at most 30 asks
                    spawn_local(async move {
                        if vms.try_with_value(|_| ()).is_none() {
                            return;
                        }
                        let stopped: Vec<String> = vms.with_value(|v| {
                            v.iter()
                                .filter(|x| matches!(x.status, VmStatus::Stopped))
                                .take(30)
                                .map(|x| x.id.clone())
                                .collect()
                        });
                        let mut map = HashMap::new();
                        for id in stopped {
                            if let Ok(r) =
                                api::fetch_json::<LastExitWire>(&format!("/vms/{id}/last-exit"))
                                    .await
                            {
                                if let Some(x) = r.last_exit {
                                    map.insert(id, x.reason);
                                }
                            }
                        }
                        failed.set_value(map);
                        rebuild();
                    });
                }
            }
            gloo_timers::future::TimeoutFuture::new(500).await;
        }
    });
    live
}

pub fn use_live() -> Live {
    use_context::<Live>().expect("ui2::live::provide() must run first")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vm(id: &str, st: VmStatus) -> horcrux_common::VmConfig {
        serde_json::from_value(serde_json::json!({
            "id": id, "name": format!("vm-{id}"), "hypervisor": "qemu", "memory": 2048, "cpus": 2, "disk_size": 10,
            "status": match st { VmStatus::Running => "running", VmStatus::Stopped => "stopped", VmStatus::Paused => "paused", VmStatus::Unknown => "unknown" },
        }))
        .unwrap()
    }

    #[test]
    fn stopped_vm_with_a_recorded_error_is_failed() {
        let mut why = HashMap::new();
        why.insert("2".to_string(), "disk image missing".to_string());
        let mut vu = HashMap::new();
        vu.insert("1".to_string(), (150.0, 512 * 1024 * 1024u64));
        let g = merge_guests(
            &[
                vm("1", VmStatus::Running),
                vm("2", VmStatus::Stopped),
                vm("3", VmStatus::Stopped),
            ],
            &[],
            &vu,
            &HashMap::new(),
            &why,
        );
        assert_eq!(g[0].state, GState::Running);
        assert_eq!(g[0].cpu_cores_pct, Some(150.0));
        assert_eq!(g[0].mem_used_mb, Some(512));
        assert_eq!(g[1].state, GState::Failed);
        assert_eq!(g[1].failed.as_deref(), Some("disk image missing"));
        assert_eq!(g[2].state, GState::Stopped);
        assert_eq!(g[2].cpu_cores_pct, None, "not measured when not running");
    }

    #[test]
    fn container_status_text() {
        assert_eq!(container_state("running"), GState::Running);
        assert_eq!(container_state("Up 3 hours"), GState::Running);
        assert_eq!(container_state("exited (0)"), GState::Stopped);
        assert_eq!(container_state("paused"), GState::Paused);
        assert_eq!(container_state(""), GState::Unknown);
    }
}
