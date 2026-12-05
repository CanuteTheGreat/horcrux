//! VMs that already exist in an LXD/Incus daemon: find them, take them over
//! (record them in Horcrux without touching the instance), and keep their
//! status in line with the daemon.
//!
//! Adoption only writes Horcrux's own record. It never runs a command that
//! changes the instance: its config (`migration.stateful`,
//! `boot.host_shutdown_action`, root `size.state`, limits) and its running
//! state stay as they are.

use super::VmManager;
use crate::console::lxd::{Backend, Client, InstanceSummary};
use horcrux_common::{Error, Result, VmConfig, VmHypervisor, VmStatus};

/// The daemon behind a hypervisor.
pub fn backend_of(h: &VmHypervisor) -> Option<Backend> {
    match h {
        #[cfg(feature = "lxd")]
        VmHypervisor::Lxd => Some(Backend::Lxd),
        #[cfg(feature = "incus")]
        VmHypervisor::Incus => Some(Backend::Incus),
        _ => None,
    }
}

fn hypervisor_of(b: Backend) -> VmHypervisor {
    match b {
        Backend::Lxd => VmHypervisor::Lxd,
        Backend::Incus => VmHypervisor::Incus,
    }
}

/// Horcrux VM id for an instance: letters, digits and hyphens only
/// (`validate_vm_id`), prefixed with the daemon so the same name in LXD and
/// Incus stays apart.
pub fn adopted_id(b: Backend, name: &str) -> String {
    let prefix = match b {
        Backend::Lxd => "lxd",
        Backend::Incus => "incus",
    };
    let clean: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    format!("{prefix}-{}", clean.trim_matches('-'))
}

/// Daemon status word -> VM status.
pub fn status_of(s: &str) -> VmStatus {
    match s.to_ascii_lowercase().as_str() {
        "running" | "starting" | "stopping" | "ready" => VmStatus::Running,
        "frozen" | "paused" => VmStatus::Paused,
        _ => VmStatus::Stopped,
    }
}

/// The VM record for an instance. The size fields only describe the
/// instance (Horcrux never resizes it); unset limits show as 1 CPU / 1 GiB.
pub fn config_for(b: Backend, i: &InstanceSummary) -> VmConfig {
    VmConfig {
        id: adopted_id(b, &i.name),
        name: i.name.clone(),
        hypervisor: hypervisor_of(b),
        memory: if i.memory_mb == 0 { 1024 } else { i.memory_mb },
        cpus: if i.cpus == 0 { 1 } else { i.cpus },
        disk_size: i.disk_gb,
        status: status_of(&i.status),
        architecture: Default::default(),
        disks: Vec::new(),
        display: Default::default(),
        hardware: Default::default(),
    }
}

/// Live status of an LXD/Incus VM from its daemon; None for QEMU VMs and
/// when the daemon can't be asked (the stored status then stands).
pub async fn daemon_status(vm: &VmConfig) -> Option<VmStatus> {
    let backend = backend_of(&vm.hypervisor)?;
    let client = Client::quick(backend);
    if !client.available() {
        return None;
    }
    match client.instance_state(&vm.name).await {
        Ok(s) => Some(status_of(&s.status)),
        // Gone from the daemon: nothing runs.
        Err(Error::NotFound(_)) => Some(VmStatus::Stopped),
        Err(_) => None,
    }
}

impl VmManager {
    /// Every VM-type instance of one daemon (for the discovery list).
    pub async fn daemon_vms(&self, b: Backend) -> Result<Vec<InstanceSummary>> {
        let client = Client::quick(b);
        if !client.available() {
            return Err(Error::System(format!(
                "{} is not running on this host",
                b.label()
            )));
        }
        Ok(client
            .instances()
            .await?
            .into_iter()
            .filter(|i| i.is_vm())
            .collect())
    }

    /// Take over the VM `name` of daemon `b`: record it, change nothing in it.
    pub async fn adopt_instance(&self, b: Backend, name: &str) -> Result<VmConfig> {
        let found = self
            .daemon_vms(b)
            .await?
            .into_iter()
            .find(|i| i.name == name)
            .ok_or_else(|| {
                Error::NotFound(format!(
                    "no {} virtual machine named {name} (containers are tracked automatically)",
                    b.label()
                ))
            })?;
        self.adopt_summary(b, &found).await
    }

