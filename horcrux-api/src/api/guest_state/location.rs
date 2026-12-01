//! The encrypted place saved guest memory goes to, created by default.
//!
//! Saved memory may only be written to encrypted storage (crypt.rs), so a node
//! whose data directory sits on plain storage would refuse every save and
//! shut its guests down at host shutdown. This module makes the default work
//! without the administrator doing anything:
//!
//! * **ZFS** (the Horcrux installer's layout): a natively encrypted dataset
//!   `<pool>/horcrux/saved-state` (aes-256-gcm, raw key) mounted at the
//!   default save directory `<data dir>/saved-state/data`.
//! * **Anything else**: a LUKS2 volume in a file (`<data dir>/saved-state/
//!   store.img`) with ext4 on it, mounted at the same directory.
//!
//! The key is a root-only key file (`/etc/horcrux/saved-state.key`, 0400)
//! so the storage unlocks by itself at boot, before the guests are resumed
//! (the host must come back unattended: an ephemeral key would not survive the
//! reboot the save is for). Honest limit: the key lives on the host, so this
//! protects the saved memory when the dataset/image or the disk is copied,
//! cloned, replicated or sent off the host, not against someone with root on
//! the running host.
//!
//! Creation runs at the first manager start ([`auto_provision`]), from the
//! Guest Power page ("Create encrypted save location"), the CLI
//! (`horcrux power save-location create`) and the API
//! (`POST /api/nodes/guest-power/save-location`). Unlocking at boot is
//! [`ensure_unlocked`], called before every boot pass.
use super::crypt::{self, Probe};
use super::engine;
use super::policy;
use crate::AppState;
use horcrux_common::{Error, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tracing::{info, warn};

pub const KEY_FILE: &str = "/etc/horcrux/saved-state.key";
const GIB: u64 = 1024 * 1024 * 1024;
/// Smallest and largest automatic size of the save location.
const MIN_SIZE: u64 = 8 * GIB;
/// Marker: this node's save location was already provisioned (or the
/// administrator removed it on purpose) - the manager never redoes it.
const AUTO_MARKER: &str = ".save-location-auto";
const PURPOSE_PROP: &str = "com.horcrux:purpose";
const LUKS_NAME: &str = "horcrux-saved-state";

/// What was created (persisted next to the state, outside the mount).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    /// `zfs` | `luks`
    pub method: String,
    /// ZFS dataset (method zfs).
    #[serde(default)]
    pub dataset: Option<String>,
    /// LUKS container file (method luks).
    #[serde(default)]
    pub image: Option<String>,
    pub mountpoint: String,
    pub key_file: String,
    /// `keyfile` (root-only key on the host).
    pub key_protection: String,
    pub size_bytes: u64,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct LocationStatus {
    /// The node's save target is encrypted and available right now.
    pub ready: bool,
    /// The save directory the node uses.
    pub target: String,
    pub probe: Probe,
    /// What an earlier create made on this node.
    pub record: Option<Record>,
    /// "Create encrypted save location" would work here.
    pub can_create: bool,
    /// zfs | luks (what create would use)
    pub method: Option<String>,
    pub dataset: Option<String>,
    pub mountpoint: Option<String>,
    pub size_bytes: Option<u64>,
    pub key_protection: String,
    /// What create (or unlock) will do, one sentence.
    pub plan: Option<String>,
    /// Why create cannot run here.
    pub blocker: Option<String>,
    /// The one-line fix for the administrator when not ready.
    pub fix: Option<String>,
}

// ------------------------------------------------------------ pure helpers

/// The ZFS pool of a mount source (`rpool/ROOT/x` -> `rpool`).
pub fn pool_of(dataset: &str) -> &str {
    dataset.split('/').next().unwrap_or(dataset)
}

/// Dataset name for the saved states of a pool.
pub fn dataset_for(pool: &str) -> String {
    format!("{pool}/horcrux/saved-state")
}

/// Size of the save location: twice the memory of all guests (every guest
/// saved at once, plus device state and a margin), at least 8 GiB, never
/// more than half of what the pool has free. `None` = not enough room.
pub fn suggest_size(total_guest_mem_mb: u64, avail_bytes: u64) -> Option<u64> {
    let want = (total_guest_mem_mb * 1024 * 1024 * 2).max(MIN_SIZE);
    let size = want.min(avail_bytes / 2);
    // below 2 GiB not even a small guest fits
    (size >= 2 * GIB).then_some(size)
}

/// `zfs create` arguments of the encrypted dataset.
pub fn zfs_create_args(dataset: &str, mountpoint: &str, key_file: &str, quota: u64) -> Vec<String> {
    let mut a: Vec<String> = [
        "create",
        "-o",
        "encryption=aes-256-gcm",
        "-o",
        "keyformat=raw",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    for (k, v) in [
        ("keylocation", format!("file://{key_file}")),
        ("mountpoint", mountpoint.to_string()),
        ("atime", "off".to_string()),
        ("quota", quota.to_string()),
        (PURPOSE_PROP, "saved-state".to_string()),
    ] {
        a.push("-o".into());
        a.push(format!("{k}={v}"));
    }
    a.push(dataset.to_string());
    a
}

/// `cryptsetup luksFormat` arguments of the file-backed volume.
pub fn luks_format_args(image: &str, key_file: &str) -> Vec<String> {
    [
        "luksFormat",
        "--batch-mode",
        "--type",
        "luks2",
        "--cipher",
        "aes-xts-plain64",
        "--key-size",
        "512",
        "--pbkdf",
        "pbkdf2",
        "--pbkdf-force-iterations",
        "1000",
        "--key-file",
        key_file,
        image,
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// One sentence describing what create does.
pub fn describe_plan(method: &str, target: &str, mountpoint: &str, size: u64) -> String {
    let gib = size as f64 / GIB as f64;
    match method {
        "zfs" => format!(
            "create the natively encrypted ZFS dataset {target} (aes-256-gcm, {gib:.0} GiB quota) \
             mounted at {mountpoint}, with a root-only key file that unlocks it at boot"
        ),
        _ => format!(
            "create a {gib:.0} GiB LUKS2 volume in {target}, formatted ext4 and mounted at \
             {mountpoint}, with a root-only key file that unlocks it at boot"
        ),
    }
}

// ---------------------------------------------------------------- helpers

fn key_file() -> PathBuf {
    std::env::var_os("HORCRUX_SAVE_KEY_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(KEY_FILE))
}

fn record_path(state: &AppState) -> PathBuf {
    state
        .config
        .paths
        .data_dir
        .join("saved-state")
        .join("location.json")
}

fn marker_path(state: &AppState) -> PathBuf {
    state
        .config
        .paths
        .data_dir
        .join("saved-state")
        .join(AUTO_MARKER)
}

pub fn load_record(state: &AppState) -> Option<Record> {
    std::fs::read_to_string(record_path(state))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
}

fn write_record(state: &AppState, r: &Record) -> Result<()> {
    let p = record_path(state);
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(r).unwrap_or_default())?;
    std::fs::rename(&tmp, &p)?;
    Ok(())
}

/// Run a host tool, returning stdout, or its stderr as the error.
async fn tool(bin: &str, args: &[String], secs: u64) -> std::result::Result<String, String> {
    let fut = tokio::process::Command::new(bin)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output();
    let o = tokio::time::timeout(Duration::from_secs(secs), fut)
        .await
        .map_err(|_| format!("{bin} did not finish within {secs} s"))?
        .map_err(|e| format!("cannot run {bin}: {e}"))?;
    if o.status.success() {
        Ok(String::from_utf8_lossy(&o.stdout).into_owned())
    } else {
        let e = String::from_utf8_lossy(&o.stderr);
        Err(format!(
            "{bin} {}: {}",
            args.first().map(String::as_str).unwrap_or(""),
            e.trim()
        ))
    }
}

async fn tool_ok(bin: &str, args: &[&str]) -> Option<String> {
    let a: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    tool(bin, &a, 20).await.ok()
}

fn which(bin: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| {
            std::env::split_paths(&p)
                .chain(["/sbin", "/usr/sbin"].iter().map(PathBuf::from))
                .any(|d| d.join(bin).is_file())
        })
        .unwrap_or(false)
}

fn in_container() -> bool {
    Path::new("/.dockerenv").exists() || Path::new("/run/.containerenv").exists()
}

async fn total_guest_mem_mb(state: &Arc<AppState>) -> u64 {
    engine::list_guests(state)
        .await
        .iter()
        .map(|g| g.memory_mb)
        .sum()
}

/// What the default save directory of this node is.
async fn target_dir(state: &Arc<AppState>) -> PathBuf {
    let node = policy::load_node(state).await;
    node.save_dir
        .as_deref()
        .filter(|d| !d.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| policy::default_save_dir(state))
}

struct Where {
    /// zfs | other
    fs: String,
    /// mount source (the dataset for zfs)
    src: String,
}

async fn where_is(dir: &Path) -> Option<Where> {
    let mut p = dir;
    while !p.exists() {
        p = p.parent()?;
    }
    let out = tool_ok(
        "findmnt",
        &["-n", "-o", "SOURCE,FSTYPE", "-T", &p.to_string_lossy()],
    )
    .await?;
    let (src, fs) = crypt::parse_findmnt(&out)?;
    Some(Where {
        fs: if fs == "zfs" {
            "zfs".into()
        } else {
            "other".into()
        },
        src,
    })
}

// ----------------------------------------------------------------- status

/// What the save location is, and what create would do about it.
pub async fn status(state: &Arc<AppState>) -> LocationStatus {
    let target = target_dir(state).await;
    let probe = crypt::probe(&target).await;
    let record = load_record(state);
    let mut st = LocationStatus {
        ready: probe.encrypted,
        target: target.to_string_lossy().into_owned(),
        probe: probe.clone(),
        record: record.clone(),
        can_create: false,
        method: None,
        dataset: None,
        mountpoint: None,
        size_bytes: None,
        key_protection: "keyfile".into(),
        plan: None,
        blocker: None,
        fix: None,
    };
    if st.ready {
        return st;
    }
    // A location we created that is merely locked/unmounted: unlock it.
    if let Some(r) = &record {
        st.can_create = true;
        st.method = Some(r.method.clone());
        st.dataset = r.dataset.clone();
        st.mountpoint = Some(r.mountpoint.clone());
        st.plan = Some(format!(
            "unlock and mount the saved-state storage ({}) at {}",
            r.dataset.as_deref().or(r.image.as_deref()).unwrap_or("?"),
            r.mountpoint
        ));
        st.fix = Some(fix_text());
        return st;
    }
    match plan_create(state).await {
        Ok(p) => {
            st.can_create = true;
            st.plan = Some(describe_plan(&p.method, &p.name, &p.mountpoint, p.size));
            st.method = Some(p.method);
            st.dataset = p.dataset;
            st.mountpoint = Some(p.mountpoint);
            st.size_bytes = Some(p.size);
            st.fix = Some(fix_text());
        }
        Err(why) => {
            st.fix = Some(format!(
                "{why}. Put the save directory on natively encrypted ZFS or a LUKS volume by hand \
                 and set 'Save states to' there"
            ));
            st.blocker = Some(why);
        }
    }
    st
}

fn fix_text() -> String {
    "Guest Power page > \"Create encrypted save location\" (CLI: horcrux power save-location create)"
        .into()
}

struct Plan {
    method: String,
    /// dataset (zfs) or image path (luks)
    name: String,
    dataset: Option<String>,
    image: Option<String>,
    mountpoint: String,
    size: u64,
    parent_missing: bool,
}

async fn plan_create(state: &Arc<AppState>) -> std::result::Result<Plan, String> {
    let mountpoint = policy::default_save_dir(state);
    let mount_s = mountpoint.to_string_lossy().into_owned();
    // ZFS and mount refuse (or hide) a non-empty directory
    let non_empty = mountpoint
        .read_dir()
        .map(|mut d| d.next().is_some())
        .unwrap_or(false);
    if non_empty && tool_ok("findmnt", &["-n", "-M", &mount_s]).await.is_none() {
        return Err(format!(
            "{mount_s} is not empty (a save there was left behind?); move its contents away"
        ));
    }
    let mem_mb = total_guest_mem_mb(state).await;
    let w = where_is(&state.config.paths.data_dir)
        .await
        .ok_or("cannot tell what the data directory is stored on")?;
    if w.fs == "zfs" {
        if !which("zfs") {
            return Err("the zfs tool is not installed".into());
        }
        let pool = pool_of(&w.src).to_string();
        let ds = dataset_for(&pool);
        if tool_ok("zfs", &["list", "-H", "-o", "name", &ds])
            .await
            .is_some()
        {
            return Err(format!(
                "the dataset {ds} exists but is not the node's save target (it is not encrypted, \
                 or not mounted at {mount_s})"
            ));
        }
        let parent = format!("{pool}/horcrux");
        let parent_exists = tool_ok("zfs", &["list", "-H", "-o", "name", &parent])
            .await
            .is_some();
        let avail_of = if parent_exists {
            parent.as_str()
        } else {
            pool.as_str()
        };
        let avail: u64 = tool_ok("zfs", &["get", "-Hp", "-o", "value", "available", avail_of])
            .await
            .and_then(|o| o.trim().parse().ok())
            .ok_or_else(|| format!("cannot read the free space of {avail_of}"))?;
        let size = suggest_size(mem_mb, avail).ok_or_else(|| {
            format!(
                "pool {pool} has too little free space ({} GiB) for the saved memory of the guests",
                avail / GIB
            )
        })?;
        return Ok(Plan {
            method: "zfs".into(),
            name: ds.clone(),
            dataset: Some(ds),
            image: None,
            mountpoint: mount_s,
            size,
            parent_missing: !parent_exists,
        });
    }
    // not ZFS: LUKS in a file under the data directory
    if !which("cryptsetup") {
        return Err("cryptsetup is not installed (Gentoo: emerge sys-fs/cryptsetup)".into());
    }
    if !Path::new("/dev/mapper/control").exists() && !Path::new("/dev/mapper").exists() {
        return Err("the device-mapper (dm-crypt) is not available on this host".into());
    }
    let image = state
        .config
        .paths
        .data_dir
        .join("saved-state")
        .join("store.img");
    let avail = free_bytes(image.parent().unwrap_or(Path::new("/")));
    let size = suggest_size(mem_mb, avail).ok_or_else(|| {
        format!(
            "{} has too little free space ({} GiB) for the saved memory of the guests",
            state.config.paths.data_dir.display(),
            avail / GIB
        )
    })?;
    Ok(Plan {
        method: "luks".into(),
        name: image.to_string_lossy().into_owned(),
        dataset: None,
        image: Some(image.to_string_lossy().into_owned()),
        mountpoint: mount_s,
        size,
        parent_missing: false,
    })
}

// statvfs field widths differ by platform (u32 on 32-bit): the casts are needed there
#[allow(clippy::unnecessary_cast)]
fn free_bytes(dir: &Path) -> u64 {
    let mut p = dir;
    while !p.exists() {
        match p.parent() {
            Some(q) => p = q,
            None => return 0,
        }
    }
    nix::sys::statvfs::statvfs(p)
        .map(|s| s.blocks_available() as u64 * s.fragment_size() as u64)
        .unwrap_or(0)
}

// ----------------------------------------------------------------- create

fn ensure_key_file() -> Result<PathBuf> {
    let p = key_file();
    if p.exists() {
        return Ok(p);
    }
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    let mut bytes = [0u8; 32];
    rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut bytes);
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o400)
        .open(&p)?;
    f.write_all(&bytes)?;
    Ok(p)
}

fn private_dir(dir: &str) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
}

