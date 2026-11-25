//! Storage pool volumes (Proxmox `pvesm alloc|free|list`, `qm disk resize`
//! on an unattached volume).
//!
//! - `GET    /api/storage/pools/:pool_id/volumes`              list
//! - `POST   /api/storage/pools/:pool_id/volumes`              create `{name, size}` (GB)
//! - `DELETE /api/storage/pools/:pool_id/volumes/:name`        delete (409 while a VM uses it)
//! - `POST   /api/storage/pools/:pool_id/volumes/:name/resize` grow `{size}` (GB)
//! - `GET    /api/storage/pools/:pool_id/volumes/:name/snapshots`  snapshot chain (oldest first)
//! - `POST   /api/storage/pools/:pool_id/volumes/:name/snapshots`  take `{name}`
//! - `DELETE /api/storage/pools/:pool_id/volumes/:name/snapshots/:snap`  delete one (merged into its child)
//! - `POST   /api/storage/pools/:pool_id/volumes/:name/snapshots/:snap/rollback`  back to the newest
//!
//!   The snapshot routes work on LVM pools with `snapshot_as_volume_chain`
//!   (qcow2 volume chain on thick LVs, e.g. a shared VG on a SAN LUN) and on
//!   plugin pools whose plugin declares snapshots; a volume a VM uses is
//!   refused (409), like delete and resize.
//!
//! Every volume name goes through `validation::validate_volume_name` here
//! (400 for `../x`, `a/b`, `/abs`, `.`, ...) and again inside each storage
//! backend before it is joined onto a pool path.
use crate::error::ApiError;
use crate::storage::VolumeInfo;
use crate::AppState;
use axum::{
    extract::{Path, State},
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use std::sync::Arc;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/api/storage/pools/:pool_id/volumes",
            get(list_volumes).post(create_volume),
        )
        .route(
            "/api/storage/pools/:pool_id/volumes/:name",
            axum::routing::delete(delete_volume),
        )
        .route(
            "/api/storage/pools/:pool_id/volumes/:name/resize",
            post(resize_volume),
        )
        .route(
            "/api/storage/pools/:pool_id/volumes/:name/snapshots",
            get(list_snapshots).post(create_snapshot),
        )
        .route(
            "/api/storage/pools/:pool_id/volumes/:name/snapshots/:snap",
            axum::routing::delete(delete_snapshot),
        )
        .route(
            "/api/storage/pools/:pool_id/volumes/:name/snapshots/:snap/rollback",
            post(rollback_snapshot),
        )
}

/// Bad input (invalid name, shrink, not enough space, unsupported on this
/// pool type) is a 400; everything else keeps its usual status.
fn err(e: horcrux_common::Error) -> ApiError {
    match e {
        horcrux_common::Error::Validation(m) | horcrux_common::Error::InvalidConfig(m) => {
            ApiError::BadRequest(m)
        }
        other => ApiError::from(other),
    }
}

fn check_name(name: &str) -> Result<(), ApiError> {
    crate::validation::validate_volume_name(name).map_err(err)
}

async fn list_volumes(
    State(state): State<Arc<AppState>>,
    Path(pool_id): Path<String>,
) -> Result<Json<Vec<VolumeInfo>>, ApiError> {
    Ok(Json(
        state
            .storage_manager
            .list_volumes(&pool_id)
            .await
            .map_err(err)?,
    ))
}

#[derive(Debug, Deserialize)]
pub struct CreateVolumeRequest {
    pub name: String,
    /// Size in GB.
    pub size: u64,
}

async fn create_volume(
    State(state): State<Arc<AppState>>,
    Path(pool_id): Path<String>,
    Json(req): Json<CreateVolumeRequest>,
) -> Result<Json<VolumeInfo>, ApiError> {
    check_name(&req.name)?;
    let path = state
        .storage_manager
        .create_volume(&pool_id, &req.name, req.size)
        .await
        .map_err(err)?;
    let listed = state
        .storage_manager
        .list_volumes(&pool_id)
        .await
        .unwrap_or_default();
    Ok(Json(
        listed
            .into_iter()
            .find(|v| v.name == req.name)
            .unwrap_or(VolumeInfo {
                name: req.name,
                path,
                format: String::new(),
                size_bytes: req.size * 1024 * 1024 * 1024,
                allocated_bytes: 0,
            }),
    ))
}

