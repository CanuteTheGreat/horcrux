//! Opt-in cleanup of the *old source* after an import (libvirt domain, local
//! OVF/OVA files). Nothing is deleted by an import: it only writes a record
//! of what the old source consists of (`<data_dir>/import-cleanup/<vm>.json`).
//! The UI shows that list with sizes (`preview`) and only removes it on an
//! explicit `confirm: true` (`cleanup`).
//!
//! * `POST /api/vms/import/cleanup/pending {}` - VMs with a cleanup offer.
//! * `POST /api/vms/import/cleanup/preview {vm_id}` - exactly what would go.
//! * `POST /api/vms/import/cleanup {vm_id, confirm: true}` - remove it.
//!
//! Safety: the VM must still exist; a path that any VM uses as a disk (or
//! that holds a VM's disk, firmware or TPM state) is never removed; a leftover
//! copy (NVRAM, TPM state) goes only when its Horcrux copy exists; the libvirt
//! XML is saved before the domain is undefined; the record is dropped when
//! nothing is left to remove.
use crate::api::libvirt_import::virsh;
use crate::api::probes::VirshRead;
use crate::error::ApiError;
use crate::AppState;
use axum::{extract::State, routing::post, Json, Router};
use serde::{Deserialize, Serialize};
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/vms/import/cleanup/pending", post(pending))
        .route("/api/vms/import/cleanup/preview", post(preview))
        .route("/api/vms/import/cleanup", post(cleanup))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Item {
    /// `libvirt-domain`, `file`, `dir` or `zfs-dataset` (a received
    /// zvol/filesystem, removed with `zfs destroy -r`).
    pub kind: String,
    /// File/dir path, or the libvirt domain name.
    pub path: String,
    /// The Horcrux copy that must exist before this leftover may go.
    #[serde(default)]
    pub requires: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Record {
    /// The imported guest (a VM id, or a container id with `guest: ct`).
    pub vm_id: String,
    /// `libvirt`, `ovf`, `proxmox`, ...
    pub source: String,
    pub items: Vec<Item>,
    /// `ct` for an imported container; absent = a VM.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guest: Option<String>,
    /// When the imported copy of every disk was proven identical to the old source (RFC 3339, UTC). Set by the import itself,
    /// right after the copy was verified. With it, removal is allowed whatever the later divergence: the VM runs on the copy
    /// and the old source is simply stale. Absent on records written before this field existed and on sources never compared.
    #[serde(default)]
    pub source_verified_at: Option<String>,
    /// How the copy was proven (`qemu-img compare`).
    #[serde(default)]
    pub verify_method: Option<String>,
}

/// The method string recorded for a disk copy verified with `qemu-img compare` right after the conversion.
pub const VERIFY_QEMU_COMPARE: &str = "qemu-img compare after convert";

/// RFC 3339 UTC timestamp for `source_verified_at`.
pub fn now_stamp() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn dir(state: &AppState) -> PathBuf {
    state.config.paths.data_dir.join("import-cleanup")
}

fn record_path(state: &AppState, vm_id: &str) -> PathBuf {
    dir(state).join(format!("{vm_id}.json"))
}

/// Remember what the old source of `rec.vm_id` is (nothing is removed).
pub fn write_record(state: &AppState, rec: &Record) -> std::io::Result<()> {
    if rec.items.is_empty() {
        return Ok(());
    }
    std::fs::create_dir_all(dir(state))?;
    std::fs::write(
        record_path(state, &rec.vm_id),
        serde_json::to_vec_pretty(rec).unwrap_or_default(),
    )
}

/// Every pending record (unreadable files are skipped).
pub fn list_records(state: &AppState) -> Vec<Record> {
    let Ok(rd) = std::fs::read_dir(dir(state)) else {
        return vec![];
    };
    rd.flatten()
        .filter_map(|e| std::fs::read(e.path()).ok())
        .filter_map(|b| serde_json::from_slice::<Record>(&b).ok())
        .collect()
}

fn read_record(state: &AppState, vm_id: &str) -> Result<Record, ApiError> {
    crate::validation::validate_vm_id(vm_id)?;
    let b = std::fs::read(record_path(state, vm_id))
        .map_err(|_| ApiError::NotFound(format!("VM {vm_id} has no pending import cleanup")))?;
    serde_json::from_slice(&b).map_err(|e| ApiError::Internal(format!("cleanup record: {e}")))
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Planned {
    pub kind: String,
    pub path: String,
    pub bytes: u64,
    /// Removed by `cleanup`; false = kept, see `reason`.
    pub remove: bool,
    pub reason: Option<String>,
}

fn size_of(p: &FsPath) -> u64 {
    match std::fs::symlink_metadata(p) {
        Ok(m) if m.is_dir() => std::fs::read_dir(p)
            .map(|rd| rd.flatten().map(|e| size_of(&e.path())).sum())
            .unwrap_or(0),
        Ok(m) => m.len(),
        Err(_) => 0,
    }
}

/// Every path an existing VM needs (disks, and the firmware/TPM state that
/// lives next to the first disk).
fn in_use(vms: &[horcrux_common::VmConfig]) -> Vec<PathBuf> {
    let mut v = Vec::new();
    for vm in vms {
        for d in &vm.disks {
            v.push(PathBuf::from(&d.path));
        }
        if let Some(d0) = vm.disks.first() {
            let d0 = PathBuf::from(&d0.path);
            v.push(crate::vm::firmware::efivars_path(&d0));
            v.push(crate::vm::firmware::tpm_state_dir(&d0));
        }
    }
    v
}

/// Decide for each item whether it may go. Pure over the file system and the
/// VM list: `domain_defined` answers whether libvirt still defines a domain.
pub fn evaluate(
    rec: &Record,
    vms: &[horcrux_common::VmConfig],
    domain_state: &dyn Fn(&str) -> Option<String>,
) -> Vec<Planned> {
    let used = in_use(vms);
    rec.items
        .iter()
        .map(|it| {
            let mut p = Planned {
                kind: it.kind.clone(),
                path: it.path.clone(),
                bytes: 0,
                remove: false,
                reason: None,
            };
            if it.kind == "libvirt-domain" {
                match domain_state(&it.path).as_deref() {
                    None => p.reason = Some("libvirt no longer defines this domain".into()),
                    Some("shut off") => p.remove = true,
                    Some(s) => p.reason = Some(format!("the domain is {s}: shut it down first")),
                }
                return p;
            }
            if it.kind == "zfs-dataset" {
                let ok_name = !it.path.is_empty()
                    && it.path.contains('/')
                    && !it.path.starts_with('/')
                    && !it.path.contains("..")
                    && it.path.chars().all(|c| {
                        c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.' | ':')
                    });
                let dev = PathBuf::from(format!("/dev/zvol/{}", it.path));
                match domain_state(&format!("zfs:{}", it.path)) {
                    _ if !ok_name => p.reason = Some("dataset name refused".into()),
                    None => p.reason = Some("already gone".into()),
                    Some(size) => {
                        p.bytes = size.trim().parse().unwrap_or(0);
                        if used.iter().any(|u| u == &dev) {
                            p.reason = Some("in use by a Horcrux VM: kept".into());
                        } else if it.requires.as_deref().is_some_and(|r| !copy_present(it, r)) {
                            p.reason = Some("the Horcrux copy is missing: kept".into());
                        } else {
                            p.remove = true;
                        }
                    }
                }
                return p;
            }
            let path = PathBuf::from(&it.path);
            if it.kind != "file" && it.kind != "dir" {
                p.reason = Some("unknown item".into());
            } else if !path.is_absolute()
                || path.components().count() < 3
                || path.components().any(|c| c.as_os_str() == "..")
            {
                p.reason = Some("path refused".into());
            } else if !path.exists() {
                p.reason = Some("already gone".into());
            } else if used
                .iter()
                .any(|u| u == &path || u.starts_with(&path) || path.starts_with(u))
            {
                p.bytes = size_of(&path);
                p.reason = Some("in use by a Horcrux VM: kept".into());
            } else if it.requires.as_deref().is_some_and(|r| !copy_present(it, r)) {
                p.bytes = size_of(&path);
                p.reason = Some("the Horcrux copy is missing: kept".into());
            } else {
                p.bytes = size_of(&path);
                p.remove = true;
            }
            p
        })
        .collect()
}

/// A TPM state directory is only "copied" when the copy holds the TPM's
/// permanent state; everything else needs just to exist.
fn copy_present(it: &Item, requires: &str) -> bool {
    let r = FsPath::new(requires);
    if it.kind == "dir" && requires.ends_with(".tpm") {
        return std::fs::metadata(r.join(crate::vm::firmware::TPM_PERMALL))
            .map(|m| m.len() > 0)
            .unwrap_or(false);
    }
    r.exists()
}

/// A source TPM directory goes only when every state file in it is
/// byte-identical to the Horcrux copy (the TPM holds the guest's keys).
fn verify_tpm_copies(rec: &Record, items: &[Planned]) -> Result<(), ApiError> {
    for (it, p) in rec.items.iter().zip(items) {
        let Some(copy) = it.requires.as_deref() else {
            continue;
        };
        if !(it.kind == "dir" && p.kind == "dir" && p.remove && copy.ends_with(".tpm")) {
            continue;
        }
        let rd = std::fs::read_dir(&it.path)
            .map_err(|e| ApiError::Conflict(format!("cannot read {}: {e}", it.path)))?;
        for e in rd.flatten() {
            let name = e.file_name();
            if name.to_string_lossy().starts_with('.')
                || !e.file_type().map(|t| t.is_file()).unwrap_or(false)
            {
                continue;
            }
            let same = match (
                std::fs::read(e.path()),
                std::fs::read(FsPath::new(copy).join(&name)),
            ) {
                (Ok(a), Ok(b)) => a == b,
                _ => false,
            };
            if !same {
                return Err(ApiError::Conflict(format!(
                    "the TPM copy {copy} differs from {} ({}): nothing was removed",
                    it.path,
                    name.to_string_lossy()
                )));
            }
        }
    }
    Ok(())
}

/// The disk copies a removal depends on: each source disk file about to go is compared
/// (`qemu-img compare`) with the Horcrux copy it requires. Firmware stores (`.efivars`) are converted
/// copies and are only checked for existence by `evaluate`.
fn disk_pairs(rec: &Record, items: &[Planned]) -> Vec<(String, String, &'static str)> {
    rec.items
        .iter()
        .zip(items)
        .filter(|(it, p)| {
            (it.kind == "file" || it.kind == "zfs-dataset") && p.kind == it.kind && p.remove
        })
        .filter_map(|(it, _)| {
            it.requires.as_ref().map(|r| {
                if it.kind == "zfs-dataset" {
                    (format!("/dev/zvol/{}", it.path), r.clone(), "raw")
                } else {
                    let fmt = if it.path.ends_with(".qcow2") {
                        "qcow2"
                    } else if rec.source == "proxmox" {
                        "raw"
                    } else {
                        "qcow2"
                    };
                    (it.path.clone(), r.clone(), fmt)
                }
            })
        })
        // only qcow2 disk copies are compared (firmware stores, TPM state,
        // cloud-init seeds and container trees are checked by existence)
        .filter(|(_, copy, _)| copy.ends_with(".qcow2") && !copy.contains(".efivars"))
        .collect()
}

/// What a removal may rely on. A record stamped at import (`source_verified_at`) proved the copy complete when it was made, so the
/// later divergence of a running VM is expected and never blocks the removal. Without the stamp (imports from before it existed) the
/// disks are compared now; a difference then needs `confirm_stale` (the owner accepts that the old source is stale and cannot be
/// re-verified). A missing copy always keeps the source.
async fn verify_copies(
    rec: &Record,
    items: &[Planned],
    confirm_stale: bool,
    imported_at: Option<&str>,
) -> Result<(), ApiError> {
    let proven = rec.source_verified_at.is_some();
    let confirm_stale = confirm_stale && rec.source != "proxmox";
    if !proven && !confirm_stale {
        verify_tpm_copies(rec, items)?;
    }
    for (src, copy, fmt) in disk_pairs(rec, items) {
        if !FsPath::new(&copy).is_file() {
            return Err(ApiError::Conflict(format!(
                "the imported copy {copy} does not exist: the old source {src} is kept"
            )));
        }
        if proven || confirm_stale {
            continue;
        }
        crate::api::vm_import::qemu_img(&["compare", "-U", "-f", fmt, "-F", "qcow2", &src, &copy])
            .await
            .map_err(|e| {
                if rec.source == "proxmox" {
                    tracing::warn!(source = %src, imported = %copy, error = ?e, "Proxmox disk comparison failed");
                    return ApiError::Conflict(format!(
                        "The old disk {src} could not be verified against the imported copy {copy}. Stop the guest and check the disks before retrying. Nothing was removed."
                    ));
                }
                ApiError::Conflict(format!(
                    "The old disk {src} no longer matches the imported copy {copy} ({e:?}). {} Nothing was removed.",
                    STALE_HINT.replace("{since}", imported_at.unwrap_or("the import"))
                ))
            })?;
    }
    Ok(())
}

const STALE_HINT: &str = "This normally means the VM has been running on the imported copy since {since}, so the old source is stale and cannot be re-verified. If that is the case, tick the confirmation to remove it anyway; removal is permanent.";

/// The warning shown before a removal when the import left no verification record.
pub fn stale_warning(imported_at: Option<&str>) -> String {
    format!(
        "This import has no verification record. The VM has been running on the imported copy since {}: the old source is stale and cannot be re-verified. Removal is permanent.",
        imported_at.unwrap_or("the import")
    )
}

/// When the record was written (= the import), as RFC 3339 UTC.
fn imported_at(state: &AppState, vm_id: &str) -> Option<String> {
    let m = std::fs::metadata(record_path(state, vm_id))
        .ok()?
        .modified()
        .ok()?;
    Some(
        chrono::DateTime::<chrono::Utc>::from(m).to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    )
}

async fn storage_call(op: horcrux_helper::proto::Op) -> Result<serde_json::Value, String> {
    tokio::task::spawn_blocking(move || horcrux_helper::client::backend().call(op))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

/// Used bytes of a readable dataset.
async fn zfs_used(ds: &str) -> Option<String> {
    use horcrux_helper::proto::{Op, ZfsName, ZfsQuery};
    let dataset = ZfsName::new(ds).ok()?;
    let reply = storage_call(Op::ZfsQuery {
        query: ZfsQuery::Capacity { dataset },
    })
    .await
    .ok()?;
    Some(
        reply["text"]
            .as_str()?
            .split_whitespace()
            .next()?
            .to_owned(),
    )
}

async fn zfs_destroy(ds: &str) -> Result<(), String> {
    use horcrux_helper::proto::{Op, ZfsName, ZfsQuery};
    let dataset = ZfsName::new(ds).map_err(|e| e.to_string())?;
    let reply = storage_call(Op::ZfsQuery {
        query: ZfsQuery::DatasetNames {
            dataset: dataset.clone(),
        },
    })
    .await?;
    if reply["text"].as_str().unwrap_or_default().trim() != ds {
        return Err(format!(
            "{ds} has child datasets: kept (remove them by hand)"
        ));
    }
    storage_call(Op::ZfsDestroy {
        dataset,
        recursive: true,
    })
    .await?;
    Ok(())
}

/// Remove an inactive libvirt domain's definition (its NVRAM and TPM state stay): one typed operation of the helper.
async fn libvirt_undefine(name: &str) -> Result<(), String> {
    use horcrux_helper::proto::{LibvirtName, Op};
    let op = Op::LibvirtUndefine {
        domain: LibvirtName::new(name).map_err(|e| e.to_string())?,
    };
    horcrux_api_handlers::handlers::system_admin::helper(op)
        .await
        .map(|_| ())
}

async fn domain_state(name: &str) -> Option<String> {
    virsh(VirshRead::DomState(name))
        .await
        .ok()
        .flatten()
        .map(|s| s.trim().to_string())
}

async fn plan(state: &AppState, vm_id: &str) -> Result<(Record, Vec<Planned>), ApiError> {
    let rec = read_record(state, vm_id)?;
    if rec.guest.as_deref() == Some("ct") {
        state
            .container_manager
            .get_container(vm_id)
            .await
            .map_err(|_| ApiError::NotFound(format!("container {vm_id} not found")))?;
    } else {
        state.vm_manager.get_vm(vm_id).await?;
    }
    let vms = state.vm_manager.list_vms().await;
    let mut states = std::collections::HashMap::new();
    for it in rec.items.iter().filter(|i| i.kind == "libvirt-domain") {
        states.insert(it.path.clone(), domain_state(&it.path).await);
    }
    for it in rec.items.iter().filter(|i| i.kind == "zfs-dataset") {
        states.insert(format!("zfs:{}", it.path), zfs_used(&it.path).await);
    }
    let items = evaluate(&rec, &vms, &|d| states.get(d).cloned().flatten());
    Ok((rec, items))
}

#[derive(Serialize)]
struct Offer {
    vm_id: String,
    source: String,
    items: Vec<Planned>,
    total_bytes: u64,
    /// Copy proven at import time (see `Record::source_verified_at`).
    source_verified_at: Option<String>,
    verify_method: Option<String>,
    /// When the import happened (the record's date).
    imported_at: Option<String>,
    /// Set when the import left no verification record and a disk copy exists: the UI shows it and asks for `confirm_stale`.
    stale_warning: Option<String>,
}

async fn offer(state: &AppState, vm_id: &str) -> Result<Offer, ApiError> {
    let (rec, items) = plan(state, vm_id).await?;
    let total_bytes = items.iter().filter(|i| i.remove).map(|i| i.bytes).sum();
    let at = imported_at(state, &rec.vm_id);
    let has_disk_copy = !disk_pairs(&rec, &items).is_empty();
    let stale_warning =
        (rec.source != "proxmox" && rec.source_verified_at.is_none() && has_disk_copy)
            .then(|| stale_warning(at.as_deref()));
    Ok(Offer {
        vm_id: rec.vm_id,
        source: rec.source,
        items,
        total_bytes,
        source_verified_at: rec.source_verified_at,
        verify_method: rec.verify_method,
        imported_at: at,
        stale_warning,
    })
}

#[derive(Deserialize)]
struct VmRequest {
    vm_id: String,
    #[serde(default)]
    confirm: bool,
    /// The libvirt domain name the user typed to confirm; when present it must be one of the
    /// record's `libvirt-domain` items.
    #[serde(default)]
    confirm_domain: Option<String>,
    /// The owner accepts that an import without a verification record cannot be re-verified (its old source is stale).
    #[serde(default)]
    confirm_stale: bool,
}

async fn pending(State(state): State<Arc<AppState>>) -> Result<Json<Vec<Offer>>, ApiError> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir(&state)) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            let Some(id) = n.strip_suffix(".json") else {
                continue;
            };
            if let Ok(o) = offer(&state, id).await {
                // nothing left to remove: the offer is done
                if o.items.iter().any(|i| i.remove) {
                    out.push(o);
                } else if o.items.iter().all(|i| {
                    i.reason.as_deref().is_some_and(|r| {
                        r.starts_with("already gone") || r.starts_with("libvirt no longer")
                    })
                }) {
                    let _ = std::fs::remove_file(e.path());
                } else {
                    out.push(o);
                }
            }
        }
    }
    out.sort_by(|a, b| a.vm_id.cmp(&b.vm_id));
    Ok(Json(out))
}

