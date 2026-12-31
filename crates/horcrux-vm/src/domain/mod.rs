//! Occlumency domains (design section 4): a VM cloned from a read-only
//! template, with a host-signed trust label.
//!
//! Nothing here runs unless an administrator creates a template and a
//! domain: no task, no socket, no unit. The VM start path asks
//! [`guard::any`] (one atomic load) before it looks at domains at all.
pub mod backend;
pub mod gate;
pub mod guard;
pub mod homecrypt;
pub mod label;

use crate::db::config_store::ConfigStore;
use crate::vm::VmManager;
use horcrux_common::domain::*;
use horcrux_common::{Error, Result, VmConfig, VmStatus};
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};
use tokio::sync::{broadcast, Mutex};

pub use backend::Store;
pub use label::Key;

pub const MAX_DOMAINS: usize = 64;

static KEY: RwLock<Option<Key>> = RwLock::new(None);
static EVENTS: OnceLock<broadcast::Sender<DomainEvent>> = OnceLock::new();
static OPS: Mutex<()> = Mutex::const_new(());

/// Key the start path verifies labels with (set once at startup, only when domains exist).
pub fn set_key(k: Key) {
    *KEY.write().unwrap() = Some(k);
}
pub fn key() -> Option<Key> {
    KEY.read().unwrap().clone()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventKind {
    Created,
    Started,
    Stopped,
    Deleted,
    LabelChanged,
}

#[derive(Debug, Clone)]
pub struct DomainEvent {
    pub id: String,
    pub name: String,
    pub class: Class,
    pub trust: Trust,
    pub zone: String,
    pub kind: EventKind,
}

/// Subscribe to domain changes (policy and network lanes). Nothing is sent on a host without domains.
pub fn events() -> broadcast::Receiver<DomainEvent> {
    EVENTS.get_or_init(|| broadcast::channel(64).0).subscribe()
}

fn emit(d: &Domain, kind: EventKind) {
    if let Some(tx) = EVENTS.get() {
        let _ = tx.send(DomainEvent {
            id: d.id.clone(),
            name: d.name.clone(),
            class: d.class,
            trust: d.label.trust,
            zone: d.zone.clone(),
            kind,
        });
    }
}

pub async fn load(store: &ConfigStore, id: &str) -> Result<Option<Domain>> {
    Ok(store
        .load::<Domain>(DOMAIN_KIND)
        .await?
        .into_iter()
        .find(|(k, _)| k == id)
        .map(|(_, d)| d))
}

pub async fn list(store: &ConfigStore) -> Result<Vec<Domain>> {
    store.load_values(DOMAIN_KIND).await
}

pub async fn templates(store: &ConfigStore) -> Result<Vec<Template>> {
    store.load_values(TEMPLATE_KIND).await
}

pub async fn settings(store: &ConfigStore) -> Result<Settings> {
    Ok(store
        .load_values::<Settings>(SETTINGS_KIND)
        .await?
        .into_iter()
        .next()
        .unwrap_or_default())
}

/// The ONLY source the console viewer draws a frame from.
pub async fn label_for_viewer(store: &ConfigStore, vm_id: &str) -> Result<Option<SignedLabel>> {
    // by domain id (a created domain: the VM id is the id) or by the VM it backs (an adopted guest keeps its own id)
    let d = match load(store, vm_id).await? {
        Some(d) => Some(d),
        None => list(store).await?.into_iter().find(|d| d.vm_id == vm_id),
    };
    let Some(d) = d else {
        return Ok(None);
    };
    Ok(Some(match key() {
        Some(k) => k.viewer_label(&d),
        None => Key::from_bytes([0; 32]).viewer_label(&Domain {
            sig: String::new(),
            ..d
        }),
    }))
}

pub struct Service<'a> {
    pub vm: &'a VmManager,
    pub store: ConfigStore,
    pub dir: PathBuf,
    pub key: Key,
}

fn new_id() -> String {
    format!("dom{}", &uuid::Uuid::new_v4().simple().to_string()[..10])
}

fn disk(path: &str, gb: u64) -> horcrux_common::VmDisk {
    serde_json::from_value(serde_json::json!({
        "path": path, "size_gb": gb, "disk_type": "virtio", "cache": ""
    }))
    .expect("static disk json")
}

