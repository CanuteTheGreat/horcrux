//! Family 3, storage: ZFS.
//!
//! One verb per operation, on typed names, never an argument list from the caller. What the helper checks before anything that
//! changes or destroys data (`enforce` on, i.e. in the daemon; a root API that runs the operations itself keeps today's behaviour):
//!
//! 1. **Root.** The dataset must lie strictly below a name of the policy's `zfs_roots` (root-owned file). Pools, the system datasets
//!    and other products' datasets are not below one; an empty list refuses everything.
//! 2. **Mark.** Destroy, rollback, resize, snapshot removal, overwrite by receive and clone sources need the helper's own mark
//!    `horcrux:managed=1`, set *locally* on that dataset (an inherited value does not count: a dataset another tool created below a
//!    marked one is not Horcrux's). The helper sets the mark when it creates a volume, clone or receive target; the installer's
//!    `horcrux-helperd adopt` sets it on what older Horcrux versions created. Only root can set a user property.
//! 3. **In use.** A volume a running VM holds (the VM ledger), that is mounted, swapped on, or has another block device stacked on
//!    it is never destroyed, rolled back or resized.
//! 4. **Dependents.** `zfs destroy` is never given `-f`, `-R` or `-p`: a dataset with clones outside the request is refused by ZFS.
use super::own::{self, run};
use super::{Ctx, OpError, OpResult};
use crate::paths::{self, Kind, Want};
use crate::proto::{
    AbsPath, PoolName, SnapLabel, VmId, ZfsAdoptStep, ZfsCompression, ZfsName, ZfsQuery,
};
use std::path::{Path, PathBuf};

pub const MARK: &str = "horcrux:managed";

/// The program: the test stand-in of the context, else `$HORCRUX_ZFS_BIN` (an unusual install, or a test), else `zfs`.
fn tool(set: &[String], var: &str, default: &str) -> Vec<String> {
    if !set.is_empty() {
        return set.to_vec();
    }
    vec![std::env::var(var)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default.to_string())]
}
fn zfs_tool(ctx: &Ctx) -> Vec<String> {
    tool(&ctx.store.zfs, "HORCRUX_ZFS_BIN", "zfs")
}
pub(super) fn zfs(ctx: &Ctx, args: &[&str]) -> Result<String, OpError> {
    run(&zfs_tool(ctx), args)
}
pub(super) fn zpool(ctx: &Ctx, args: &[&str]) -> Result<String, OpError> {
    run(&tool(&ctx.store.zpool, "HORCRUX_ZPOOL_BIN", "zpool"), args)
}

/// Strictly below a root (`tank/horcrux/x` below `tank/horcrux`; `tank/x` below `tank`).
fn below(root: &str, name: &str) -> bool {
    name.len() > root.len() && name.starts_with(root) && name.as_bytes()[root.len()] == b'/'
}

pub(super) fn under_root(ctx: &Ctx, name: &ZfsName) -> Result<(), OpError> {
    if !ctx.enforce {
        return Ok(());
    }
    if ctx.policy.zfs_roots.is_empty() {
        return Err(OpError::refused(
            "the helper policy lists no ZFS root (zfs_roots in /etc/horcrux/helper/policy.toml): ZFS changes are refused",
        ));
    }
    if ctx.policy.zfs_roots.iter().any(|r| below(r, name.as_str())) {
        Ok(())
    } else {
        Err(OpError::refused(format!(
            "{} is not below a ZFS root the policy allows ({})",
            name.as_str(),
            ctx.policy.zfs_roots.join(", ")
        )))
    }
}

/// Info about a dataset: it is a root, below one, or above one (a pool that holds a root). Reads only.
pub(super) fn readable(ctx: &Ctx, name: &str) -> Result<(), OpError> {
    if !ctx.enforce {
        return Ok(());
    }
    let ok = ctx
        .policy
        .zfs_roots
        .iter()
        .any(|r| r == name || below(r, name) || below(name, r));
    if ok {
        Ok(())
    } else {
        Err(OpError::refused(format!(
            "{name} is not a ZFS dataset Horcrux manages"
        )))
    }
}

/// Parse the answer of `zfs get -H -o name,value,source MARK ...`: every row must be `1` and `local`.
fn all_marked(text: &str) -> Result<(), String> {
    let mut n = 0;
    for l in text.lines() {
        let f: Vec<&str> = l.split('\t').collect();
        if f.len() != 3 {
            return Err(format!("unexpected answer from zfs: {l:?}"));
        }
        n += 1;
        if f[1] != "1" || f[2] != "local" {
            return Err(format!("{} does not carry the Horcrux mark", f[0]));
        }
    }
    if n == 0 {
        Err("dataset not found".into())
    } else {
        Ok(())
    }
}

