//! The disk guard and the two operations that write whole disks for the NAS: `zpool_create` and `disk_wipe`.
//!
//! [`guard`] (also `own::disk_guard`) answers one question: may the helper write this disk? Only when **all** of this holds:
//!
//! 1. the path given and the path it resolves to are both listed in the policy's `pool_devices` (an empty list refuses everything);
//! 2. it is a block device, known to sysfs;
//! 3. neither it nor one of its partitions is mounted (this is also the disk behind `/`, `/boot`, `/boot/efi`), or swap;
//! 4. nothing is stacked on it or on a partition (`holders`: device-mapper, md, loop), and no md array lists it (`/proc/mdstat`);
//! 5. it is not a member of an active ZFS pool (`zpool status -P`) or an LVM physical volume (`pvs`);
//! 6. no running VM (the ledger) has it open;
//! 7. it has **no signature** (`wipefs -n`: no file system, RAID or LVM member, partition table), unless the helper itself made
//!    exactly that signature: a root-owned record written after `zpool_create` holds what `wipefs -n` printed then, and the disk
//!    passes only while it prints the same (same UUIDs). A foreign pool's label differs and is refused.
//!
//! A tool that cannot answer (`wipefs`) is a refusal. `zpool` and `pvs` missing mean nothing can be a member of such a thing.
//! The checks run only in the daemon (`enforce`): a root API that runs the operations itself (the switch off) keeps the command lines
//! it always had (`zpool create` with no guard), as the SAN `vgcreate` does.
use super::own::{canon, run_raw, san_tool};
use super::zfs;
use super::{Ctx, OpError, OpResult};
use crate::policy::glob_match;
use crate::proto::{AbsPath, PoolName, ZpoolLayout, MAX_POOL_DISKS};
use std::path::{Path, PathBuf};

fn names_of(ctx: &Ctx, name: &str) -> Vec<String> {
    let mut v = vec![name.to_string()];
    if let Ok(rd) = std::fs::read_dir(ctx.store.sys_block.join(name)) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if n.starts_with(name) && e.path().is_dir() {
                v.push(n);
            }
        }
    }
    v
}

fn base(p: &Path) -> Option<String> {
    canon(p)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
}

fn tool(ctx: &Ctx, name: &str) -> Vec<String> {
    if name == "zpool" && !ctx.store.zpool.is_empty() {
        return ctx.store.zpool.clone();
    }
    san_tool(ctx, name)
}

pub(super) fn record_dir(ctx: &Ctx) -> PathBuf {
    ctx.policy.sidecar_dir.join(".isolation").join("disk-guard")
}

fn record_file(ctx: &Ctx, real: &Path) -> Option<PathBuf> {
    let name = real.to_str()?.replace('%', "%25").replace('/', "%2F");
    (name.len() <= 200).then(|| record_dir(ctx).join(name))
}

/// What `wipefs -n -p` finds on the disk, one row per signature, sorted. `None` = the tool could not say.
fn signature(ctx: &Ctx, real: &Path) -> Result<String, OpError> {
    let r = run_raw(
        &tool(ctx, "wipefs"),
        &["--no-act", "--parsable", &real.to_string_lossy()],
        30,
    )
    .map_err(|e| {
        OpError::refused(format!(
            "cannot look for a signature on {}: {}",
            real.display(),
            e.msg
        ))
    })?;
    if !r.ok {
        return Err(OpError::refused(format!(
            "cannot look for a signature on {}: {}",
            real.display(),
            r.stderr.trim()
        )));
    }
    let mut rows: Vec<&str> = r
        .stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    rows.sort_unstable();
    Ok(rows.join("\n"))
}

fn recorded(ctx: &Ctx, real: &Path) -> Option<String> {
    std::fs::read_to_string(record_file(ctx, real)?).ok()
}

/// Remember what the helper itself put on a disk (root-owned, 0600 in a 0700 directory).
fn record_signature(ctx: &Ctx, real: &Path) -> Result<(), OpError> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let sig = signature(ctx, real)?;
    let d = record_dir(ctx);
    std::fs::create_dir_all(&d).map_err(|e| OpError::failed(format!("{}: {e}", d.display())))?;
    let _ = std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700));
    let f = record_file(ctx, real).ok_or_else(|| OpError::refused("device name too long"))?;
    let tmp = f.with_extension("new");
    let _ = std::fs::remove_file(&tmp);
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut h| h.write_all(sig.as_bytes()))
        .and_then(|_| std::fs::rename(&tmp, &f))
        .map_err(|e| OpError::failed(format!("disk record {}: {e}", f.display())))
}