/// Create the encrypted save location (or unlock the one that exists), point
/// the node at it, and return the new status. Idempotent.
pub async fn create(state: &Arc<AppState>) -> Result<LocationStatus> {
    let before = status(state).await;
    if before.ready {
        return Ok(before);
    }
    if load_record(state).is_some() {
        ensure_unlocked(state).await?;
        let after = status(state).await;
        if after.ready {
            return Ok(after);
        }
        return Err(Error::System(format!(
            "the saved-state storage is set up but not usable: {}",
            after.probe.detail
        )));
    }
    let plan = plan_create(state).await.map_err(Error::Conflict)?;
    let key = ensure_key_file()?;
    let key_s = key.to_string_lossy().into_owned();
    let rec = match plan.method.as_str() {
        "zfs" => {
            let ds = plan.dataset.clone().unwrap_or_default();
            if plan.parent_missing {
                let pool = pool_of(&ds).to_string();
                tool(
                    "zfs",
                    &[
                        "create".into(),
                        "-o".into(),
                        "canmount=off".into(),
                        "-o".into(),
                        "mountpoint=none".into(),
                        format!("{pool}/horcrux"),
                    ],
                    60,
                )
                .await
                .map_err(Error::System)?;
            }
            tool(
                "zfs",
                &zfs_create_args(&ds, &plan.mountpoint, &key_s, plan.size),
                120,
            )
            .await
            .map_err(Error::System)?;
            Record {
                method: "zfs".into(),
                dataset: Some(ds),
                image: None,
                mountpoint: plan.mountpoint.clone(),
                key_file: key_s,
                key_protection: "keyfile".into(),
                size_bytes: plan.size,
                created_at: chrono::Utc::now().to_rfc3339(),
            }
        }
        _ => {
            let image = plan.image.clone().unwrap_or_default();
            create_luks(&image, &key_s, plan.size, &plan.mountpoint).await?;
            Record {
                method: "luks".into(),
                dataset: None,
                image: Some(image),
                mountpoint: plan.mountpoint.clone(),
                key_file: key_s,
                key_protection: "keyfile".into(),
                size_bytes: plan.size,
                created_at: chrono::Utc::now().to_rfc3339(),
            }
        }
    };
    private_dir(&plan.mountpoint);
    write_record(state, &rec)?;
    let _ = std::fs::write(marker_path(state), b"created\n");
    // Point the node at it when it was set to somewhere else.
    let mut node = policy::load_node(state).await;
    if node
        .save_dir
        .as_deref()
        .is_some_and(|d| !d.trim().is_empty() && d != plan.mountpoint)
    {
        node.save_dir = Some(plan.mountpoint.clone());
        policy::save_node(state, &node).await?;
    }
    info!(
        "guest power: encrypted save location created ({} at {})",
        rec.dataset
            .as_deref()
            .or(rec.image.as_deref())
            .unwrap_or("?"),
        rec.mountpoint
    );
    let after = status(state).await;
    if !after.ready {
        return Err(Error::System(format!(
            "the save location was created but is not usable: {}",
            after.probe.detail
        )));
    }
    Ok(after)
}