/// The dataset (and, with `recursive`, everything below it) is Horcrux's own.
pub(super) fn require_managed(ctx: &Ctx, name: &str, recursive: bool) -> Result<(), OpError> {
    if !ctx.enforce {
        return Ok(());
    }
    let mut a = vec![
        "get",
        "-H",
        "-o",
        "name,value,source",
        "-t",
        "filesystem,volume",
    ];
    if recursive {
        a.push("-r");
    }
    a.extend(["--", MARK, name]);
    let out = zfs(ctx, &a)?;
    all_marked(&out).map_err(|e| {
        OpError::refused(format!(
            "{name}: {e}: the helper only changes datasets it created or adopted"
        ))
    })
}

fn zvol_path(ctx: &Ctx, name: &str) -> PathBuf {
    // `/dev/zvol` is where udev puts them; tests point `Policy` devices elsewhere with a symlink farm
    ctx.store.dev_zvol.join(name)
}

/// Refuse when a volume (or a volume below this dataset) is held by a running VM, mounted or stacked on.
fn require_idle(ctx: &Ctx, name: &str, recursive: bool) -> Result<(), OpError> {
    if !ctx.enforce {
        return Ok(());
    }
    let mut a = vec![
        "list",
        "-H",
        "-o",
        "name,type,mounted",
        "-t",
        "filesystem,volume",
    ];
    if recursive {
        a.push("-r");
    }
    a.extend(["--", name]);
    let out = zfs(ctx, &a)?;
    for l in out.lines() {
        let f: Vec<&str> = l.split('\t').collect();
        if f.len() != 3 {
            continue;
        }
        if f[1] == "volume" {
            if let Some(why) = own::device_in_use(ctx, &zvol_path(ctx, f[0])) {
                return Err(OpError::refused(why));
            }
        } else if f[2] == "yes" {
            return Err(OpError::refused(format!("{} is mounted", f[0])));
        }
    }
    Ok(())
}

pub fn volume_create(
    ctx: &Ctx,
    dataset: &ZfsName,
    size_bytes: u64,
    sparse: bool,
    vm: Option<&VmId>,
) -> OpResult {
    under_root(ctx, dataset)?;
    let size = size_bytes.to_string();
    let mark = format!("{MARK}=1");
    let mut a = vec!["create"];
    if sparse {
        a.push("-s");
    }
    a.extend(["-o", &mark, "-V", &size, "--", dataset.as_str()]);
    zfs(ctx, &a)?;
    let dev = zvol_path(ctx, dataset.as_str());
    if let Some(vm) = vm {
        let r = own::record_owner(ctx, &dev, vm.as_str());
        if ctx.enforce {
            // a volume nobody can be said to own would be an open door: undo it
            if let Err(e) = r {
                let _ = zfs(ctx, &["destroy", "--", dataset.as_str()]);
                return Err(e);
            }
        }
    }
    Ok(serde_json::json!({"device": dev.to_string_lossy()}))
}

pub fn destroy(ctx: &Ctx, dataset: &ZfsName, recursive: bool) -> OpResult {
    under_root(ctx, dataset)?;
    require_managed(ctx, dataset.as_str(), recursive)?;
    require_idle(ctx, dataset.as_str(), recursive)?;
    let mut a = vec!["destroy"];
    if recursive {
        a.push("-r");
    }
    a.extend(["--", dataset.as_str()]);
    zfs(ctx, &a)?;
    own::forget_owner(ctx, &zvol_path(ctx, dataset.as_str()));
    Ok(serde_json::Value::Null)
}

fn snap_name(d: &ZfsName, s: &SnapLabel) -> String {
    format!("{}@{}", d.as_str(), s.as_str())
}

pub fn snapshot(ctx: &Ctx, dataset: &ZfsName, snap: &SnapLabel) -> OpResult {
    under_root(ctx, dataset)?;
    require_managed(ctx, dataset.as_str(), false)?;
    zfs(ctx, &["snapshot", "--", &snap_name(dataset, snap)])?;
    Ok(serde_json::Value::Null)
}

pub fn snapshot_destroy(ctx: &Ctx, dataset: &ZfsName, snap: &SnapLabel) -> OpResult {
    under_root(ctx, dataset)?;
    require_managed(ctx, dataset.as_str(), false)?;
    zfs(ctx, &["destroy", "--", &snap_name(dataset, snap)])?;
    Ok(serde_json::Value::Null)
}