impl<'a> Service<'a> {
    pub fn new(vm: &'a VmManager, store: ConfigStore, dir: PathBuf, key: Key) -> Self {
        Service {
            vm,
            store,
            dir,
            key,
        }
    }

    async fn backend(&self) -> Result<Store> {
        Ok(Store::new(self.dir.clone(), settings(&self.store).await?))
    }

    async fn template(&self, name: &str) -> Result<Template> {
        templates(&self.store)
            .await?
            .into_iter()
            .find(|t| t.name == name)
            .ok_or_else(|| Error::NotFound(format!("template {name}")))
    }

    // ---- templates -------------------------------------------------------

    pub async fn add_template(&self, req: TemplateSource) -> Result<Template> {
        let _g = OPS.lock().await;
        if !valid_template_name(&req.name) {
            return Err(Error::Validation(
                "template name: lower-case letters, digits, '-', up to 31".into(),
            ));
        }
        if templates(&self.store)
            .await?
            .iter()
            .any(|t| t.name == req.name)
        {
            return Err(Error::Conflict(format!("template {} exists", req.name)));
        }
        let st = self.backend().await?;
        let mut t = Template {
            name: req.name,
            backend: st.settings.backend,
            current: 0,
            versions: vec![],
            dataset: None,
        };
        st.add_version(&mut t, Path::new(&req.source_path)).await?;
        self.store.put(TEMPLATE_KIND, &t.name, &t).await?;
        Ok(t)
    }

    /// A new version becomes current; every domain picks it up at its next start.
    pub async fn update_template(&self, name: &str, req: TemplateUpdate) -> Result<Template> {
        let _g = OPS.lock().await;
        let mut t = self.template(name).await?;
        let mut st = self.backend().await?;
        st.settings.backend = t.backend;
        if t.backend == Backend::Zfs {
            st.settings.dataset = t.dataset.clone().or(st.settings.dataset);
        }
        st.add_version(&mut t, Path::new(&req.source_path)).await?;
        self.store.put(TEMPLATE_KIND, &t.name, &t).await?;
        Ok(t)
    }

    // ---- domains ---------------------------------------------------------