async fn create_luks(image: &str, key: &str, size: u64, mountpoint: &str) -> Result<()> {
    // fallocate (not sparse): the space must exist when the guests are saved
    tool(
        "fallocate",
        &["-l".into(), size.to_string(), image.to_string()],
        120,
    )
    .await
    .map_err(Error::System)?;
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(image, std::fs::Permissions::from_mode(0o600));
    }
    let fail = |e: String| {
        let _ = std::fs::remove_file(image);
        Error::System(e)
    };
    tool("cryptsetup", &luks_format_args(image, key), 120)
        .await
        .map_err(fail)?;
    tool(
        "cryptsetup",
        &[
            "open".into(),
            "--key-file".into(),
            key.to_string(),
            image.to_string(),
            LUKS_NAME.into(),
        ],
        60,
    )
    .await
    .map_err(fail)?;
    let dev = format!("/dev/mapper/{LUKS_NAME}");
    if let Err(e) = tool(
        "mkfs.ext4",
        &["-q".into(), "-m".into(), "0".into(), dev.clone()],
        120,
    )
    .await
    {
        let _ = tool("cryptsetup", &["close".into(), LUKS_NAME.into()], 30).await;
        return Err(fail(e));
    }
    std::fs::create_dir_all(mountpoint)?;
    if let Err(e) = tool("mount", &[dev, mountpoint.to_string()], 30).await {
        let _ = tool("cryptsetup", &["close".into(), LUKS_NAME.into()], 30).await;
        return Err(fail(e));
    }
    Ok(())
}