fn forget(ctx: &Ctx, real: &Path) {
    if let Some(f) = record_file(ctx, real) {
        let _ = std::fs::remove_file(f);
    }
}

/// The real path of a disk the helper may write, or the reason it may not.
pub fn guard(ctx: &Ctx, dev: &AbsPath) -> Result<PathBuf, OpError> {
    use std::os::unix::fs::FileTypeExt;
    let given = Path::new(dev.as_str());
    crate::paths::plain(given).map_err(OpError::refused)?;
    let real = canon(given);
    let listed = |p: &Path| {
        ctx.policy
            .pool_devices
            .iter()
            .any(|g| glob_match(g, &p.to_string_lossy()))
    };
    if !listed(given) || !listed(&real) {
        return Err(OpError::refused(format!(
            "{} is not a device the policy allows (pool_devices)",
            dev.as_str()
        )));
    }
    let meta = std::fs::metadata(&real)
        .map_err(|e| OpError::refused(format!("{}: {e}", real.display())))?;
    if !meta.file_type().is_block_device() && !ctx.store.allow_nonblock {
        return Err(OpError::refused(format!(
            "{} is not a block device",
            real.display()
        )));
    }
    let name = real
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .ok_or_else(|| OpError::refused("no device name"))?;
    let sys = ctx.store.sys_block.join(&name);
    if !sys.exists() {
        return Err(OpError::refused(format!(
            "{name} is unknown to the kernel (not in sysfs)"
        )));
    }
    let names = names_of(ctx, &name);
    // holders (device-mapper, md, loop) on the disk or one of its partitions
    for n in &names {
        let dir = if *n == name {
            sys.join("holders")
        } else {
            sys.join(n).join("holders")
        };
        if std::fs::read_dir(&dir).is_ok_and(|mut d| d.next().is_some()) {
            return Err(OpError::refused(format!(
                "{n} has holders (device-mapper, md or loop on top of it)"
            )));
        }
    }
    // mounted (the disk or a partition) or swap; the system mount points are named in the refusal
    if let Ok(t) = std::fs::read_to_string(&ctx.store.proc_mounts) {
        for l in t.lines() {
            let mut f = l.split_whitespace();
            let (src, at) = (f.next().unwrap_or(""), f.next().unwrap_or(""));
            if src.starts_with('/') && base(Path::new(src)).is_some_and(|b| names.contains(&b)) {
                let why = if matches!(at, "/" | "/boot" | "/boot/efi") {
                    format!("{name} (or a partition of it) is the disk behind {at}")
                } else {
                    format!("{name} (or a partition of it) is mounted at {at}")
                };
                return Err(OpError::refused(why));
            }
        }
    }
    if let Ok(t) = std::fs::read_to_string(&ctx.store.proc_swaps) {
        for l in t.lines().skip(1) {
            let src = l.split_whitespace().next().unwrap_or("");
            if src.starts_with('/') && base(Path::new(src)).is_some_and(|b| names.contains(&b)) {
                return Err(OpError::refused(format!(
                    "{name} (or a partition of it) is used as swap"
                )));
            }
        }
    }
    // an md array that lists it (the member's name, then `[slot]`)
    let mdstat = ctx.store.proc_mounts.with_file_name("mdstat");
    if let Ok(t) = std::fs::read_to_string(mdstat) {
        for tok in t.split_whitespace() {
            if let Some((m, _)) = tok.split_once('[') {
                if names.iter().any(|n| n == m) {
                    return Err(OpError::refused(format!(
                        "{name} (or a partition of it) is a member of an md array"
                    )));
                }
            }
        }
    }
    // a running VM's disk
    for h in horcrux_isolate::rw_paths_of_other_vms("") {
        if base(&h).is_some_and(|b| names.contains(&b)) {
            return Err(OpError::refused(format!("{name} is open in a running VM")));
        }
    }
    // a member of an active ZFS pool (this is also the system pool's disk)
    if let Ok(r) = run_raw(&tool(ctx, "zpool"), &["status", "-P"], 30) {
        for tok in r.stdout.split_whitespace().filter(|t| t.starts_with('/')) {
            if base(Path::new(tok)).is_some_and(|b| names.contains(&b)) {
                return Err(OpError::refused(format!(
                    "{name} is a member of an active ZFS pool"
                )));
            }
        }
    }
    // an LVM physical volume (another product's volume group)
    if let Ok(r) = run_raw(&tool(ctx, "pvs"), &["--noheadings", "-o", "pv_name"], 30) {
        for tok in r.stdout.split_whitespace().filter(|t| t.starts_with('/')) {
            if base(Path::new(tok)).is_some_and(|b| names.contains(&b)) {
                return Err(OpError::refused(format!(
                    "{name} is an LVM physical volume"
                )));
            }
        }
    }
    // a signature: blank, or exactly what the helper itself made
    let sig = signature(ctx, &real)?;
    if !sig.is_empty() && recorded(ctx, &real).as_deref() != Some(sig.as_str()) {
        return Err(OpError::refused(format!(
            "{name} has a signature on it (a file system, a member of something or a partition table) that this helper did not make"
        )));
    }
    Ok(real)
}