    pub async fn create(&self, req: CreateDomain) -> Result<Domain> {
        let _g = OPS.lock().await;
        // A disposable domain leaves nothing behind, so the name the user typed (it may say what they are doing) is never
        // stored or logged: the domain gets a random one. Audit entries name it by its random id.
        let mut req = req;
        if req.class == Some(Class::Disposable) {
            req.name = format!("disposable-{}", hex::encode(rand::random::<[u8; 3]>()));
        }
        let register_disposable = req.class == Some(Class::Disposable);
        if !valid_name(&req.name) {
            return Err(Error::Validation(
                "domain name: lower-case letters, digits, '-', up to 31".into(),
            ));
        }
        let all = list(&self.store).await?;
        if all.len() >= MAX_DOMAINS {
            return Err(Error::Conflict(format!(
                "at most {MAX_DOMAINS} domains per node"
            )));
        }
        if all.iter().any(|d| d.name == req.name) {
            return Err(Error::Conflict(format!("domain {} exists", req.name)));
        }
        let class = req.class.unwrap_or(Class::Custom);
        let label = req.label.unwrap_or_else(|| class.default_label());
        if !valid_label_text(&label.text) {
            return Err(Error::Validation(
                "label text: 1-24 letters, digits, space, '_' or '-'".into(),
            ));
        }
        let zone = req.zone.unwrap_or_else(|| class.default_zone().to_string());
        if !valid_zone(&zone) {
            return Err(Error::Validation(
                "zone: 'none' or 1 to 8 lower-case letters and digits (the bridge is hxz-<zone>)"
                    .into(),
            ));
        }
        // A vault never gets a network, whatever the request says.
        if class == Class::Vault && zone != ZONE_NONE {
            return Err(Error::Validation(
                "a vault domain has no network: zone must be 'none'".into(),
            ));
        }
        let memory_mb = req.memory_mb.unwrap_or(1024);
        let cpus = req.cpus.unwrap_or(1);
        let home_gb = req.home_gb.unwrap_or(10);
        if !(128..=262_144).contains(&memory_mb)
            || !(1..=128).contains(&cpus)
            || !(1..=4096).contains(&home_gb)
        {
            return Err(Error::Validation(
                "memory_mb 128..262144, cpus 1..128, home_gb 1..4096".into(),
            ));
        }
        let tpl = self.template(&req.template).await?;
        let disposable = class == Class::Disposable;
        let id = new_id();
        if register_disposable {
            // from now on no log line of this process carries its id or name (horcrux_common::redact)
            horcrux_common::redact::register([
                id.clone(),
                req.name.clone(),
                horcrux_common::vm_tap_name(&id, 0),
            ]);
        }
        let cid = all
            .iter()
            .map(|d| d.vsock_cid)
            .max()
            .map_or(FIRST_CID, |m| m + 1);
        let mut d = Domain {
            id: id.clone(),
            name: req.name,
            class,
            label,
            zone,
            template: tpl.name.clone(),
            template_version: tpl.current,
            disposable,
            vm_id: id.clone(),
            memory_mb,
            cpus,
            vsock_cid: cid,
            created_at: chrono::Utc::now().timestamp(),
            home_encryption: Default::default(),
            sig: String::new(),
        };
        self.key.seal(&mut d);

        let st = self.backend().await?;
        let built: Result<VmConfig> = async {
            let root = st.fresh_root(&id, &tpl, tpl.current).await?;
            let size_gb = tpl
                .versions
                .iter()
                .find(|v| v.n == tpl.current)
                .map_or(1, |v| v.size_bytes.div_ceil(1 << 30));
            let mut disks = vec![disk(&root, size_gb)];
            if !disposable {
                disks.push(disk(
                    &st.make_home(&id, tpl.backend, home_gb).await?,
                    home_gb,
                ));
            }
            let mut hardware = horcrux_common::VmHardware {
                guest_agent: true,
                ..Default::default()
            };
            if let Some(bridge) = d.bridge() {
                hardware.nets.push(
                    serde_json::from_value(serde_json::json!({
                        "bridge": bridge,
                        "mac": crate::vm::clone::VmCloneManager::generate_mac_address(),
                    }))
                    .map_err(|e| Error::System(e.to_string()))?,
                );
            }
            let display = horcrux_common::VmDisplay {
                protocol: horcrux_common::DisplayProtocol::None,
                ..Default::default()
            };
            Ok(VmConfig {
                id: id.clone(),
                name: format!("domain {}", d.name),
                hypervisor: horcrux_common::VmHypervisor::Qemu,
                memory: memory_mb,
                cpus,
                disk_size: size_gb,
                status: VmStatus::Stopped,
                architecture: Default::default(),
                disks,
                display,
                hardware,
            })
        }
        .await;
        let cfg = match built {
            Ok(c) => c,
            Err(e) => {
                let _ = st.destroy_domain(&id, tpl.backend).await;
                return Err(e);
            }
        };
        guard::note_domains_exist(true);
        set_key(self.key.clone());
        if let Err(e) = self.vm.import_vm(cfg).await {
            let _ = st.destroy_domain(&id, tpl.backend).await;
            return Err(e);
        }
        if let Err(e) = self.store.put(DOMAIN_KIND, &id, &d).await {
            let _ = self.vm.delete_vm(&id).await;
            let _ = st.destroy_domain(&id, tpl.backend).await;
            return Err(e);
        }
        emit(&d, EventKind::Created);
        Ok(d)
    }

    /// The store and backend a domain's volumes live in.
    async fn store_for(&self, d: &Domain) -> Result<(Store, Backend)> {
        let tpl = self.template(&d.template).await?;
        let mut s = settings(&self.store).await?;
        s.backend = tpl.backend;
        s.dataset = tpl.dataset.clone().or(s.dataset);
        Ok((Store::new(self.dir.clone(), s), tpl.backend))
    }