// ----------------------------------------------------------------- unlock

/// Make sure the save location this node created is unlocked and mounted
/// (boot, and any time it was unloaded). Does nothing when there is none.
pub async fn ensure_unlocked(state: &Arc<AppState>) -> Result<()> {
    let Some(r) = load_record(state) else {
        return Ok(());
    };
    match r.method.as_str() {
        "zfs" => {
            let ds = r.dataset.clone().unwrap_or_default();
            let keystatus = tool_ok("zfs", &["get", "-H", "-o", "value", "keystatus", &ds])
                .await
                .map(|s| s.trim().to_string());
            let Some(keystatus) = keystatus else {
                return Err(Error::System(format!(
                    "the saved-state dataset {ds} does not exist (pool not imported?)"
                )));
            };
            if keystatus != "available" {
                tool("zfs", &["load-key".into(), ds.clone()], 60)
                    .await
                    .map_err(Error::System)?;
            }
            let mounted = tool_ok("zfs", &["get", "-H", "-o", "value", "mounted", &ds])
                .await
                .is_some_and(|s| s.trim() == "yes");
            if !mounted {
                tool("zfs", &["mount".into(), ds.clone()], 60)
                    .await
                    .map_err(Error::System)?;
            }
            private_dir(&r.mountpoint);
        }
        _ => {
            let image = r.image.clone().unwrap_or_default();
            let dev = format!("/dev/mapper/{LUKS_NAME}");
            if !Path::new(&dev).exists() {
                tool(
                    "cryptsetup",
                    &[
                        "open".into(),
                        "--key-file".into(),
                        r.key_file.clone(),
                        image,
                        LUKS_NAME.into(),
                    ],
                    60,
                )
                .await
                .map_err(Error::System)?;
            }
            let mounted = tool_ok("findmnt", &["-n", "-o", "SOURCE", "-M", &r.mountpoint])
                .await
                .is_some_and(|s| !s.trim().is_empty());
            if !mounted {
                std::fs::create_dir_all(&r.mountpoint)?;
                tool("mount", &[dev, r.mountpoint.clone()], 30)
                    .await
                    .map_err(Error::System)?;
            }
            private_dir(&r.mountpoint);
        }
    }
    Ok(())
}