/// Every disk is guarded before the first tool runs; a duplicate (two names of one disk) is refused.
fn guard_all(ctx: &Ctx, devices: &[AbsPath]) -> Result<Vec<PathBuf>, OpError> {
    let mut real: Vec<PathBuf> = Vec::new();
    for d in devices {
        let r = guard(ctx, d)?;
        if real.contains(&r) {
            return Err(OpError::refused(format!("{} is listed twice", r.display())));
        }
        real.push(r);
    }
    Ok(real)
}

pub fn zpool_create(
    ctx: &Ctx,
    pool: &PoolName,
    layout: ZpoolLayout,
    devices: &[AbsPath],
) -> OpResult {
    if devices.is_empty() || devices.len() > MAX_POOL_DISKS {
        return Err(OpError::refused(format!(
            "a pool takes 1 to {MAX_POOL_DISKS} disks"
        )));
    }
    if devices.len() < layout.min_disks() {
        return Err(OpError::refused(format!(
            "layout {} needs at least {} disks",
            layout.word().unwrap_or("stripe"),
            layout.min_disks()
        )));
    }
    let mut real: Vec<PathBuf> = Vec::new();
    if ctx.enforce {
        zfs::pool_allowed(ctx, pool)?;
        real = guard_all(ctx, devices)?;
    }
    let mut a: Vec<&str> = vec![
        "create",
        "-o",
        "ashift=12",
        "-O",
        "compression=lz4",
        "-O",
        "atime=off",
        "-O",
        "xattr=sa",
        pool.as_str(),
    ];
    if let Some(w) = layout.word() {
        a.push(w);
    }
    // the guard's resolved path is what is written, not a name that could point elsewhere a moment later
    let paths: Vec<String> = if ctx.enforce {
        real.iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect()
    } else {
        devices.iter().map(|d| d.as_str().to_string()).collect()
    };
    a.extend(paths.iter().map(String::as_str));
    zfs::zpool(ctx, &a)?;
    let mut recorded = true;
    if ctx.enforce {
        for r in &real {
            recorded &= record_signature(ctx, r).is_ok();
        }
    }
    Ok(serde_json::json!({ "recorded": recorded }))
}

pub fn disk_wipe(ctx: &Ctx, device: &AbsPath) -> OpResult {
    use std::os::unix::fs::FileTypeExt;
    if !ctx.enforce {
        return Err(OpError::refused(
            "disk_wipe is only answered by the helper daemon",
        ));
    }
    let real = guard(ctx, device)?;
    let name = real
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let wipefs = tool(ctx, "wipefs");
    // the partitions first (a ZFS label lives inside one), then the disk
    let dir = real.parent().map(Path::to_path_buf).unwrap_or_default();
    let mut targets: Vec<PathBuf> = names_of(ctx, &name)
        .into_iter()
        .filter(|n| *n != name)
        .map(|n| dir.join(n))
        .filter(|p| {
            std::fs::metadata(p)
                .is_ok_and(|m| m.file_type().is_block_device() || ctx.store.allow_nonblock)
        })
        .collect();
    targets.push(real.clone());
    for t in &targets {
        let r = run_raw(&wipefs, &["--all", "--force", &t.to_string_lossy()], 60)?;
        if !r.ok {
            return Err(OpError::failed(format!(
                "wipefs {}: {}",
                t.display(),
                r.stderr.trim()
            )));
        }
    }
    forget(ctx, &real);
    Ok(serde_json::json!({ "wiped": targets.len() }))
}
