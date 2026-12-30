//! Raw Incus/LXD instances on this host.
//!
//! `GET  /api/vms/incus`        every instance of the host's daemons and
//!                              whether Horcrux manages it
//! `POST /api/vms/incus/adopt`  `{"name": "...", "runtime": "incus"}` takes
//!                              over a VM that was created outside Horcrux
//!
//! Containers are tracked automatically (container reconcile); VMs are
//! adopted on request. Adopting only records the VM: the instance's config
//! (`migration.stateful`, `boot.host_shutdown_action`, root `size.state`)
//! and its running state are left alone. Once adopted, the VM is a normal
//! Horcrux VM: start/stop, console, and `horcrux-guests` save/resume.
use crate::console::lxd::{Backend, InstanceSummary};
use crate::error::ApiError;
use crate::AppState;
use axum::{extract::State, http::StatusCode, routing::get, routing::post, Json, Router};
use horcrux_common::{ContainerRuntime, VmConfig, VmHypervisor};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

pub mod local;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/vms/incus", get(list))
        .route("/api/vms/incus/adopt", post(adopt))
}

/// One instance of a daemon on this host.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct DiscoveredInstance {
    /// "incus" or "lxd"
    pub runtime: String,
    pub name: String,
    /// "virtual-machine" or "container"
    pub kind: String,
    pub status: String,
    pub cpus: u32,
    pub memory_mb: u64,
    pub disk_gb: u64,
    /// Horcrux tracks it (VM id / container id in `id`).
    pub managed: bool,
    pub id: Option<String>,
    pub stateful: bool,
    pub host_shutdown_action: Option<String>,
    pub size_state: Option<String>,
}

fn label(b: Backend) -> &'static str {
    match b {
        Backend::Lxd => "lxd",
        Backend::Incus => "incus",
    }
}

fn backends() -> Vec<Backend> {
    vec![
        #[cfg(feature = "incus")]
        Backend::Incus,
        #[cfg(feature = "lxd")]
        Backend::Lxd,
    ]
}

fn hypervisor(b: Backend) -> VmHypervisor {
    match b {
        Backend::Lxd => VmHypervisor::Lxd,
        Backend::Incus => VmHypervisor::Incus,
    }
}

fn runtime(b: Backend) -> ContainerRuntime {
    match b {
        Backend::Lxd => ContainerRuntime::Lxd,
        Backend::Incus => ContainerRuntime::Incus,
    }
}

/// An instance joined with what Horcrux tracks (`vms`: id/name/hypervisor
/// of its VMs, `cts`: id/name/runtime of its containers).
pub fn join(
    b: Backend,
    i: &InstanceSummary,
    vms: &[VmConfig],
    cts: &[horcrux_common::ContainerConfig],
) -> DiscoveredInstance {
    let id = if i.is_vm() {
        vms.iter()
            .find(|v| v.hypervisor == hypervisor(b) && v.name == i.name)
            .map(|v| v.id.clone())
    } else {
        cts.iter()
            .find(|c| c.runtime == runtime(b) && c.name == i.name)
            .map(|c| c.id.clone())
    };
    DiscoveredInstance {
        runtime: label(b).to_string(),
        name: i.name.clone(),
        kind: i.instance_type.clone(),
        status: i.status.clone(),
        cpus: i.cpus,
        memory_mb: i.memory_mb,
        disk_gb: i.disk_gb,
        managed: id.is_some(),
        id,
        stateful: i.stateful,
        host_shutdown_action: i.host_shutdown_action.clone(),
        size_state: i.size_state.clone(),
    }
}