// ------------------------------------------------------------ auto create

/// First-start default: create the encrypted save location when the node has
/// none (so "Save state" works out of the box). Never runs where the
/// administrator accepted unencrypted saves, set `HORCRUX_SAVE_LOCATION_AUTO=0`,
/// or in a container (no host storage to encrypt). Never fails the manager.
pub async fn auto_provision(state: &Arc<AppState>) {
    if std::env::var("HORCRUX_SAVE_LOCATION_AUTO").as_deref() == Ok("0") {
        return;
    }
    if marker_path(state).exists() {
        // already created once: only make sure it is unlocked
        if let Err(e) = ensure_unlocked(state).await {
            warn!("guest power: unlocking the saved-state storage: {e}");
        }
        return;
    }
    let node = policy::load_node(state).await;
    if node.save_encryption != policy::SaveEncryption::Require {
        return;
    }
    let st = status(state).await;
    if st.ready || !st.can_create {
        if let Some(why) = &st.blocker {
            info!("guest power: no encrypted save location created: {why}");
        }
        return;
    }
    // a LUKS file on an arbitrary root is only created on a real host
    if st.method.as_deref() == Some("luks") && in_container() {
        return;
    }
    match create(state).await {
        Ok(s) => info!(
            "guest power: save location ready ({})",
            s.plan.unwrap_or_default()
        ),
        Err(e) => warn!("guest power: creating the encrypted save location failed: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pool_and_dataset_names() {
        assert_eq!(pool_of("rpool/ROOT/horcrux-1"), "rpool");
        assert_eq!(pool_of("tank"), "tank");
        assert_eq!(dataset_for("rpool"), "rpool/horcrux/saved-state");
    }

    #[test]
    fn size_is_twice_the_guest_memory_within_limits() {
        // 16 GiB of guests -> 32 GiB
        assert_eq!(suggest_size(16 * 1024, 300 * GIB), Some(32 * GIB));
        // tiny guests -> the 8 GiB floor
        assert_eq!(suggest_size(1024, 300 * GIB), Some(8 * GIB));
        // never more than half the free space
        assert_eq!(suggest_size(64 * 1024, 40 * GIB), Some(20 * GIB));
        // no room at all
        assert_eq!(suggest_size(1024, 3 * GIB), None);
    }

    #[test]
    fn zfs_dataset_is_natively_encrypted_with_the_key_file() {
        let a = zfs_create_args(
            "rpool/horcrux/saved-state",
            "/v/ss/data",
            "/etc/horcrux/k",
            32 * GIB,
        );
        let s = a.join(" ");
        assert!(s.starts_with("create -o encryption=aes-256-gcm -o keyformat=raw"));
        assert!(s.contains("keylocation=file:///etc/horcrux/k"));
        assert!(s.contains("mountpoint=/v/ss/data"));
        assert!(s.contains(&format!("quota={}", 32 * GIB)));
        assert!(s.contains("com.horcrux:purpose=saved-state"));
        assert_eq!(a.last().unwrap(), "rpool/horcrux/saved-state");
    }

    #[test]
    fn luks_is_luks2_aes_xts_with_a_key_file() {
        let a = luks_format_args("/v/store.img", "/etc/horcrux/k");
        let s = a.join(" ");
        assert!(s.contains("--type luks2") && s.contains("aes-xts-plain64"));
        assert!(s.contains("--key-file /etc/horcrux/k"));
        assert_eq!(a.last().unwrap(), "/v/store.img");
        // the key is 256 random bits, so a cheap KDF is as strong as a slow one
        assert!(s.contains("--pbkdf pbkdf2"));
    }

    #[test]
    fn plan_text_names_the_target_and_the_unlock() {
        let z = describe_plan("zfs", "rpool/horcrux/saved-state", "/d", 32 * GIB);
        assert!(z.contains("rpool/horcrux/saved-state") && z.contains("unlocks it at boot"));
        let l = describe_plan("luks", "/v/store.img", "/d", 8 * GIB);
        assert!(l.contains("LUKS2") && l.contains("8 GiB"));
    }

    #[test]
    fn key_file_is_created_once_and_private() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("k");
        std::env::set_var("HORCRUX_SAVE_KEY_FILE", &p);
        let a = ensure_key_file().unwrap();
        let first = std::fs::read(&a).unwrap();
        assert_eq!(first.len(), 32);
        assert_eq!(
            std::fs::metadata(&a).unwrap().permissions().mode() & 0o777,
            0o400
        );
        // never regenerated: the data it unlocks would be lost
        ensure_key_file().unwrap();
        assert_eq!(std::fs::read(&a).unwrap(), first);
        std::env::remove_var("HORCRUX_SAVE_KEY_FILE");
    }

    #[test]
    fn record_round_trips() {
        let r = Record {
            method: "zfs".into(),
            dataset: Some("rpool/horcrux/saved-state".into()),
            image: None,
            mountpoint: "/d".into(),
            key_file: KEY_FILE.into(),
            key_protection: "keyfile".into(),
            size_bytes: 8 * GIB,
            created_at: "2026-01-01T00:00:00Z".into(),
        };
        let j = serde_json::to_string(&r).unwrap();
        assert_eq!(serde_json::from_str::<Record>(&j).unwrap(), r);
    }
}