pub fn rollback(ctx: &Ctx, dataset: &ZfsName, snap: &SnapLabel, destroy_newer: bool) -> OpResult {
    under_root(ctx, dataset)?;
    require_managed(ctx, dataset.as_str(), false)?;
    require_idle(ctx, dataset.as_str(), false)?;
    let name = snap_name(dataset, snap);
    // `-r` destroys the newer snapshots of this dataset (never `-R`: no clones)
    let mut a = vec!["rollback"];
    if destroy_newer {
        a.push("-r");
    }
    a.extend(["--", &name]);
    zfs(ctx, &a)?;
    Ok(serde_json::Value::Null)
}

pub fn clone(ctx: &Ctx, dataset: &ZfsName, snap: &SnapLabel, target: &ZfsName) -> OpResult {
    under_root(ctx, dataset)?;
    under_root(ctx, target)?;
    require_managed(ctx, dataset.as_str(), false)?;
    let mark = format!("{MARK}=1");
    zfs(
        ctx,
        &[
            "clone",
            "-o",
            &mark,
            "--",
            &snap_name(dataset, snap),
            target.as_str(),
        ],
    )?;
    Ok(serde_json::json!({"device": zvol_path(ctx, target.as_str()).to_string_lossy()}))
}

pub fn copy(ctx: &Ctx, dataset: &ZfsName, snap: &SnapLabel, target: &ZfsName) -> OpResult {
    use std::process::{Command, Stdio};
    under_root(ctx, dataset)?;
    under_root(ctx, target)?;
    require_managed(ctx, dataset.as_str(), false)?;
    if zfs(ctx, &["list", "-H", "-o", "name", "--", target.as_str()]).is_ok() {
        return Err(OpError::refused(format!(
            "{} exists already",
            target.as_str()
        )));
    }
    let zt = zfs_tool(ctx);
    let base = |extra: &[&str]| {
        let mut c = Command::new(&zt[0]);
        c.args(&zt[1..])
            .args(extra)
            .env_clear()
            .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
            .env("LC_ALL", "C");
        c
    };
    let mut send = base(&["send", "--", &snap_name(dataset, snap)])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| OpError::failed(format!("zfs send: {e}")))?;
    let pipe = send
        .stdout
        .take()
        .ok_or_else(|| OpError::failed("zfs send: no pipe"))?;
    let recv = base(&["receive", "--", target.as_str()])
        .stdin(Stdio::from(pipe))
        .output()
        .map_err(|e| OpError::failed(format!("zfs receive: {e}")))?;
    let sent = send
        .wait_with_output()
        .map_err(|e| OpError::failed(format!("zfs send: {e}")))?;
    if !sent.status.success() || !recv.status.success() {
        let why = [&sent.stderr, &recv.stderr]
            .iter()
            .map(|b| String::from_utf8_lossy(b).trim().to_string())
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join("; ");
        return Err(OpError::failed(format!("zfs copy: {why}")));
    }
    zfs(ctx, &["set", &format!("{MARK}=1"), "--", target.as_str()])?;
    Ok(serde_json::json!({"device": zvol_path(ctx, target.as_str()).to_string_lossy()}))
}

pub fn resize(ctx: &Ctx, dataset: &ZfsName, size_bytes: u64) -> OpResult {
    under_root(ctx, dataset)?;
    require_managed(ctx, dataset.as_str(), false)?;
    if ctx.enforce {
        let cur = zfs(
            ctx,
            &[
                "get",
                "-H",
                "-p",
                "-o",
                "value",
                "volsize",
                "--",
                dataset.as_str(),
            ],
        )?;
        let cur: u64 = cur
            .trim()
            .parse()
            .map_err(|_| OpError::failed("volsize is not a number (not a volume?)"))?;
        if size_bytes < cur {
            return Err(OpError::refused(
                "a volume is only grown: shrinking cuts off the end of its data",
            ));
        }
    }
    zfs(
        ctx,
        &[
            "set",
            &format!("volsize={size_bytes}"),
            "--",
            dataset.as_str(),
        ],
    )?;
    Ok(serde_json::Value::Null)
}

pub fn set_compression(ctx: &Ctx, dataset: &ZfsName, c: &ZfsCompression) -> OpResult {
    under_root(ctx, dataset)?;
    require_managed(ctx, dataset.as_str(), false)?;
    zfs(
        ctx,
        &[
            "set",
            &format!("compression={}", c.as_str()),
            "--",
            dataset.as_str(),
        ],
    )?;
    Ok(serde_json::Value::Null)
}