async fn list(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<DiscoveredInstance>>, ApiError> {
    // Listing containers also tracks the new ones.
    let cts = state.container_manager.list_containers().await;
    let vms = state.vm_manager.list_vms().await;
    let mut out = Vec::new();
    for b in backends() {
        // A daemon that is not installed or not running has no instances.
        let Ok(found) = crate::console::lxd::Client::quick(b).instances().await else {
            continue;
        };
        out.extend(found.iter().map(|i| join(b, i, &vms, &cts)));
    }
    out.sort_by(|a, b| (&a.runtime, &a.name).cmp(&(&b.runtime, &b.name)));
    Ok(Json(out))
}

#[derive(Deserialize, Serialize)]
struct AdoptRequest {
    name: String,
    /// "incus" (default) or "lxd"
    #[serde(default)]
    runtime: Option<String>,
}

async fn adopt(
    State(state): State<Arc<AppState>>,
    Json(req): Json<AdoptRequest>,
) -> Result<(StatusCode, Json<VmConfig>), ApiError> {
    let b = match req.runtime.as_deref().unwrap_or("incus") {
        "incus" if backends().contains(&Backend::Incus) => Backend::Incus,
        "lxd" if backends().contains(&Backend::Lxd) => Backend::Lxd,
        other => {
            return Err(ApiError::ValidationError(format!(
                "runtime {other:?} is not available here (incus or lxd, as compiled in)"
            )))
        }
    };
    // The daemon is reached by its socket (HORCRUX_INCUS_SOCKET, INCUS_SOCKET, the default path), so what
    // matters is that it answers, not that an `incus` command is on PATH.
    if crate::console::lxd::Client::quick(b)
        .instances()
        .await
        .is_err()
    {
        let (name, package) = if b == Backend::Incus {
            ("Incus", "app-containers/incus")
        } else {
            ("LXD", "app-containers/lxd")
        };
        return Err(ApiError::NotAvailable {
            reason: "container-daemon-unreachable",
            message: format!("{name} is not installed or not running on this node, so there is no instance to adopt."),
            hint: format!("Install {package} and start its service, then try again."),
        });
    }
    let vm = state.vm_manager.adopt_instance(b, &req.name).await?;
    Ok((StatusCode::CREATED, Json(vm)))
}

pub const CLI_USAGE: &str =
    "horcrux-api incus <list [--managed]|adopt NAME [incus|lxd]|guest-power>";

/// Discover instances directly, or administer them via the running manager.
pub async fn cli_main(args: &[String]) -> i32 {
    let result = match args {
        [verb] if verb == "list" => return raw_list().await,
        [verb, flag] if verb == "list" && flag == "--managed" => local::list().await,
        [verb] if verb == "guest-power" => local::guest_power().await,
        [verb, name] if verb == "adopt" => local::adopt(name, None).await,
        [verb, name, runtime] if verb == "adopt" => local::adopt(name, Some(runtime)).await,
        _ => {
            eprintln!("usage: {CLI_USAGE}");
            return 2;
        }
    };
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("horcrux-api incus: {e}");
            1
        }
    }
}

async fn raw_list() -> i32 {
    let mut failed = 0;
    for b in backends() {
        let client = crate::console::lxd::Client::quick(b);
        if !client.available() {
            continue;
        }
        match client.instances().await {
            Ok(list) => {
                for i in list {
                    println!(
                        "{}\t{}\t{}\t{}\tcpus={}\tmemory_mb={}\tdisk_gb={}\tmigration.stateful={}\tboot.host_shutdown_action={}\tsize.state={}",
                        label(b),
                        i.name,
                        i.instance_type,
                        i.status,
                        i.cpus,
                        i.memory_mb,
                        i.disk_gb,
                        i.stateful,
                        i.host_shutdown_action.as_deref().unwrap_or("-"),
                        i.size_state.as_deref().unwrap_or("-"),
                    );
                }
            }
            Err(e) => {
                eprintln!("horcrux-api incus list: {}: {e}", label(b));
                failed = 1;
            }
        }
    }
    failed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(name: &str, t: &str) -> InstanceSummary {
        InstanceSummary {
            name: name.into(),
            instance_type: t.into(),
            status: "Running".into(),
            cpus: 2,
            memory_mb: 2048,
            disk_gb: 10,
            created_at: None,
            stateful: true,
            host_shutdown_action: Some("stateful-stop".into()),
            size_state: Some("12GiB".into()),
        }
    }

    #[test]
    fn join_marks_adopted_vms_and_tracked_containers() {
        let s = summary("labvm", "virtual-machine");
        let none = join(Backend::Incus, &s, &[], &[]);
        assert!(!none.managed && none.id.is_none());
        assert_eq!(none.size_state.as_deref(), Some("12GiB"));
        let vm = crate::vm::instances::config_for(Backend::Incus, &s);
        let got = join(Backend::Incus, &s, std::slice::from_ref(&vm), &[]);
        assert!(got.managed);
        assert_eq!(got.id.as_deref(), Some("incus-labvm"));
        // the same name in the other daemon is a different instance
        assert!(!join(Backend::Lxd, &s, std::slice::from_ref(&vm), &[]).managed);
    }
}