    /// Make the VM's home disk match the domain record (format, path, key) and, for an encrypted volume, check that the
    /// key opens it. Returns a guard that removes the one-time key file of a `passphrase` domain when dropped.
    async fn prepare_home(
        &self,
        d: &Domain,
        st: &Store,
        backend: Backend,
        passphrase: Option<&str>,
    ) -> Result<Option<homecrypt::RuntimeKey>> {
        if d.disposable {
            return Ok(None);
        }
        let want = if d.home_encryption.is_off() {
            homecrypt::Fmt::Plain
        } else {
            homecrypt::Fmt::Luks
        };
        let path = st.reconcile_home(&d.id, backend, want).await?;
        let (key_file, guard) = match &d.home_encryption {
            HomeEncryption::Off => (None, None),
            HomeEncryption::HostKey { .. } => {
                // the path is ALWAYS derived from the id: the stored record names a path too, but nothing reads or shreds a path
                // that a database row says
                let key_file = st.host_key_path(&d.id).to_string_lossy().into_owned();
                if !Path::new(&key_file).is_file() {
                    return Err(Error::Conflict(format!(
                        "domain {}: the key file of its encrypted home volume is missing ({key_file}); the volume cannot be opened and \
                         nothing was started. Restore the key file from your own copy; without it the home data cannot be read",
                        d.name
                    )));
                }
                (Some(key_file), None)
            }
            HomeEncryption::Passphrase => {
                let Some(pw) = passphrase.filter(|p| homecrypt::valid_passphrase(p)) else {
                    return Err(Error::Conflict(format!(
                        "domain {}: its home volume is encrypted with a passphrase, which is asked when the domain is started \
                         (send it in the start request); it is never asked at boot and the host does not wait for it",
                        d.name
                    )));
                };
                let g = homecrypt::RuntimeKey::write(&d.id, pw)?;
                (Some(g.path().to_string_lossy().into_owned()), Some(g))
            }
        };
        if let Some(k) = &key_file {
            if !Store::luks_opens(&path, Path::new(k)).await {
                return Err(Error::Conflict(format!(
                    "domain {}: the key does not open its encrypted home volume{}; nothing was started",
                    d.name,
                    if guard.is_some() { " (wrong passphrase?)" } else { "" }
                )));
            }
        }
        self.vm.domain_set_disk(&d.id, 1, &path, key_file).await?;
        Ok(guard)
    }

    /// What the owner must read before encryption is switched on (also returned by the API).
    pub async fn home_encryption_info(&self, id: &str) -> Result<HomeEncryptionInfo> {
        let d = self.get(id).await?;
        let (st, backend) = self.store_for(&d).await?;
        let desktop = homecrypt::is_desktop();
        Ok(HomeEncryptionInfo {
            domain_id: d.id.clone(),
            mode: d.home_encryption.mode_name().into(),
            key_file: match &d.home_encryption {
                HomeEncryption::HostKey { .. } => {
                    Some(st.host_key_path(&d.id).to_string_lossy().into_owned())
                }
                _ => None,
            },
            backend,
            desktop,
            passphrase_allowed: desktop,
            host_key_allowed: true,
            key_dir_encrypted: homecrypt::on_encrypted_storage(&st.keys_dir()).await,
            warning: homecrypt::KEY_LOSS_TEXT.to_string(),
            can_convert: !d.disposable,
        })
    }