/// Name of a VM whose disk is `location`, if any.
async fn used_by(state: &AppState, location: &str) -> Option<String> {
    state
        .vm_manager
        .list_vms()
        .await
        .into_iter()
        .find(|vm| vm.disks.iter().any(|d| d.path == location))
        .map(|vm| format!("{} ({})", vm.name, vm.id))
}

/// 409 if the volume is a VM's disk, or the base image (anywhere in the
/// backing chain) of a linked clone's disk: deleting or rewriting it
/// would leave those VMs unbootable ("Could not open backing file").
/// Same check as deleting a VM or a template with linked clones.
async fn refuse_in_use(
    state: &AppState,
    name: &str,
    location: &str,
    what: &str,
) -> Result<(), ApiError> {
    if let Some(vm) = used_by(state, location).await {
        return Err(ApiError::Conflict(format!(
            "Volume {name} is a disk of VM {vm}; {what}"
        )));
    }
    let dependents = state
        .vm_manager
        .vms_backed_by(std::path::Path::new(location))
        .await;
    if !dependents.is_empty() {
        return Err(ApiError::Conflict(format!(
            "Volume {name} is the base image of the linked clone(s) {}; delete those VMs \
             first",
            dependents.join(", ")
        )));
    }
    Ok(())
}

async fn delete_volume(
    State(state): State<Arc<AppState>>,
    Path((pool_id, name)): Path<(String, String)>,
) -> Result<Json<serde_json::Value>, ApiError> {
    check_name(&name)?;
    let pool = state
        .storage_manager
        .get_pool(&pool_id)
        .await
        .map_err(|_| ApiError::NotFound(format!("Storage pool {pool_id} not found")))?;
    let location = state
        .storage_manager
        .volume_location_of(&pool, &name)
        .await
        .map_err(err)?;
    refuse_in_use(&state, &name, &location, "detach it from the VM first").await?;
    state
        .storage_manager
        .delete_volume(&pool_id, &name)
        .await
        .map_err(err)?;
    Ok(Json(serde_json::json!({ "deleted": name })))
}

#[derive(Debug, Deserialize)]
pub struct ResizeVolumeRequest {
    /// New size in GB (grow only).
    pub size: u64,
}

async fn resize_volume(
    State(state): State<Arc<AppState>>,
    Path((pool_id, name)): Path<(String, String)>,
    Json(req): Json<ResizeVolumeRequest>,
) -> Result<Json<VolumeInfo>, ApiError> {
    check_name(&name)?;
    let pool = state
        .storage_manager
        .get_pool(&pool_id)
        .await
        .map_err(|_| ApiError::NotFound(format!("Storage pool {pool_id} not found")))?;
    let location = state
        .storage_manager
        .volume_location_of(&pool, &name)
        .await
        .map_err(err)?;
    refuse_in_use(
        &state,
        &name,
        &location,
        "grow it on the VM's Hardware page",
    )
    .await?;
    state
        .storage_manager
        .resize_volume(&pool_id, &name, req.size)
        .await
        .map_err(err)?;
    state
        .storage_manager
        .list_volumes(&pool_id)
        .await
        .map_err(err)?
        .into_iter()
        .find(|v| v.name == name)
        .map(Json)
        .ok_or_else(|| ApiError::NotFound(format!("Volume {name} not found")))
}

// ---- VM disks on storage pools ------------------------------------------

/// A pool a VM disk can be created in (`GET /api/vms/host-options`).
#[derive(Debug, Clone, serde::Serialize, Deserialize)]
pub struct VmDiskPool {
    pub id: String,
    pub name: String,
    pub storage_type: crate::storage::StorageType,
    pub path: String,
    /// GB free.
    pub available: u64,
}

/// File-based pools hold VM disks as `<pool dir>/<vm>[-diskN].qcow2`; Ceph
/// pools as RBD images `vm-<id>-disk-N`; other block pools (ZFS/LVM/iSCSI), btrfs (subvolume per volume) and S3
/// are not offered for VM disks.
fn holds_vm_disks(p: &crate::storage::StoragePool) -> bool {
    use crate::storage::StorageType as T;
    if p.storage_type == T::Ceph {
        // Ceph RBD: the pool's `path` is the RBD pool name; disks are images.
        return p.enabled && is_rbd_pool_name(&p.path);
    }
    p.enabled
        && matches!(
            p.storage_type,
            T::Directory | T::Nfs | T::Cifs | T::GlusterFs | T::CephFs | T::Plugin(_)
        )
        && std::path::Path::new(&p.path).is_absolute()
        && std::path::Path::new(&p.path).is_dir()
}

