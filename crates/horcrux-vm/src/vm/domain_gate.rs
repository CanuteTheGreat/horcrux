//! Where the VM start path asks the domain module for permission. Both calls
//! are no-ops (one atomic load) on a host that has no domain.
use super::VmManager;
use crate::db::config_store::ConfigStore;
use horcrux_common::{Error, Result};

impl VmManager {
    /// Fold the database's write-ahead log into the file after a disposable domain was removed (see `Database::scrub`).
    pub async fn scrub_db(&self, full: bool) {
        if let Some(db) = &self.db {
            if let Err(e) = db.scrub(full).await {
                tracing::warn!("{e}");
            }
        }
    }

    /// Point disk `idx` of a domain's VM at `path` (and its LUKS key file, or none). Used by the domain module when
    /// its home volume is converted; nothing else about the VM changes and the VM row is updated, never replaced.
    pub async fn domain_set_disk(
        &self,
        id: &str,
        idx: usize,
        path: &str,
        luks_key_file: Option<String>,
    ) -> Result<()> {
        let mut vms = self.vms.write().await;
        self.hydrate(&mut vms, id).await?;
        let vm = vms
            .get_mut(id)
            .ok_or_else(|| Error::VmNotFound(id.to_string()))?;
        let mut cfg = vm.to_config();
        let d = cfg
            .disks
            .get_mut(idx)
            .ok_or_else(|| Error::NotFound(format!("disk {idx} of {id}")))?;
        if d.path == path && d.luks_key_file == luks_key_file {
            return Ok(());
        }
        d.path = path.to_string();
        d.luks_key_file = luks_key_file;
        *vm = self.qemu.vm_from_config(&cfg);
        if let Some(db) = &self.db {
            db.update_vm(&cfg).await?;
        }
        Ok(())
    }

    pub(super) async fn domain_gate_before(&self, id: &str) -> Result<()> {
        if !crate::domain::guard::any() {
            return Ok(());
        }
        let Some(db) = &self.db else { return Ok(()) };
        let store = ConfigStore::new(db);
        let Some(d) = crate::domain::load(&store, id).await? else {
            return Ok(());
        };
        let key = crate::domain::key().ok_or_else(|| {
            Error::Conflict(
                "domain label key is not loaded; start the domain through its API".into(),
            )
        })?;
        if !key.verify(&d) {
            return Err(Error::Conflict(format!(
                "domain {}: its stored label does not match its signature; refusing to start it",
                d.name
            )));
        }
        if !crate::domain::guard::has_ticket(id) {
            return Err(Error::Conflict(format!(
                "domain {}: start it with POST /api/domains/{id}/start (its root is rebuilt from the template there)",
                d.name
            )));
        }
        let vm = self.get_vm(id).await?;
        crate::domain::guard::check_config(&d, &vm.hardware)
    }

    /// After QEMU is up: a domain without a network must really have none.
    /// Reads the running command line and asks QEMU for its NICs; on any
    /// finding the VM is killed.
    pub(super) async fn domain_gate_after(&self, id: &str, disk: &std::path::Path) -> Result<()> {
        if !crate::domain::guard::any() {
            return Ok(());
        }
        let Some(db) = &self.db else { return Ok(()) };
        let Some(d) = crate::domain::load(&ConfigStore::new(db), id).await? else {
            return Ok(());
        };
        if !d.no_network() {
            return Ok(());
        }
        let mut found = vec![];
        let pid = tokio::fs::read_to_string(super::qemu::pidfile(id))
            .await
            .ok();
        match pid.as_deref().and_then(|s| s.trim().parse::<u32>().ok()) {
            Some(pid) => match tokio::fs::read(format!("/proc/{pid}/cmdline")).await {
                Ok(raw) => found.extend(crate::domain::guard::network_paths(
                    &crate::domain::guard::parse_cmdline(&raw),
                )),
                Err(e) => found.push(format!("cannot read QEMU's command line: {e}")),
            },
            None => found.push("QEMU's pidfile is missing".into()),
        }
        let sock = super::display::DisplayRuntime::qmp_socket(disk);
        match super::display::qmp_command(&sock, serde_json::json!({"execute": "query-rx-filter"}))
            .await
        {
            Ok(v) => {
                if v.as_array().is_some_and(|a| !a.is_empty()) {
                    found.push(format!(
                        "QEMU reports {} network card(s)",
                        v.as_array().map_or(0, Vec::len)
                    ));
                }
            }
            Err(e) => found.push(format!("QMP query-rx-filter failed: {e}")),
        }
        if found.is_empty() {
            return Ok(());
        }
        super::migrate::kill_qemu(id).await;
        Err(Error::Conflict(format!(
            "domain {} must have no network but its VM does ({}); it was stopped",
            d.name,
            found.join("; ")
        )))
    }
}