    /// Convert the home volume of an existing domain to an encrypted one, without losing a byte: the data is copied into a
    /// new LUKS volume next to the old one, the copy is compared with the original, and only then does the record change
    /// and the old volume go. The domain must be stopped.
    pub async fn enable_home_encryption(
        &self,
        id: &str,
        req: EnableHomeEncryption,
    ) -> Result<Domain> {
        let _g = OPS.lock().await;
        let mut d = self.get(id).await?;
        if d.disposable {
            return Err(Error::Validation(
                "a disposable domain has no home volume to encrypt".into(),
            ));
        }
        if !d.home_encryption.is_off() {
            return Err(Error::Conflict(format!(
                "domain {}: its home volume is already encrypted ({})",
                d.name,
                d.home_encryption.mode_name()
            )));
        }
        if !req.acknowledge_key_loss {
            return Err(Error::Validation(format!(
                "acknowledge_key_loss must be true after reading this: {}",
                homecrypt::KEY_LOSS_TEXT
            )));
        }
        self.require_stopped(&d).await?;
        let (st, backend) = self.store_for(&d).await?;
        let cfg = self.vm.get_vm(id).await?;
        let gb =
            cfg.disks.get(1).map(|x| x.size_gb).ok_or_else(|| {
                Error::Conflict(format!("domain {}: it has no home volume", d.name))
            })?;
        let (new_mode, key_path, secret, runtime) = match req.mode.as_str() {
            "host-key" => {
                let p = st.host_key_path(id);
                (
                    HomeEncryption::HostKey {
                        key_file: p.to_string_lossy().into_owned(),
                    },
                    p,
                    homecrypt::new_key(),
                    false,
                )
            }
            "passphrase" => {
                if !homecrypt::is_desktop() {
                    return Err(Error::Validation(
                        "a passphrase asked at start needs a person at a desktop; this host has no desktop. Use mode host-key \
                         (a key on the host that works with nobody present)"
                            .into(),
                    ));
                }
                let pw = req
                    .passphrase
                    .clone()
                    .filter(|p| homecrypt::valid_passphrase(p))
                    .ok_or_else(|| {
                        Error::Validation("passphrase: 8 to 256 characters, no line breaks".into())
                    })?;
                (
                    HomeEncryption::Passphrase,
                    homecrypt::runtime_key_path(&format!("{id}-convert")),
                    pw,
                    true,
                )
            }
            _ => {
                return Err(Error::Validation(
                    "mode must be 'host-key' or 'passphrase'".into(),
                ))
            }
        };
        // a half conversion of an earlier try, or a stray file, is settled first
        st.reconcile_home(id, backend, homecrypt::Fmt::Plain)
            .await?;
        st.mark_home_plain(id, backend).await?;
        homecrypt::write_secret_file(&key_path, &secret)?;
        let r = async {
            st.copy_home(id, backend, gb, homecrypt::Fmt::Plain, &key_path)
                .await?;
            st.commit_home(id, backend, homecrypt::Fmt::Luks).await
        }
        .await;
        if let Err(e) = r {
            let _ = st.reconcile_home(id, backend, homecrypt::Fmt::Plain).await;
            homecrypt::remove_secret(&key_path, runtime).await;
            return Err(e);
        }
        // the record is the truth: from here the converted volume is the home volume
        d.home_encryption = new_mode;
        if let Err(e) = self.store.put(DOMAIN_KIND, id, &d).await {
            let _ = st.reconcile_home(id, backend, homecrypt::Fmt::Plain).await;
            homecrypt::remove_secret(&key_path, runtime).await;
            return Err(e);
        }
        if runtime {
            homecrypt::remove_secret(&key_path, true).await;
        }
        let path = st.reconcile_home(id, backend, homecrypt::Fmt::Luks).await?;
        let key = match &d.home_encryption {
            HomeEncryption::HostKey { .. } => {
                Some(st.host_key_path(id).to_string_lossy().into_owned())
            }
            _ => Some(
                homecrypt::runtime_key_path(id)
                    .to_string_lossy()
                    .into_owned(),
            ),
        };
        self.vm.domain_set_disk(id, 1, &path, key).await?;
        Ok(d)
    }

    /// Back to a plain home volume (the same copy-compare-switch). For a `passphrase` domain the passphrase is needed.
    pub async fn disable_home_encryption(
        &self,
        id: &str,
        passphrase: Option<&str>,
    ) -> Result<Domain> {
        let _g = OPS.lock().await;
        let mut d = self.get(id).await?;
        if d.home_encryption.is_off() {
            return Err(Error::Conflict(format!(
                "domain {}: its home volume is not encrypted",
                d.name
            )));
        }
        self.require_stopped(&d).await?;
        let (st, backend) = self.store_for(&d).await?;
        let cfg = self.vm.get_vm(id).await?;
        let gb =
            cfg.disks.get(1).map(|x| x.size_gb).ok_or_else(|| {
                Error::Conflict(format!("domain {}: it has no home volume", d.name))
            })?;
        st.reconcile_home(id, backend, homecrypt::Fmt::Luks).await?;
        let (key_path, runtime) = match &d.home_encryption {
            HomeEncryption::HostKey { .. } => (st.host_key_path(id), false),
            _ => {
                let pw = passphrase
                    .filter(|p| homecrypt::valid_passphrase(p))
                    .ok_or_else(|| {
                        Error::Validation("the passphrase of the home volume is needed".into())
                    })?;
                let p = homecrypt::runtime_key_path(&format!("{id}-convert"));
                homecrypt::write_secret_file(&p, pw)?;
                (p, true)
            }
        };
        let old_key = d.home_encryption.clone();
        let r = async {
            st.copy_home(id, backend, gb, homecrypt::Fmt::Luks, &key_path)
                .await?;
            st.commit_home(id, backend, homecrypt::Fmt::Plain).await
        }
        .await;
        if runtime {
            homecrypt::remove_secret(&key_path, true).await;
        }
        if let Err(e) = r {
            let _ = st.reconcile_home(id, backend, homecrypt::Fmt::Luks).await;
            return Err(e);
        }
        d.home_encryption = HomeEncryption::Off;
        if let Err(e) = self.store.put(DOMAIN_KIND, id, &d).await {
            let _ = st.reconcile_home(id, backend, homecrypt::Fmt::Luks).await;
            return Err(e);
        }
        let path = st
            .reconcile_home(id, backend, homecrypt::Fmt::Plain)
            .await?;
        self.vm.domain_set_disk(id, 1, &path, None).await?;
        if let HomeEncryption::HostKey { .. } = old_key {
            homecrypt::scrub_file(&st.host_key_path(id)).await;
        }
        Ok(d)
    }