async fn preview(
    State(state): State<Arc<AppState>>,
    Json(req): Json<VmRequest>,
) -> Result<Json<Offer>, ApiError> {
    Ok(Json(offer(&state, &req.vm_id).await?))
}

#[derive(Serialize)]
struct Done {
    removed: Vec<Planned>,
    kept: Vec<Planned>,
    xml_backup: Option<String>,
}

async fn cleanup(
    State(state): State<Arc<AppState>>,
    Json(req): Json<VmRequest>,
) -> Result<Json<Done>, ApiError> {
    if !req.confirm {
        return Err(ApiError::BadRequest(
            "nothing is removed without confirm: true (use preview to see the list)".into(),
        ));
    }
    let (rec, items) = plan(&state, &req.vm_id).await?;
    if let Some(typed) = req.confirm_domain.as_deref() {
        if !rec
            .items
            .iter()
            .any(|i| i.kind == "libvirt-domain" && i.path == typed)
        {
            return Err(ApiError::BadRequest(format!(
                "the typed name {typed:?} is not the old source of VM {}",
                rec.vm_id
            )));
        }
    }
    // 0. the imported copy must exist and be identical to the source disk BEFORE anything goes:
    //    nothing is removed when any copy is missing (a copy verified at import may have diverged since; an unverified one needs confirm_stale)
    let at = imported_at(&state, &rec.vm_id);
    verify_copies(&rec, &items, req.confirm_stale, at.as_deref()).await?;
    // 1. back up the libvirt XML before anything goes
    let mut xml_backup = None;
    for it in items
        .iter()
        .filter(|i| i.kind == "libvirt-domain" && i.remove)
    {
        let xml = virsh(VirshRead::DumpXml(&it.path))
            .await?
            .ok_or_else(|| ApiError::BadRequest("virsh is not installed".into()))?;
        let d = state.config.paths.data_dir.join("libvirt-import");
        std::fs::create_dir_all(&d)?;
        let f = d.join(format!("{}.cleanup-backup.xml", req.vm_id));
        std::fs::write(&f, xml)?;
        xml_backup = Some(f.to_string_lossy().to_string());
    }
    // 2. remove (the domain first: its NVRAM/TPM leftovers then have no owner)
    let (mut removed, mut kept) = (Vec::new(), Vec::new());
    for it in items {
        if !it.remove {
            kept.push(it);
            continue;
        }
        let r: Result<(), String> = if it.kind == "libvirt-domain" {
            libvirt_undefine(&it.path).await
        } else if it.kind == "zfs-dataset" {
            zfs_destroy(&it.path).await
        } else if it.kind == "dir" {
            std::fs::remove_dir_all(&it.path).map_err(|e| e.to_string())
        } else {
            std::fs::remove_file(&it.path).map_err(|e| e.to_string())
        };
        match r {
            Ok(()) => removed.push(it),
            Err(e) => {
                let mut it = it;
                it.remove = false;
                it.reason = Some(format!("failed: {e}"));
                kept.push(it);
            }
        }
    }
    tracing::info!(
        "VM {}: import cleanup removed {} item(s), kept {}",
        rec.vm_id,
        removed.len(),
        kept.len()
    );
    if !kept.iter().any(|k| {
        k.reason
            .as_deref()
            .is_some_and(|r| r.starts_with("failed") || r.contains("shut it down"))
    }) {
        let _ = std::fs::remove_file(record_path(&state, &rec.vm_id));
    }
    Ok(Json(Done {
        removed,
        kept,
        xml_backup,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vm(disk: &str) -> horcrux_common::VmConfig {
        serde_json::from_value(serde_json::json!({
            "id": "a", "name": "a", "hypervisor": "qemu", "memory": 1, "cpus": 1,
            "disk_size": 1, "status": "stopped",
            "disks": [{"path": disk, "size_gb": 1, "disk_type": "virtio", "cache": ""}],
        }))
        .unwrap()
    }

    fn rec(items: Vec<Item>) -> Record {
        Record {
            vm_id: "a".into(),
            source: "libvirt".into(),
            items,
            source_verified_at: None,
            verify_method: None,
            guest: None,
        }
    }

    fn item(kind: &str, path: &str, requires: Option<&str>) -> Item {
        Item {
            kind: kind.into(),
            path: path.into(),
            requires: requires.map(String::from),
        }
    }

    #[test]
    fn never_removes_a_disk_the_vm_uses_and_reports_sizes() {
        let d = tempfile::tempdir().unwrap();
        let disk = d.path().join("used.qcow2");
        let old = d.path().join("old.ova");
        std::fs::write(&disk, vec![0u8; 100]).unwrap();
        std::fs::write(&old, vec![0u8; 50]).unwrap();
        let r = rec(vec![
            item("file", disk.to_str().unwrap(), None),
            item("file", old.to_str().unwrap(), None),
            item("file", d.path().join("gone").to_str().unwrap(), None),
        ]);
        let p = evaluate(&r, &[vm(disk.to_str().unwrap())], &|_| None);
        assert!(!p[0].remove && p[0].reason.as_deref().unwrap().contains("in use"));
        assert!(p[1].remove && p[1].bytes == 50);
        assert!(!p[2].remove);
    }

    #[test]
    fn a_leftover_goes_only_when_its_horcrux_copy_exists() {
        let d = tempfile::tempdir().unwrap();
        let old = d.path().join("nvram.qcow2");
        std::fs::write(&old, b"x").unwrap();
        let copy = d.path().join("vm.efivars.qcow2");
        let r = rec(vec![item(
            "file",
            old.to_str().unwrap(),
            Some(copy.to_str().unwrap()),
        )]);
        assert!(!evaluate(&r, &[], &|_| None)[0].remove);
        std::fs::write(&copy, b"y").unwrap();
        assert!(evaluate(&r, &[], &|_| None)[0].remove);
    }

    #[test]
    fn a_domain_goes_only_while_shut_off_and_defined() {
        let r = rec(vec![item("libvirt-domain", "dom", None)]);
        assert!(evaluate(&r, &[], &|_| Some("shut off".into()))[0].remove);
        let running = evaluate(&r, &[], &|_| Some("running".into()));
        assert!(
            !running[0].remove
                && running[0]
                    .reason
                    .as_deref()
                    .unwrap()
                    .contains("shut it down")
        );
        assert!(!evaluate(&r, &[], &|_| None)[0].remove);
    }

    #[test]
    fn refuses_odd_paths_and_parents_of_used_disks() {
        let d = tempfile::tempdir().unwrap();
        let disk = d.path().join("sub/used.qcow2");
        std::fs::create_dir_all(disk.parent().unwrap()).unwrap();
        std::fs::write(&disk, b"x").unwrap();
        let r = rec(vec![
            item("dir", d.path().join("sub").to_str().unwrap(), None),
            item("file", "/etc", None),
            item("file", "relative/x", None),
            item("dir", "/tmp/../etc/x", None),
        ]);
        let p = evaluate(&r, &[vm(disk.to_str().unwrap())], &|_| None);
        assert!(p.iter().all(|i| !i.remove), "{p:?}");
    }

    #[test]
    fn only_disk_copies_are_compared_before_removal() {
        let r = rec(vec![
            item("libvirt-domain", "dom", None),
            item("file", "/v/l/a.qcow2", Some("/h/a.qcow2")),
            item("file", "/v/n/dom_VARS.fd", Some("/h/a.qcow2.efivars.qcow2")),
        ]);
        let planned: Vec<Planned> = r
            .items
            .iter()
            .map(|i| Planned {
                kind: i.kind.clone(),
                path: i.path.clone(),
                bytes: 0,
                remove: true,
                reason: None,
            })
            .collect();
        assert_eq!(
            disk_pairs(&r, &planned),
            vec![(
                "/v/l/a.qcow2".to_string(),
                "/h/a.qcow2".to_string(),
                "qcow2"
            )]
        );
        // a received zvol is compared as raw against its qcow2 copy
        let z = Record {
            vm_id: "a".into(),
            source: "proxmox".into(),
            items: vec![
                item("zfs-dataset", "tank/pve/vm-1-disk-0", Some("/h/a.qcow2")),
                item("zfs-dataset", "tank/pve/vm-1-disk-1", Some("/h/a.tpm")),
            ],
            guest: None,
            source_verified_at: None,
            verify_method: None,
        };
        let planned: Vec<Planned> = z
            .items
            .iter()
            .map(|i| Planned {
                kind: i.kind.clone(),
                path: i.path.clone(),
                bytes: 0,
                remove: true,
                reason: None,
            })
            .collect();
        assert_eq!(
            disk_pairs(&z, &planned),
            vec![(
                "/dev/zvol/tank/pve/vm-1-disk-0".to_string(),
                "/h/a.qcow2".to_string(),
                "raw"
            )]
        );
    }

    #[test]
    fn zfs_datasets_go_only_when_present_unused_and_copied() {
        let d = tempfile::tempdir().unwrap();
        let copy = d.path().join("a.qcow2");
        std::fs::write(&copy, b"x").unwrap();
        let r = Record {
            vm_id: "a".into(),
            source: "proxmox".into(),
            items: vec![
                item(
                    "zfs-dataset",
                    "tank/pve/vm-1-disk-0",
                    Some(copy.to_str().unwrap()),
                ),
                item(
                    "zfs-dataset",
                    "tank/pve/vm-1-disk-9",
                    Some("/nonexistent/copy.qcow2"),
                ),
                item("zfs-dataset", "/etc", None),
                item("zfs-dataset", "tank/gone", None),
            ],
            guest: None,
            source_verified_at: None,
            verify_method: None,
        };
        let p = evaluate(&r, &[vm("/dev/zvol/tank/pve/in-use")], &|k| {
            (k != "zfs:tank/gone").then(|| "4096".to_string())
        });
        assert!(p[0].remove && p[0].bytes == 4096, "{p:?}");
        assert!(!p[1].remove && p[1].reason.as_deref().unwrap().contains("copy is missing"));
        assert!(!p[2].remove && p[2].reason.as_deref() == Some("dataset name refused"));
        assert!(!p[3].remove && p[3].reason.as_deref() == Some("already gone"));
        let busy = Record {
            items: vec![item("zfs-dataset", "tank/pve/in-use", None)],
            ..r.clone()
        };
        let p = evaluate(&busy, &[vm("/dev/zvol/tank/pve/in-use")], &|_| {
            Some("1".into())
        });
        assert!(!p[0].remove && p[0].reason.as_deref().unwrap().contains("in use"));
    }

    #[test]
    fn record_round_trips() {
        let r = rec(vec![item("file", "/a/b/c", Some("/x/y/z"))]);
        let j = serde_json::to_string(&r).unwrap();
        assert_eq!(serde_json::from_str::<Record>(&j).unwrap(), r);
    }

    fn qimg(args: &[&str]) {
        let st = std::process::Command::new("qemu-img")
            .args(args)
            .status()
            .expect("qemu-img");
        assert!(st.success(), "qemu-img {args:?}");
    }

    #[test]
    fn compare_is_read_only_force_share() {
        let a = crate::api::vm_import::compare_args("/x/a", "/x/b");
        assert!(a.contains(&"-U"), "{a:?}");
        assert_eq!(a[0], "compare");
        assert_eq!(&a[6..], &["/x/a", "/x/b"]);
    }

    fn planned_pair(src: &FsPath, copy: &FsPath) -> (Record, Vec<Planned>) {
        let r = rec(vec![item(
            "file",
            src.to_str().unwrap(),
            Some(copy.to_str().unwrap()),
        )]);
        let p = vec![Planned {
            kind: "file".into(),
            path: src.to_str().unwrap().into(),
            bytes: 0,
            remove: true,
            reason: None,
        }];
        (r, p)
    }

    /// A running Horcrux VM holds the write lock on its disk (here: qemu-io with the image
    /// open read-write). The verification must still pass for identical copies and still refuse
    /// differing ones.
    #[tokio::test]
    async fn running_vm_lock_does_not_block_verification_but_a_difference_does() {
        if std::process::Command::new("qemu-io")
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("src.qcow2");
        let copy = d.path().join("copy.qcow2");
        qimg(&["create", "-q", "-f", "qcow2", src.to_str().unwrap(), "4M"]);
        qimg(&[
            "convert",
            "-f",
            "qcow2",
            "-O",
            "qcow2",
            src.to_str().unwrap(),
            copy.to_str().unwrap(),
        ]);
        // hold the write lock on the copy like a running VM
        let mut holder = std::process::Command::new("qemu-io")
            .args(["-f", "qcow2", "-c", "sleep 20000", copy.to_str().unwrap()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("qemu-io");
        std::thread::sleep(std::time::Duration::from_millis(1500));
        // the lock really is held: a plain compare fails on it
        let plain = std::process::Command::new("qemu-img")
            .args(["compare", "-f", "qcow2", "-F", "qcow2"])
            .arg(&src)
            .arg(&copy)
            .output()
            .unwrap();
        let plain_blocked = !plain.status.success();

        let (r, p) = planned_pair(&src, &copy);
        let same = verify_copies(&r, &p, false, None).await;

        // now the copy genuinely differs (lock holder stopped first)
        let _ = holder.kill();
        let _ = holder.wait();
        let st = std::process::Command::new("qemu-io")
            .args(["-f", "qcow2", "-c", "write -P 0x5a 0 64k"])
            .arg(&copy)
            .output()
            .unwrap();
        assert!(st.status.success());
        let differ = verify_copies(&r, &p, false, Some("2026-11-20T10:00:00Z")).await;
        // an import without a record, diverged: refused with the plain explanation, allowed once the owner confirms
        let msg = match &differ {
            Err(ApiError::Conflict(m)) => m.clone(),
            _ => String::new(),
        };
        let confirmed = verify_copies(&r, &p, true, None).await;
        // an import that recorded its verification is allowed whatever the later divergence
        let mut rv = r.clone();
        rv.source_verified_at = Some("2026-11-20T10:00:00Z".into());
        let proven = verify_copies(&rv, &p, false, None).await;
        let (rm, pm) = planned_pair(&src, &d.path().join("nope.qcow2"));
        let missing = verify_copies(&rm, &pm, false, None).await;
        // a missing copy keeps the source even with the record or the confirmation
        let (mut rm2, pm2) = planned_pair(&src, &d.path().join("nope.qcow2"));
        rm2.source_verified_at = Some("2026-11-20T10:00:00Z".into());
        let missing_proven = verify_copies(&rm2, &pm2, true, None).await;

        assert!(plain_blocked, "test premise: lock must be held");
        assert!(same.is_ok(), "{same:?}");
        assert!(matches!(differ, Err(ApiError::Conflict(_))), "{differ:?}");
        assert!(matches!(missing, Err(ApiError::Conflict(_))), "{missing:?}");
        assert!(
            msg.contains("running on the imported copy since 2026-11-20T10:00:00Z"),
            "{msg}"
        );
        assert!(msg.contains("tick the confirmation"), "{msg}");
        assert!(confirmed.is_ok(), "{confirmed:?}");
        assert!(proven.is_ok(), "{proven:?}");
        assert!(
            matches!(missing_proven, Err(ApiError::Conflict(_))),
            "{missing_proven:?}"
        );
    }

    #[test]
    fn record_without_verification_fields_still_reads() {
        let old = r#"{"vm_id":"a","source":"libvirt","items":[]}"#;
        let r: Record = serde_json::from_str(old).unwrap();
        assert!(r.source_verified_at.is_none() && r.verify_method.is_none());
        assert!(stale_warning(Some("2026-11-20T10:00:00Z"))
            .contains("running on the imported copy since 2026-11-20T10:00:00Z"));
    }
}