pub fn send_to_file(
    ctx: &Ctx,
    dataset: &ZfsName,
    snap: &SnapLabel,
    from: Option<&SnapLabel>,
    path: &AbsPath,
) -> OpResult {
    under_root(ctx, dataset)?;
    require_managed(ctx, dataset.as_str(), false)?;
    let real = checked_new_file(ctx, path)?;
    use std::os::unix::fs::OpenOptionsExt;
    let out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc_nofollow())
        .open(&real)
        .map_err(|e| OpError::failed(format!("{}: {e}", real.display())))?;
    let mut args: Vec<String> = vec!["send".into()];
    if let Some(f) = from {
        args.push("-i".into());
        args.push(format!("@{}", f.as_str()));
    }
    args.push("--".into());
    args.push(snap_name(dataset, snap));
    let zt = zfs_tool(ctx);
    let st = std::process::Command::new(&zt[0])
        .args(&zt[1..])
        .args(&args)
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .stdin(std::process::Stdio::null())
        .stdout(out)
        .output()
        .map_err(|e| OpError::failed(format!("zfs send: {e}")))?;
    if !st.status.success() {
        let _ = std::fs::remove_file(&real);
        return Err(OpError::failed(format!(
            "zfs send: {}",
            String::from_utf8_lossy(&st.stderr).trim()
        )));
    }
    Ok(serde_json::Value::Null)
}

fn libc_nofollow() -> i32 {
    nix::fcntl::OFlag::O_NOFOLLOW.bits()
}

/// A file the helper may create: in a directory of the policy's write roots that the API cannot change.
fn checked_new_file(ctx: &Ctx, path: &AbsPath) -> Result<PathBuf, OpError> {
    if std::fs::symlink_metadata(path.as_str()).is_ok() {
        return Err(OpError::refused(format!(
            "{} exists already",
            path.as_str()
        )));
    }
    if !ctx.enforce {
        return Ok(PathBuf::from(path.as_str()));
    }
    paths::check_new(&ctx.policy, Path::new(path.as_str()), Kind::File).map_err(OpError::refused)
}