    /// The key of a `host-key` home volume (for the owner's own copy).
    pub async fn home_key(&self, id: &str) -> Result<String> {
        let d = self.get(id).await?;
        match &d.home_encryption {
            HomeEncryption::HostKey { .. } => {
                std::fs::read_to_string(self.backend().await?.host_key_path(id))
                    .map_err(|e| Error::System(format!("key file: {e}")))
            }
            HomeEncryption::Passphrase => Err(Error::Conflict(
                "this home volume is opened by a passphrase: nothing is stored on the host".into(),
            )),
            HomeEncryption::Off => Err(Error::Conflict("the home volume is not encrypted".into())),
        }
    }

    async fn require_stopped(&self, d: &Domain) -> Result<()> {
        let cfg = self.vm.get_vm(&d.id).await?;
        if matches!(cfg.status, VmStatus::Running | VmStatus::Paused)
            || crate::vm::QemuManager::process_running(&d.id)
        {
            return Err(Error::Conflict(format!("stop domain {} first", d.name)));
        }
        Ok(())
    }

    async fn get(&self, id: &str) -> Result<Domain> {
        load(&self.store, id)
            .await?
            .ok_or_else(|| Error::NotFound(format!("domain {id}")))
    }

    /// Start: the root is thrown away and cloned from the template's CURRENT
    /// version, then the VM starts. Only the home volume is kept.
    pub async fn start(&self, id: &str) -> Result<Domain> {
        self.start_with(id, None).await
    }

    /// [`Service::start`] with the home passphrase of a domain whose home volume is encrypted with `passphrase`.
    pub async fn start_with(&self, id: &str, passphrase: Option<&str>) -> Result<Domain> {
        let _g = OPS.lock().await;
        let mut d = self.get(id).await?;
        if !self.key.verify(&d) {
            return Err(Error::Conflict(format!(
                "domain {}: its stored label does not match its signature; refusing to start it",
                d.name
            )));
        }
        let cfg = self.vm.get_vm(id).await?;
        if matches!(cfg.status, VmStatus::Running | VmStatus::Paused)
            || crate::vm::QemuManager::process_running(id)
        {
            return Err(Error::Conflict(format!("domain {} is running", d.name)));
        }
        if let Some(b) = d.bridge() {
            if !Path::new("/sys/class/net").join(&b).exists() {
                return Err(Error::Conflict(format!(
                    "zone {}: bridge {b} does not exist; the domain is not started rather than put on another network",
                    d.zone
                )));
            }
        }
        let tpl = self.template(&d.template).await?;
        let st = Store::new(self.dir.clone(), {
            let mut s = settings(&self.store).await?;
            s.backend = tpl.backend;
            s.dataset = tpl.dataset.clone().or(s.dataset);
            s
        });
        // the home volume first: the format the record says (a conversion cut short is finished or undone first) and, when it
        // is encrypted, a key that works. Nothing here waits for a person: no key, no start, a clear reason, and nothing else
        // (no new root, no template version) was touched yet.
        let _key = self.prepare_home(&d, &st, tpl.backend, passphrase).await?;
        let root = st.fresh_root(id, &tpl, tpl.current).await?;
        if cfg.disks.first().map(|x| x.path.as_str()) != Some(root.as_str()) {
            return Err(Error::Conflict(format!(
                "domain {}: root disk path changed under it",
                d.name
            )));
        }
        d.template_version = tpl.current;
        self.store.put(DOMAIN_KIND, id, &d).await?;
        guard::note_domains_exist(true);
        set_key(self.key.clone());
        // The rules that govern this domain's port must be in the kernel BEFORE its QEMU exists.
        let plan = gate::before_start(&d).await?;
        let ticket = guard::StartTicket::grant_with(id, plan.vsock_cid);
        let started = self.vm.start_vm(id).await;
        drop(ticket);
        started?;
        emit(&d, EventKind::Started);
        Ok(d)
    }