fn is_rbd_pool_name(n: &str) -> bool {
    !n.is_empty()
        && n.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Where a new VM disk goes.
#[derive(Debug, Clone)]
pub enum DiskPlace {
    /// A directory of a file-based pool.
    Dir(std::path::PathBuf),
    /// An RBD image in this Ceph pool.
    Rbd(String),
}

/// [`holds_vm_disks`], plus for plugin pools: the plugin declares
/// `vm_disk_dir` (its activated directory may hold VM disk files).
async fn holds_vm_disks_now(state: &AppState, p: &crate::storage::StoragePool) -> bool {
    holds_vm_disks(p)
        && (p.storage_type.plugin_id().is_none()
            || state.storage_manager.plugin_holds_vm_disks(p).await)
}

/// Pools offered by the Create VM / Add disk pool selector.
pub async fn vm_disk_pools(state: &AppState) -> Vec<VmDiskPool> {
    let mut out: Vec<VmDiskPool> = Vec::new();
    for p in state.storage_manager.list_pools().await {
        if holds_vm_disks_now(state, &p).await {
            out.push(VmDiskPool {
                id: p.id,
                name: p.name,
                storage_type: p.storage_type,
                path: p.path,
                available: p.available,
            });
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Directory to create a `size_gb` VM disk in for pool `pool_id` (400 if
/// the pool can't hold VM disks or lacks the space, 404 if unknown).
pub async fn vm_disk_dir(
    state: &AppState,
    pool_id: &str,
    size_gb: u64,
) -> Result<std::path::PathBuf, ApiError> {
    match vm_disk_place(state, pool_id, size_gb).await? {
        DiskPlace::Dir(d) => Ok(d),
        DiskPlace::Rbd(_) => Err(ApiError::BadRequest(
            "this operation can't place a disk on a Ceph pool; use a directory, NFS, CIFS \
             or GlusterFS pool"
                .into(),
        )),
    }
}

/// Where to create a `size_gb` VM disk for pool `pool_id`: a directory, or
/// an RBD pool (424 when this node has no Ceph client or keyring).
pub async fn vm_disk_place(
    state: &AppState,
    pool_id: &str,
    size_gb: u64,
) -> Result<DiskPlace, ApiError> {
    let pool = state
        .storage_manager
        .get_pool(pool_id)
        .await
        .map_err(|_| ApiError::NotFound(format!("Storage pool {pool_id} not found")))?;
    if !holds_vm_disks_now(state, &pool).await {
        return Err(ApiError::BadRequest(format!(
            "Storage pool {} ({}) can't hold VM disks: use an enabled directory, NFS, \
             CIFS, GlusterFS or Ceph pool, or a plugin pool whose plugin keeps VM disks",
            pool.name,
            pool.storage_type.name()
        )));
    }
    if size_gb > pool.available {
        return Err(ApiError::BadRequest(format!(
            "Not enough space in pool {}. Requested: {}GB, Available: {}GB",
            pool.name, size_gb, pool.available
        )));
    }
    if pool.storage_type == crate::storage::StorageType::Ceph {
        crate::vm::rbd::check_client()?;
        return Ok(DiskPlace::Rbd(pool.path));
    }
    Ok(DiskPlace::Dir(std::path::PathBuf::from(&pool.path)))
}

/// Create VM: resolve each disk's `storage` pool to its directory (the VM
/// manager keeps that directory and picks the file name). Request paths
/// are never trusted; disks without a pool go to the VM storage directory.
pub async fn place_vm_disks(
    state: &AppState,
    config: &mut horcrux_common::VmConfig,
) -> Result<(), ApiError> {
    for (i, d) in config.disks.iter_mut().enumerate() {
        d.storage = d.storage.take().filter(|s| !s.trim().is_empty());
        d.path = match &d.storage {
            None => String::new(),
            Some(pool) => {
                let size = if i == 0 && d.size_gb == 0 {
                    config.disk_size
                } else {
                    d.size_gb
                };
                match vm_disk_place(state, pool, size).await? {
                    DiskPlace::Dir(d) => d.join("pending.qcow2").to_string_lossy().to_string(),
                    DiskPlace::Rbd(rbd_pool) => crate::vm::rbd::path_of(&rbd_pool, "pending"),
                }
            }
        };
    }
    Ok(())
}

/// Add disk: resolve the spec's `storage` pool to its directory.
pub async fn place_new_disk(
    state: &AppState,
    spec: &mut crate::vm::hardware::DiskSpec,
) -> Result<(), ApiError> {
    spec.storage = spec.storage.take().filter(|s| !s.trim().is_empty());
    spec.dir = None;
    spec.rbd_pool = None;
    if let Some(pool) = &spec.storage {
        match vm_disk_place(state, pool, spec.size_gb).await? {
            DiskPlace::Dir(d) => spec.dir = Some(d),
            DiskPlace::Rbd(p) => spec.rbd_pool = Some(p),
        }
    }
    Ok(())
}

/// The pool and the location of its volume `name`, 404 for an unknown pool.
async fn pool_location(state: &AppState, pool_id: &str, name: &str) -> Result<String, ApiError> {
    let pool = state
        .storage_manager
        .get_pool(pool_id)
        .await
        .map_err(|_| ApiError::NotFound(format!("Storage pool {pool_id} not found")))?;
    state
        .storage_manager
        .volume_location_of(&pool, name)
        .await
        .map_err(err)
}

async fn list_snapshots(
    State(state): State<Arc<AppState>>,
    Path((pool_id, name)): Path<(String, String)>,
) -> Result<Json<crate::storage::lvm_chain::ChainView>, ApiError> {
    check_name(&name)?;
    pool_location(&state, &pool_id, &name).await?;
    Ok(Json(
        state
            .storage_manager
            .volume_snapshots(&pool_id, &name)
            .await
            .map_err(err)?,
    ))
}

#[derive(Debug, Deserialize)]
pub struct CreateSnapshotRequest {
    pub name: String,
}

async fn create_snapshot(
    State(state): State<Arc<AppState>>,
    Path((pool_id, name)): Path<(String, String)>,
    Json(req): Json<CreateSnapshotRequest>,
) -> Result<
    (
        axum::http::StatusCode,
        Json<crate::storage::lvm_chain::ChainView>,
    ),
    ApiError,
> {
    check_name(&name)?;
    check_name(&req.name)?;
    let location = pool_location(&state, &pool_id, &name).await?;
    refuse_in_use(&state, &name, &location, "snapshot the VM instead").await?;
    state
        .storage_manager
        .create_snapshot(&pool_id, &name, &req.name)
        .await
        .map_err(err)?;
    Ok((
        axum::http::StatusCode::CREATED,
        Json(
            state
                .storage_manager
                .volume_snapshots(&pool_id, &name)
                .await
                .map_err(err)?,
        ),
    ))
}

async fn delete_snapshot(
    State(state): State<Arc<AppState>>,
    Path((pool_id, name, snap)): Path<(String, String, String)>,
) -> Result<Json<crate::storage::lvm_chain::ChainView>, ApiError> {
    check_name(&name)?;
    check_name(&snap)?;
    let location = pool_location(&state, &pool_id, &name).await?;
    refuse_in_use(&state, &name, &location, "stop the VM first").await?;
    state
        .storage_manager
        .delete_volume_snapshot(&pool_id, &name, &snap)
        .await
        .map_err(err)?;
    Ok(Json(
        state
            .storage_manager
            .volume_snapshots(&pool_id, &name)
            .await
            .map_err(err)?,
    ))
}

async fn rollback_snapshot(
    State(state): State<Arc<AppState>>,
    Path((pool_id, name, snap)): Path<(String, String, String)>,
) -> Result<Json<crate::storage::lvm_chain::ChainView>, ApiError> {
    check_name(&name)?;
    check_name(&snap)?;
    let location = pool_location(&state, &pool_id, &name).await?;
    refuse_in_use(&state, &name, &location, "stop the VM first").await?;
    state
        .storage_manager
        .restore_snapshot(&pool_id, &name, &snap)
        .await
        .map_err(err)?;
    Ok(Json(
        state
            .storage_manager
            .volume_snapshots(&pool_id, &name)
            .await
            .map_err(err)?,
    ))
}