    /// `adopt_instance` for an instance that was already listed.
    pub async fn adopt_summary(&self, b: Backend, i: &InstanceSummary) -> Result<VmConfig> {
        if !i.is_vm() {
            return Err(Error::Validation(format!(
                "{} is a container: containers are tracked automatically",
                i.name
            )));
        }
        let config = config_for(b, i);
        crate::validation::validate_vm_id(&config.id)?;
        let mut vms = self.vms.write().await;
        let known_in_db = match &self.db {
            Some(db) => db.get_vm(&config.id).await.is_ok(),
            None => false,
        };
        if vms.contains_key(&config.id) || known_in_db {
            return Err(Error::Conflict(format!(
                "{} is already managed as VM {}",
                i.name, config.id
            )));
        }
        let mut vm = self.qemu.vm_from_config(&config);
        // vm_from_config reads QEMU's pidfile; the daemon's word is the status.
        vm.status = config.status.clone();
        let record = vm.to_config();
        if let Some(db) = &self.db {
            db.create_vm(&record).await?;
        }
        vms.insert(config.id.clone(), vm);
        tracing::info!(
            "adopted {} VM {} as {} (stateful={}, host_shutdown_action={:?}, size.state={:?} kept)",
            b.label(),
            i.name,
            record.id,
            i.stateful,
            i.host_shutdown_action,
            i.size_state
        );
        Ok(record)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vm(name: &str) -> InstanceSummary {
        InstanceSummary {
            name: name.into(),
            instance_type: "virtual-machine".into(),
            status: "Running".into(),
            cpus: 6,
            memory_mb: 10240,
            disk_gb: 40,
            created_at: None,
            stateful: true,
            host_shutdown_action: Some("stateful-stop".into()),
            size_state: Some("12GiB".into()),
        }
    }

    #[test]
    fn ids_are_valid_vm_ids_and_apart_per_daemon() {
        let id = adopted_id(Backend::Incus, "labvm");
        assert_eq!(id, "incus-labvm");
        assert!(crate::validation::validate_vm_id(&id).is_ok());
        assert_ne!(id, adopted_id(Backend::Lxd, "labvm"));
        assert!(crate::validation::validate_vm_id(&adopted_id(Backend::Incus, "a_b.c")).is_ok());
    }

    #[test]
    fn config_mirrors_the_instance() {
        let c = config_for(Backend::Incus, &vm("labvm"));
        assert_eq!(c.hypervisor, VmHypervisor::Incus);
        assert_eq!((c.cpus, c.memory, c.disk_size), (6, 10240, 40));
        assert_eq!(c.status, VmStatus::Running);
        let mut bare = vm("x");
        bare.cpus = 0;
        bare.memory_mb = 0;
        bare.status = "Stopped".into();
        let c = config_for(Backend::Incus, &bare);
        assert_eq!((c.cpus, c.memory, c.status), (1, 1024, VmStatus::Stopped));
    }

    #[test]
    fn daemon_words_map_to_statuses() {
        assert_eq!(status_of("Running"), VmStatus::Running);
        assert_eq!(status_of("Frozen"), VmStatus::Paused);
        assert_eq!(status_of("Stopped"), VmStatus::Stopped);
        assert_eq!(status_of("Error"), VmStatus::Stopped);
    }

    #[tokio::test]
    async fn adopting_twice_conflicts_and_a_container_is_refused() {
        let m = VmManager::new();
        let a = m.adopt_summary(Backend::Incus, &vm("labvm")).await.unwrap();
        assert_eq!(a.id, "incus-labvm");
        assert_eq!(a.status, VmStatus::Running);
        assert_eq!(
            m.get_vm("incus-labvm").await.unwrap().status,
            VmStatus::Running
        );
        assert_eq!(m.get_vm("incus-labvm").await.unwrap().name, "labvm");
        let again = m.adopt_summary(Backend::Incus, &vm("labvm")).await;
        assert!(matches!(again, Err(Error::Conflict(_))));
        let mut ct = vm("box");
        ct.instance_type = "container".into();
        let e = m.adopt_summary(Backend::Incus, &ct).await.unwrap_err();
        assert!(matches!(e, Error::Validation(_)));
    }
}