    pub async fn stop(&self, id: &str) -> Result<()> {
        let _g = OPS.lock().await;
        let d = self.get(id).await?;
        self.vm.stop_vm(id).await?;
        emit(&d, EventKind::Stopped);
        if d.disposable {
            self.remove_all(&d).await?;
        } else if let Ok((st, backend)) = self.store_for(&d).await {
            // QEMU closing the zvol makes udev rewrite its /dev/zvol link; "stopped" means the home volume can be opened again
            // (a backup or conversion right after the stop used to find no device). The stop itself has worked either way.
            if let Err(e) = st.wait_home_link(&d.id, backend).await {
                tracing::warn!("domain {}: {e}", d.name);
            }
        }
        Ok(())
    }

    pub async fn delete(&self, id: &str) -> Result<()> {
        let _g = OPS.lock().await;
        let d = self.get(id).await?;
        let cfg = self.vm.get_vm(id).await.ok();
        if cfg.is_some_and(|c| matches!(c.status, VmStatus::Running | VmStatus::Paused))
            || crate::vm::QemuManager::process_running(id)
        {
            return Err(Error::Conflict(format!("stop domain {} first", d.name)));
        }
        self.remove_all(&d).await
    }

    /// Everything of a domain: VM record, disks, sidecars, QEMU log, signed record.
    async fn remove_all(&self, d: &Domain) -> Result<()> {
        crate::vm::migrate::kill_qemu(&d.id).await;
        match self.vm.delete_vm(&d.id).await {
            Ok(()) | Err(Error::VmNotFound(_)) => {}
            Err(e) => return Err(e),
        }
        let backend = match self.template(&d.template).await {
            Ok(t) => t.backend,
            Err(_) => Backend::Qcow2,
        };
        let mut st = self.backend().await?;
        if let Ok(t) = self.template(&d.template).await {
            st.settings.dataset = t.dataset.or(st.settings.dataset);
        }
        st.destroy_domain(&d.id, backend).await?;
        if let HomeEncryption::HostKey { .. } = &d.home_encryption {
            homecrypt::scrub_file(&st.host_key_path(&d.id)).await;
        }
        let _ = tokio::fs::remove_file(crate::vm::qemu::qemu_log(&d.id)).await;
        crate::vm::isolation::forget(&d.id);
        self.store.delete(DOMAIN_KIND, &d.id).await?;
        if d.disposable {
            // nothing of it stays readable in the database file or its log
            self.vm.scrub_db(false).await;
        }
        emit(d, EventKind::Deleted);
        Ok(())
    }

    pub async fn set_label(&self, id: &str, req: SetLabel) -> Result<Domain> {
        let _g = OPS.lock().await;
        if !valid_label_text(&req.text) {
            return Err(Error::Validation(
                "label text: 1-24 letters, digits, space, '_' or '-'".into(),
            ));
        }
        let mut d = self.get(id).await?;
        if !self.key.verify(&d) {
            return Err(Error::Conflict(
                "the stored record does not match its signature".into(),
            ));
        }
        d.label = Label {
            trust: req.trust,
            text: req.text,
        };
        self.key.seal(&mut d);
        self.store.put(DOMAIN_KIND, id, &d).await?;
        emit(&d, EventKind::LabelChanged);
        Ok(d)
    }

    pub async fn views(&self) -> Result<Vec<DomainView>> {
        let tpls = templates(&self.store).await?;
        let mut out = vec![];
        for d in list(&self.store).await? {
            let verified = self.key.verify(&d);
            let state = match self.vm.get_vm(&d.id).await {
                Ok(c) => format!("{:?}", c.status).to_lowercase(),
                Err(_) => "missing".into(),
            };
            let cur = tpls
                .iter()
                .find(|t| t.name == d.template)
                .map(|t| t.current);
            let (trust, bridge) = (d.label.trust, d.bridge());
            out.push(DomainView {
                colour: trust.colour().into(),
                on_colour: trust.on_colour().into(),
                verified,
                state,
                bridge,
                update_pending: cur.is_some_and(|c| c != d.template_version),
                template_current: cur,
                domain: d,
            });
        }
        Ok(out)
    }

