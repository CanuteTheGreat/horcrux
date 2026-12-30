//! One helper-owned, read-only loop mount at a time. The request cannot name
//! a device, filesystem, mount options, destination or unmount target.
use super::{own, Ctx, OpError, OpResult};
use crate::{
    paths::{self, Kind, Want},
    proto::AbsPath,
};
use std::{os::unix::fs::MetadataExt, path::Path};

fn tool(ctx: &Ctx, name: &str, args: &[&str]) -> Result<String, OpError> {
    let out = own::run_raw(&own::san_tool(ctx, name), args, 30)?;
    if !out.ok {
        return Err(OpError::failed(format!("scan {name} failed")));
    }
    Ok(out.stdout)
}

pub fn mount(ctx: &Ctx, image: &AbsPath, ro: bool) -> OpResult {
    let path = Path::new(image.as_str());
    if !ro
        || !matches!(
            path.extension().and_then(|s| s.to_str()),
            Some("raw" | "img")
        )
        || path.starts_with("/dev")
    {
        return Err(OpError::refused("scan needs a read-only raw image"));
    }
    let mut policy = ctx.policy.clone();
    policy.rw_roots.clear();
    policy.ro_roots = policy.scan_roots.clone();
    paths::check(&policy, path, Kind::File, Want::Ro).map_err(OpError::refused)?;
    let meta = path
        .symlink_metadata()
        .map_err(|_| OpError::refused("missing scan image"))?;
    if !meta.is_file() || meta.nlink() != 1 || meta.len() < 512 || policy.open_to_api(&meta) {
        return Err(OpError::refused("unsafe scan image"));
    }
    let mut lease = ctx.scan.lock().unwrap_or_else(|e| e.into_inner());
    if lease.is_some() {
        return Err(OpError::refused("a scan is active"));
    }
    let mount = ctx.store.root.join("run/horcrux-scan");
    std::fs::create_dir(&mount).map_err(|_| OpError::refused("scan directory busy"))?;
    let mp = mount
        .to_str()
        .ok_or_else(|| OpError::refused("bad scan path"))?;
    let result = (|| {
        let out = tool(
            ctx,
            "losetup",
            &[
                "--find",
                "--show",
                "--read-only",
                "--partscan",
                "--",
                image.as_str(),
            ],
        )?;
        let dev = out.trim();
        if !dev
            .strip_prefix("/dev/loop")
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        {
            return Err(OpError::failed("invalid loop device"));
        }
        let attempt = (|| {
            let rows = tool(ctx, "lsblk", &["-nrpo", "PATH,FSTYPE", dev])?;
            for line in rows.lines() {
                let mut words = line.split_whitespace();
                let (Some(part), Some(fs)) = (words.next(), words.next()) else {
                    continue;
                };
                if part != dev
                    && !part
                        .strip_prefix(dev)
                        .and_then(|s| s.strip_prefix('p'))
                        .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
                {
                    continue;
                }
                let options = match fs {
                    "ext2" | "ext3" | "ext4" => "ro,nosuid,nodev,noexec,noload",
                    "xfs" => "ro,nosuid,nodev,noexec,norecovery",
                    "vfat" => "ro,nosuid,nodev,noexec",
                    _ => continue,
                };
                if tool(ctx, "mount", &["-i", "-t", fs, "-o", options, part, mp]).is_ok() {
                    *lease = Some(dev.to_owned());
                    return Ok(serde_json::json!({"mountpoint":mp}));
                }
            }
            Err(OpError::failed("no supported guest filesystem"))
        })();
        if attempt.is_err() {
            let _ = tool(ctx, "losetup", &["--detach", dev]);
        }
        attempt
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir(mount);
    }
    result
}

pub fn unmount(ctx: &Ctx) -> OpResult {
    let mut lease = ctx.scan.lock().unwrap_or_else(|e| e.into_inner());
    let dev = lease
        .as_deref()
        .ok_or_else(|| OpError::refused("no helper scan"))?;
    let mount = ctx.store.root.join("run/horcrux-scan");
    tool(ctx, "umount", &[&mount.to_string_lossy()])?;
    tool(ctx, "losetup", &["--detach", dev])?;
    *lease = None;
    std::fs::remove_dir(mount).map_err(|e| OpError::failed(e.to_string()))?;
    Ok(serde_json::json!({}))
}