pub fn receive_from_file(ctx: &Ctx, path: &AbsPath, target: &ZfsName) -> OpResult {
    under_root(ctx, target)?;
    let src = if ctx.enforce {
        paths::check(&ctx.policy, Path::new(path.as_str()), Kind::File, Want::Ro)
            .map_err(OpError::refused)?
    } else {
        PathBuf::from(path.as_str())
    };
    // an existing target is rolled back and overwritten (`-F`): only when it is Horcrux's own and idle
    let exists = zfs(ctx, &["list", "-H", "-o", "name", "--", target.as_str()]).is_ok();
    if exists {
        require_managed(ctx, target.as_str(), true)?;
        require_idle(ctx, target.as_str(), true)?;
    }
    let input = std::fs::File::open(&src)
        .map_err(|e| OpError::failed(format!("{}: {e}", src.display())))?;
    let mut args: Vec<&str> = vec!["receive"];
    if exists {
        args.push("-F");
    }
    args.extend(["--", target.as_str()]);
    let zt = zfs_tool(ctx);
    let out = std::process::Command::new(&zt[0])
        .args(&zt[1..])
        .args(&args)
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .stdin(input)
        .output()
        .map_err(|e| OpError::failed(format!("zfs receive: {e}")))?;
    if !out.status.success() {
        return Err(OpError::failed(format!(
            "zfs receive: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    zfs(ctx, &["set", &format!("{MARK}=1"), "--", target.as_str()])?;
    Ok(serde_json::Value::Null)
}

pub(super) fn pool_allowed(ctx: &Ctx, pool: &PoolName) -> Result<(), OpError> {
    if !ctx.enforce {
        return Ok(());
    }
    if ctx
        .policy
        .zfs_roots
        .iter()
        .any(|r| r.split('/').next() == Some(pool.as_str()))
    {
        Ok(())
    } else {
        Err(OpError::refused(format!(
            "pool {} holds no ZFS root of the policy",
            pool.as_str()
        )))
    }
}

pub fn scrub(ctx: &Ctx, pool: &PoolName, stop: bool) -> OpResult {
    pool_allowed(ctx, pool)?;
    let mut a = vec!["scrub"];
    if stop {
        a.push("-s");
    }
    a.extend(["--", pool.as_str()]);
    zpool(ctx, &a)?;
    Ok(serde_json::Value::Null)
}

pub fn query(ctx: &Ctx, q: &ZfsQuery) -> OpResult {
    let text = match q {
        ZfsQuery::PoolBytes { pool } => {
            pool_allowed(ctx, pool)?;
            zpool(
                ctx,
                &[
                    "list",
                    "-Hp",
                    "-o",
                    "name,size,alloc,free",
                    "--",
                    pool.as_str(),
                ],
            )?
        }
        ZfsQuery::DatasetNames { dataset } => {
            readable(ctx, dataset.as_str())?;
            zfs(
                ctx,
                &[
                    "list",
                    "-H",
                    "-o",
                    "name",
                    "-r",
                    "-t",
                    "filesystem,volume",
                    "--",
                    dataset.as_str(),
                ],
            )?
        }
        ZfsQuery::Encryption { dataset } => {
            readable(ctx, dataset.as_str())?;
            zfs(
                ctx,
                &[
                    "get",
                    "-H",
                    "-o",
                    "value",
                    "encryption,keystatus",
                    "--",
                    dataset.as_str(),
                ],
            )?
        }
        ZfsQuery::MountInfo { dataset } => {
            readable(ctx, dataset.as_str())?;
            zfs(
                ctx,
                &[
                    "get",
                    "-H",
                    "-o",
                    "value",
                    "mounted,mountpoint",
                    "--",
                    dataset.as_str(),
                ],
            )?
        }
        ZfsQuery::Filesystems {} => {
            let all = zfs(
                ctx,
                &["list", "-H", "-o", "name,mountpoint", "-t", "filesystem"],
            )?;
            all.lines()
                .filter(|line| {
                    line.split_once('\t')
                        .is_some_and(|(ds, _)| readable(ctx, ds).is_ok())
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
        ZfsQuery::Version {} => zfs(ctx, &["version"])?,
        ZfsQuery::Pools {} => zpool(
            ctx,
            &["list", "-H", "-o", "name,size,alloc,free,health,cap"],
        )?,
        ZfsQuery::PoolStatus { pool } => {
            pool_allowed(ctx, pool)?;
            zpool(ctx, &["status", "--", pool.as_str()])?
        }
        ZfsQuery::Capacity { dataset } => {
            readable(ctx, dataset.as_str())?;
            zfs(
                ctx,
                &["list", "-Hp", "-o", "used,avail", "--", dataset.as_str()],
            )?
        }
        ZfsQuery::Snapshots { dataset } => {
            readable(ctx, dataset.as_str())?;
            zfs(
                ctx,
                &[
                    "list",
                    "-t",
                    "snapshot",
                    "-H",
                    "-r",
                    "-o",
                    "name,used,refer,creation",
                    "--",
                    dataset.as_str(),
                ],
            )?
        }
        ZfsQuery::VolumeProps { dataset } => {
            readable(ctx, dataset.as_str())?;
            zfs(
                ctx,
                &[
                    "get",
                    "-H",
                    "-p",
                    "volsize,used,available,compression,compressratio,referenced",
                    "--",
                    dataset.as_str(),
                ],
            )?
        }
        ZfsQuery::Volumes { dataset } => {
            readable(ctx, dataset.as_str())?;
            zfs(
                ctx,
                &[
                    "list",
                    "-H",
                    "-p",
                    "-t",
                    "volume",
                    "-d",
                    "1",
                    "-o",
                    "name,volsize,used",
                    "--",
                    dataset.as_str(),
                ],
            )?
        }
        ZfsQuery::GuestOwner { dataset } => {
            readable(ctx, dataset.as_str())?;
            zfs(
                ctx,
                &[
                    "get",
                    "-H",
                    "-o",
                    "value",
                    "horcrux:guest",
                    "--",
                    dataset.as_str(),
                ],
            )?
        }
        ZfsQuery::SnapGuid { dataset, snap } => {
            readable(ctx, dataset.as_str())?;
            let full = format!("{}@{}", dataset.as_str(), snap.as_str());
            zfs(ctx, &["get", "-Hp", "-o", "value", "guid", "--", &full])?
        }
        ZfsQuery::SnapWritten { dataset, snap } => {
            readable(ctx, dataset.as_str())?;
            let prop = format!("written@{}", snap.as_str());
            zfs(
                ctx,
                &["get", "-Hp", "-o", "value", &prop, "--", dataset.as_str()],
            )?
        }
        ZfsQuery::Exists { dataset } => {
            readable(ctx, dataset.as_str())?;
            zfs(ctx, &["list", "-H", "--", dataset.as_str()])?
        }
    };
    Ok(serde_json::json!({ "text": text }))
}

// ---------------------------------------------------------------------------------------------
// Adopting the datasets of a Proxmox VE node
// ---------------------------------------------------------------------------------------------

/// The property that names the guest a dataset belongs to (the same name the API's sidecar uses).
const OWNER_PROP: &str = "horcrux:guest";

/// The adopt tool: the context's stand-in, else `$HORCRUX_ZFS_BIN`, else `$HORCRUX_ZFS` (the name older versions of the adopt code
/// read), else `zfs`.
fn adopt_zfs(ctx: &Ctx) -> Vec<String> {
    if !ctx.store.zfs.is_empty() {
        return ctx.store.zfs.clone();
    }
    let v = ["HORCRUX_ZFS_BIN", "HORCRUX_ZFS"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .find(|v| !v.is_empty())
        .unwrap_or_else(|| "zfs".to_string());
    vec![v]
}

fn adopt_source(ctx: &Ctx, name: &ZfsName) -> Result<(), OpError> {
    if !ctx.enforce {
        return Ok(());
    }
    if ctx
        .policy
        .adopt_sources
        .iter()
        .any(|r| below(r, name.as_str()))
    {
        Ok(())
    } else {
        Err(OpError::refused(format!(
            "{} is not below an adopt source the policy allows (adopt_sources: {})",
            name.as_str(),
            if ctx.policy.adopt_sources.is_empty() {
                "none".to_string()
            } else {
                ctx.policy.adopt_sources.join(", ")
            }
        )))
    }
}

/// The locally set properties a clone of the source gets again: no placement, size, sharing or key property, no user property.
fn local_props(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| {
            let (k, v) = l.split_once('\t')?;
            let skip = matches!(
                k,
                "mountpoint"
                    | "canmount"
                    | "refreservation"
                    | "reservation"
                    | "quota"
                    | "refquota"
                    | "volsize"
                    | "readonly"
                    | "sharenfs"
                    | "sharesmb"
                    | "zoned"
                    | "keylocation"
                    | "keyformat"
                    | "encryption"
            ) || k.contains(':')
                || !k
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
                || v.is_empty()
                || v.starts_with('-')
                || v.bytes().any(|c| c.is_ascii_control() || c == b',');
            (!skip).then(|| (k.to_string(), v.to_string()))
        })
        .collect()
}

/// Sum of the data record totals in `zstream dump` output (None: the summary is missing or unreadable, e.g. a truncated stream).
pub fn stream_data_records(dump: &str) -> Option<u64> {
    const DATA: [&str; 7] = [
        "DRR_OBJECT",
        "DRR_FREEOBJECTS",
        "DRR_WRITE",
        "DRR_WRITE_BYREF",
        "DRR_WRITE_EMBEDDED",
        "DRR_FREE",
        "DRR_SPILL",
    ];
    let mut seen = 0;
    let mut total = 0u64;
    for l in dump.lines() {
        let Some(rest) = l.trim().strip_prefix("Total ") else {
            continue;
        };
        let Some((kind, rest)) = rest.split_once(" records = ") else {
            continue;
        };
        if !DATA.contains(&kind) {
            continue;
        }
        let n: u64 = rest.split_whitespace().next()?.parse().ok()?;
        seen += 1;
        total += n;
    }
    (seen >= 3).then_some(total)
}

/// `<snap>-hxverify-<counter>-<random>`: no two requests get the same name (two in the same nanosecond did), nobody can guess it
/// to take the name first, and `zfs snapshot` refuses a name that exists, so the one destroyed afterwards is always our own.
fn temp_snapshot_name(snap: &str) -> Option<String> {
    let tok = horcrux_private_tmp::token().ok()?.replace('.', "-");
    Some(format!("{snap}-hxverify-{tok}"))
}

/// Data records in the incremental send stream from `ds@snap` to a temporary snapshot of `ds` taken now (None: any step failed).
fn stream_records_since(ctx: &Ctx, ds: &str, snap: &str) -> Option<u64> {
    use std::process::{Command, Stdio};
    let tmp = temp_snapshot_name(snap)?;
    let tmp_full = format!("{ds}@{tmp}");
    let tool = adopt_zfs(ctx);
    run(&tool, &["snapshot", "--", &tmp_full]).ok()?;
    let n = (|| {
        let mut send = Command::new(&tool[0])
            .args(&tool[1..])
            .args(["send", "-i", &format!("@{snap}"), &tmp_full])
            .env_clear()
            .env("PATH", own::tool_path())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let zs = own::san_tool(ctx, "zstream");
        let zs = if ctx.store.san_tool_dir.is_none() {
            vec![std::env::var("HORCRUX_ZSTREAM")
                .ok()
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| "zstream".to_string())]
        } else {
            zs
        };
        let out = Command::new(&zs[0])
            .args(&zs[1..])
            .arg("dump")
            .env_clear()
            .env("PATH", own::tool_path())
            .stdin(send.stdout.take()?)
            .stderr(Stdio::null())
            .output();
        let sent = send.wait().map(|s| s.success()).unwrap_or(false);
        let out = out.ok()?;
        if !sent || !out.status.success() {
            return None;
        }
        stream_data_records(&String::from_utf8_lossy(&out.stdout))
    })();
    let _ = run(&tool, &["destroy", "--", &tmp_full]);
    n
}

pub fn adopt_step(ctx: &Ctx, step: &ZfsAdoptStep) -> OpResult {
    let tool = adopt_zfs(ctx);
    match step {
        ZfsAdoptStep::Props { dataset, names } => {
            adopt_source_or_root(ctx, dataset)?;
            if names.is_empty() || names.len() > 8 {
                return Err(OpError::refused("one to eight properties"));
            }
            let list = names
                .iter()
                .map(|n| n.as_str())
                .collect::<Vec<_>>()
                .join(",");
            let out = run(
                &tool,
                &[
                    "get",
                    "-Hp",
                    "-o",
                    "property,value",
                    &list,
                    "--",
                    dataset.as_str(),
                ],
            )?;
            Ok(serde_json::json!({ "text": out }))
        }
        ZfsAdoptStep::LocalProps { dataset } => {
            adopt_source_or_root(ctx, dataset)?;
            let out = run(
                &tool,
                &[
                    "get",
                    "-H",
                    "-s",
                    "local",
                    "-o",
                    "property,value",
                    "all",
                    "--",
                    dataset.as_str(),
                ],
            )?;
            let rows: Vec<[String; 2]> =
                local_props(&out).into_iter().map(|(k, v)| [k, v]).collect();
            Ok(serde_json::json!({ "props": rows }))
        }
        ZfsAdoptStep::ChangedSince { dataset, snap } => {
            adopt_source(ctx, dataset)?;
            let w = run(
                &tool,
                &[
                    "get",
                    "-Hp",
                    "-o",
                    "value",
                    &format!("written@{}", snap.as_str()),
                    "--",
                    dataset.as_str(),
                ],
            )?;
            let w: u64 = w
                .trim()
                .parse()
                .map_err(|_| OpError::failed("written@ is not a number"))?;
            let bytes = if w == 0 {
                0
            } else {
                match stream_records_since(ctx, dataset.as_str(), snap.as_str()) {
                    Some(0) => 0,
                    _ => w,
                }
            };
            Ok(serde_json::json!({ "bytes": bytes }))
        }
        ZfsAdoptStep::EnsureParent { dataset } => {
            under_root(ctx, dataset)?;
            if run(&tool, &["list", "-H", "--", dataset.as_str()]).is_ok() {
                return Ok(serde_json::json!({ "created": false }));
            }
            let mark = format!("{MARK}=1");
            run(
                &tool,
                &[
                    "create",
                    "-p",
                    "-o",
                    "mountpoint=none",
                    "-o",
                    &mark,
                    "--",
                    dataset.as_str(),
                ],
            )?;
            Ok(serde_json::json!({ "created": true }))
        }
        ZfsAdoptStep::Clone {
            dataset,
            snap,
            target,
            guest,
            size_bytes,
        } => {
            adopt_source(ctx, dataset)?;
            under_root(ctx, target)?;
            let kind = run(
                &tool,
                &["get", "-Hp", "-o", "value", "type", "--", dataset.as_str()],
            )?;
            let props = run(
                &tool,
                &[
                    "get",
                    "-H",
                    "-s",
                    "local",
                    "-o",
                    "property,value",
                    "all",
                    "--",
                    dataset.as_str(),
                ],
            )?;
            let mut opts = vec![
                format!("{OWNER_PROP}={}", guest.as_str()),
                format!("{MARK}=1"),
            ];
            if kind.trim() == "filesystem" {
                opts.push("mountpoint=none".to_string());
                if let Some(sz) = size_bytes {
                    opts.push(format!("refquota={sz}"));
                }
            }
            for (k, v) in local_props(&props) {
                opts.push(format!("{k}={v}"));
            }
            let src = snap_name(dataset, snap);
            let mut a: Vec<&str> = vec!["clone"];
            for o in &opts {
                a.push("-o");
                a.push(o);
            }
            a.extend(["--", &src, target.as_str()]);
            run(&tool, &a)?;
            Ok(serde_json::json!({}))
        }
        ZfsAdoptStep::Rename { dataset, target } => {
            adopt_source(ctx, dataset)?;
            under_root(ctx, target)?;
            require_idle(ctx, dataset.as_str(), false)?;
            run(&tool, &["rename", "--", dataset.as_str(), target.as_str()])?;
            let mark = format!("{MARK}=1");
            run(&tool, &["set", &mark, "--", target.as_str()])?;
            Ok(serde_json::json!({}))
        }
        ZfsAdoptStep::Unrename { dataset, target } => {
            under_root(ctx, dataset)?;
            adopt_source(ctx, target)?;
            require_managed(ctx, dataset.as_str(), false)?;
            require_idle(ctx, dataset.as_str(), false)?;
            run(&tool, &["inherit", MARK, "--", dataset.as_str()])?;
            run(&tool, &["rename", "--", dataset.as_str(), target.as_str()])?;
            Ok(serde_json::json!({}))
        }
        ZfsAdoptStep::Destroy { dataset } => {
            under_root(ctx, dataset)?;
            require_managed(ctx, dataset.as_str(), false)?;
            require_idle(ctx, dataset.as_str(), false)?;
            run(&tool, &["destroy", "--", dataset.as_str()])?;
            Ok(serde_json::json!({}))
        }
    }
}

/// A read of a source, or of something the adopt already made.
fn adopt_source_or_root(ctx: &Ctx, name: &ZfsName) -> Result<(), OpError> {
    if !ctx.enforce {
        return Ok(());
    }
    if ctx
        .policy
        .adopt_sources
        .iter()
        .any(|r| below(r, name.as_str()))
        || ctx.policy.zfs_roots.iter().any(|r| below(r, name.as_str()))
    {
        Ok(())
    } else {
        Err(OpError::refused(format!(
            "{} is neither below an adopt source nor below a ZFS root of the policy",
            name.as_str()
        )))
    }
}

/// For `horcrux-helperd adopt`: mark every dataset and volume below the roots that does not carry the mark yet. Run by root at
/// install or upgrade, never by a request.
pub fn adopt(ctx: &Ctx) -> Result<Vec<String>, OpError> {
    let mut done = Vec::new();
    for r in &ctx.policy.zfs_roots {
        let out = zfs(
            ctx,
            &[
                "get",
                "-H",
                "-r",
                "-t",
                "filesystem,volume",
                "-o",
                "name,value,source",
                "--",
                MARK,
                r,
            ],
        )?;
        for l in out.lines() {
            let f: Vec<&str> = l.split('\t').collect();
            if f.len() == 3 && f[0] != r && !(f[1] == "1" && f[2] == "local") {
                zfs(ctx, &["set", &format!("{MARK}=1"), "--", f[0]])?;
                done.push(f[0].to_string());
            }
        }
    }
    Ok(done)
}

#[cfg(test)]
mod adopt_tests {
    #[test]
    fn stream_records_ignore_import_metadata_and_count_data() {
        use super::stream_data_records;
        // `zstream dump` summary of a stream across a pool import only
        let import_only = "BEGIN record\n\tTotal DRR_BEGIN records = 1 (0 bytes)\n\tTotal DRR_OBJECT records = 0 (0 bytes)\n\tTotal DRR_FREEOBJECTS records = 0 (0 bytes)\n\tTotal DRR_WRITE records = 0 (0 bytes)\n\tTotal DRR_WRITE_BYREF records = 0 (0 bytes)\n\tTotal DRR_WRITE_EMBEDDED records = 0 (0 bytes)\n\tTotal DRR_FREE records = 0 (0 bytes)\n\tTotal DRR_END records = 1 (0 bytes)\n\tTotal DRR_SPILL records = 0 (0 bytes)\n";
        assert_eq!(stream_data_records(import_only), Some(0));
        // one 512-byte file append
        let data = "\tTotal DRR_OBJECT records = 2 (176 bytes)\n\tTotal DRR_FREEOBJECTS records = 1 (0 bytes)\n\tTotal DRR_WRITE records = 1 (512 bytes)\n\tTotal DRR_FREE records = 3 (0 bytes)\n";
        assert_eq!(stream_data_records(data), Some(7));
        assert_eq!(stream_data_records("BEGIN record\n"), None);
        assert_eq!(
            stream_data_records(
                "\tTotal DRR_WRITE records = x (0 bytes)\n\tTotal DRR_FREE records = 0 (0 bytes)\n\tTotal DRR_OBJECT records = 0 (0 bytes)\n"
            ),
            None
        );
    }
}

#[cfg(test)]
mod temp_name_tests {
    use super::temp_snapshot_name;

    #[test]
    fn sixteen_threads_never_get_the_same_temporary_snapshot_name() {
        let hs: Vec<_> = (0..16)
            .map(|_| {
                std::thread::spawn(|| {
                    (0..200)
                        .map(|_| temp_snapshot_name("daily").unwrap())
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let all: std::collections::HashSet<String> =
            hs.into_iter().flat_map(|h| h.join().unwrap()).collect();
        assert_eq!(all.len(), 16 * 200);
        // a snapshot name is letters, digits and `_-.:` only
        assert!(all.iter().all(|n| n
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-.:".contains(c))));
    }
}