    /// Host start or crash recovery: a disposable domain never survives it, and
    /// nothing that is not a record stays on disk. Returns what was removed.
    pub async fn sweep(&self) -> Result<Vec<String>> {
        let _g = OPS.lock().await;
        let mut gone = vec![];
        let doms = list(&self.store).await?;
        for d in doms.iter().filter(|d| d.disposable) {
            horcrux_common::redact::register([d.id.clone(), d.name.clone()]);
            self.remove_all(d).await?;
            gone.push(d.id.clone());
        }
        // a home volume conversion the power cut interrupted is finished or undone, as the record says
        for d in doms.iter().filter(|d| !d.disposable) {
            let Ok((st, backend)) = self.store_for(d).await else {
                continue;
            };
            let want = if d.home_encryption.is_off() {
                homecrypt::Fmt::Plain
            } else {
                homecrypt::Fmt::Luks
            };
            if let Err(e) = st.reconcile_home(&d.id, backend, want).await {
                tracing::warn!("domain {}: home volume check: {e}", d.id);
            }
        }
        self.vm.scrub_db(true).await;
        let keep: Vec<&str> = doms
            .iter()
            .filter(|d| !d.disposable)
            .map(|d| d.id.as_str())
            .collect();
        let st = self.backend().await?;
        for backend in [Backend::Qcow2, Backend::Zfs] {
            if backend == Backend::Zfs && st.settings.backend != Backend::Zfs {
                continue;
            }
            for name in st.present_domains(backend).await {
                if name.starts_with("dom") && !keep.contains(&name.as_str()) {
                    st.destroy_domain(&name, backend).await?;
                    gone.push(name);
                }
            }
        }
        for v in self.vm.list_vms().await {
            if v.id.starts_with("dom")
                && !keep.contains(&v.id.as_str())
                && !doms.iter().any(|d| d.id == v.id)
            {
                let _ = self.vm.delete_vm(&v.id).await;
                gone.push(v.id);
            }
        }
        Ok(gone)
    }
}

/// Startup: a host with no domain record does nothing (no key file is created, nothing is swept).
/// Otherwise load the label key, arm the start guard and remove what a crash left behind.
pub async fn init(vm: &VmManager, store: ConfigStore, dir: PathBuf) -> Result<Vec<String>> {
    if list(&store).await?.is_empty() {
        return Ok(vec![]);
    }
    let key = Key::load_or_create(&dir.join("label.key"))?;
    set_key(key.clone());
    guard::note_domains_exist(true);
    Service::new(vm, store, dir, key).sweep().await
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    fn sources(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                sources(&p, out);
            } else if matches!(
                p.extension().and_then(|x| x.to_str()),
                Some("rs" | "html" | "js")
            ) {
                out.push(p);
            }
        }
    }

    /// Everything a guest can talk to (the console session code, the guest
    /// channel protocol, the guest-tools decoder) must have no way to reach the
    /// domain store or the label key: the only writer is `Service`, called from
    /// the RBAC-checked API handlers. A hostile guest therefore has no path to
    /// change a label, a name or a colour; the tampering tests in `label` and
    /// the e2e cover what happens when something else edits the store.
    #[test]
    fn guest_facing_code_cannot_reach_the_domain_store_or_key() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = vec![];
        sources(&root.join("src/console"), &mut files);
        sources(&root.join("../horcrux-guest-proto/src"), &mut files);
        sources(&root.join("../horcrux-guest-tools/src"), &mut files);
        assert!(
            files.len() > 5,
            "found {} files: did the layout change?",
            files.len()
        );
        let forbidden = [
            "DOMAIN_KIND",
            "domain::Service",
            "domain::label::",
            "label.key",
            "SetLabel",
            "set_label",
        ];
        for f in files {
            let text = std::fs::read_to_string(&f).unwrap_or_default();
            for word in forbidden {
                assert!(!text.contains(word), "{} mentions {word}", f.display());
            }
        }
    }
}
