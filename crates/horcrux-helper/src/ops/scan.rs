//! Helper-owned, read-only mounts, each in a directory of its own (at most [`MAX_SCANS`] at a time; a fifth is answered "waiting for
//! another scan" at once, and so is a request that arrives while another is still being attached). The request cannot name a device, filesystem, mount options, destination or
//! unmount target. A raw image gets a read-only loop device; a qcow2 (or other virtual disk) image is attached read-only to a free
//! `/dev/nbdN` by `qemu-nbd`, which is disconnected again at the end. In the daemon only a closed regular image below a scan root is
//! accepted; a root API that calls the operation in-process (`!ctx.enforce`) may also name a block device, as it did before.
use super::{image::qemu_img, own, Ctx, OpError, OpResult};
use crate::{
    paths::{self, Kind, Want},
    proto::AbsPath,
};
use std::{
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::Path,
};

/// How many scan or import mounts are held at the same time.
pub const MAX_SCANS: usize = 4;

/// What the user reads when no slot is free (the API waits and asks again before it shows this).
pub const WAITING: &str = "waiting for another scan: the helper is busy with another scan or import mount, try again in a moment";

fn tool(ctx: &Ctx, name: &str, args: &[&str]) -> Result<String, OpError> {
    let out = own::run_raw(&own::san_tool(ctx, name), args, 30)?;
    if !out.ok {
        return Err(OpError::failed(format!("scan {name} failed")));
    }
    Ok(out.stdout)
}

/// What the scan has to give back: `loop:/dev/loopN`, `nbd:/dev/nbdN` or `dev:` (a block device that was only mounted).
fn release(ctx: &Ctx, what: &str) -> Result<(), OpError> {
    if let Some(dev) = what.strip_prefix("loop:") {
        tool(ctx, "losetup", &["--detach", dev])?;
    } else if let Some(dev) = what.strip_prefix("nbd:") {
        tool(ctx, "qemu-nbd", &["--disconnect", dev])?;
    }
    Ok(())
}

fn mount_options(fs: &str) -> Option<&'static str> {
    Some(match fs {
        "ext2" | "ext3" | "ext4" => "ro,nosuid,nodev,noexec,noload",
        "xfs" => "ro,nosuid,nodev,noexec,norecovery",
        "vfat" | "btrfs" | "ntfs" | "ntfs3" | "f2fs" => "ro,nosuid,nodev,noexec",
        _ => return None,
    })
}

/// A file system that holds an OS (so a scan of the directory finds real packages).
fn looks_like_root(mp: &Path) -> bool {
    mp.join("etc/os-release").exists()
        || mp.join("var/lib/dpkg/status").exists()
        || mp.join("var/lib/rpm").is_dir()
        || mp.join("lib/apk/db/installed").exists()
        || mp.join("var/db/pkg").is_dir()
        || mp.join("Windows/System32").is_dir()
}

enum Source {
    /// a raw image: a read-only loop device
    Raw,
    /// a virtual disk image of this `qemu-nbd --format`
    Nbd(String),
    /// a block device, mounted as it is
    Device,
}

/// The format of an image a root API named without a telling extension (what `qemu-img info` says).
fn probe_format(ctx: &Ctx, path: &Path) -> Result<String, OpError> {
    let q = qemu_img(ctx);
    let out = own::run_raw(
        &q,
        &["info", "--output=json", "-U", &path.to_string_lossy()],
        30,
    )?;
    let v: serde_json::Value = serde_json::from_str(&out.stdout).unwrap_or_default();
    Ok(v["format"].as_str().unwrap_or("raw").to_string())
}

fn source_of(ctx: &Ctx, path: &Path, meta: &std::fs::Metadata) -> Result<Source, OpError> {
    if meta.file_type().is_block_device() {
        return Ok(Source::Device);
    }
    let fmt = match path.extension().and_then(|s| s.to_str()) {
        Some("raw" | "img") => "raw".to_string(),
        Some("qcow2") => "qcow2".to_string(),
        _ if !ctx.enforce => probe_format(ctx, path)?,
        _ => return Err(OpError::refused("scan needs a read-only raw image")),
    };
    Ok(match fmt.as_str() {
        "raw" => Source::Raw,
        "qcow2" | "qcow" | "vmdk" | "vdi" | "vpc" | "vhdx" | "qed" => Source::Nbd(fmt),
        _ => return Err(OpError::refused("scan does not know this image format")),
    })
}

/// Attach the image and return the device to look at and what to give back.
fn attach(ctx: &Ctx, image: &AbsPath, source: &Source) -> Result<(String, String), OpError> {
    match source {
        Source::Device => Ok((image.as_str().to_owned(), "dev:".into())),
        Source::Raw => {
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
            Ok((dev.to_owned(), format!("loop:{dev}")))
        }
        Source::Nbd(fmt) => {
            let _ = own::run_raw(
                &own::san_tool(ctx, "modprobe"),
                &["-q", "nbd", "max_part=16"],
                30,
            );
            for i in 0..16 {
                let size =
                    std::fs::read_to_string(ctx.store.sys_block.join(format!("nbd{i}/size")))
                        .map(|s| s.trim().to_string())
                        .unwrap_or_default();
                if size != "0" {
                    continue; // in use
                }
                let dev = format!("/dev/nbd{i}");
                if tool(
                    ctx,
                    "qemu-nbd",
                    &[
                        "--read-only",
                        "--format",
                        fmt,
                        "--connect",
                        &dev,
                        image.as_str(),
                    ],
                )
                .is_ok()
                {
                    // the kernel needs a moment to read the partition table
                    std::thread::sleep(std::time::Duration::from_millis(500));
                    return Ok((dev.clone(), format!("nbd:{dev}")));
                }
            }
            Err(OpError::failed(
                "no free nbd device to attach the disk read-only",
            ))
        }
    }
}

pub fn mount(ctx: &Ctx, image: &AbsPath, ro: bool) -> OpResult {
    let path = Path::new(image.as_str());
    if !ro {
        return Err(OpError::refused("scan needs a read-only raw image"));
    }
    let meta = if ctx.enforce {
        if path.starts_with("/dev") {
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
        meta
    } else {
        let meta = path
            .metadata()
            .map_err(|_| OpError::refused("missing scan image"))?;
        if !(meta.is_file() || meta.file_type().is_block_device()) {
            return Err(OpError::refused(
                "scan needs an image file or a block device",
            ));
        }
        meta
    };
    let source = source_of(ctx, path, &meta)?;
    // one attach at a time (the free nbd device is picked from sysfs); another request is not left hanging behind it
    let _attaching = ctx
        .scan_attach
        .try_lock()
        .map_err(|_| OpError::refused(WAITING))?;
    let mount = {
        let lease = ctx.scan.lock().unwrap_or_else(|e| e.into_inner());
        let slot = (0..MAX_SCANS)
            .find(|i| !lease.iter().any(|(m, _)| *m == slot_dir(ctx, *i)))
            .ok_or_else(|| OpError::refused(WAITING))?;
        slot_dir(ctx, slot)
    };
    std::fs::create_dir(&mount).map_err(|_| OpError::refused("scan directory busy"))?;
    let mp = mount
        .to_str()
        .ok_or_else(|| OpError::refused("bad scan path"))?;
    let result = (|| {
        let (dev, held) = attach(ctx, image, &source)?;
        let attempt = (|| {
            // a device that was attached a moment ago is still being scanned for partitions (the probe then finds no file system):
            // ask again for a short while before deciding that there is none
            let mut rows = String::new();
            for round in 0..20 {
                rows = tool(ctx, "lsblk", &["-nrpo", "PATH,FSTYPE", &dev])?;
                let seen = rows.lines().any(|l| l.split_whitespace().nth(1).is_some());
                if seen || matches!(source, Source::Device) || round == 19 {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
            let mut cands: Vec<(String, &str, &str)> = Vec::new();
            let mut first = true;
            for line in rows.lines() {
                let mut words = line.split_whitespace();
                let (Some(part), Some(fs)) = (words.next(), words.next()) else {
                    first = false;
                    continue;
                };
                if let Some(why) = encrypted(fs) {
                    return Err(OpError::failed(format!(
                        "the guest disk is encrypted ({why}); scan the running guest through its agent instead"
                    )));
                }
                // a block device is mounted as it is (lsblk names it by its mapper path); an image: itself or its partitions
                let ours = if matches!(source, Source::Device) {
                    first
                } else {
                    part == dev
                        || part
                            .strip_prefix(dev.as_str())
                            .and_then(|s| s.strip_prefix('p'))
                            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
                };
                first = false;
                if !ours {
                    continue;
                }
                if let Some(options) = mount_options(fs) {
                    let part: &str = if matches!(source, Source::Device) {
                        &dev
                    } else {
                        part
                    };
                    cands.push((part.to_owned(), fs, options));
                }
            }
            let go = |c: &(String, &str, &str)| {
                tool(ctx, "mount", &["-i", "-t", c.1, "-o", c.2, &c.0, mp]).is_ok()
            };
            let mut fallback = None;
            for c in &cands {
                if go(c) {
                    if looks_like_root(Path::new(mp)) {
                        return Ok(held.clone());
                    }
                    let _ = tool(ctx, "umount", &[mp]);
                    fallback.get_or_insert(c);
                }
            }
            match fallback {
                Some(c) if go(c) => Ok(held.clone()),
                _ if cands.is_empty() => Err(OpError::failed(
                    "no mountable guest file system was found on the disk",
                )),
                _ => Err(OpError::failed(
                    "the guest file system could not be mounted read-only",
                )),
            }
        })();
        if attempt.is_err() {
            let _ = release(ctx, &held);
        }
        attempt
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir(&mount);
    }
    let held = result?;
    let mp_s = mount.to_string_lossy().into_owned();
    ctx.scan
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((mount, held));
    Ok(serde_json::json!({"mountpoint":mp_s}))
}

/// The mount directory of slot `i`: the first keeps the name it always had.
fn slot_dir(ctx: &Ctx, i: usize) -> std::path::PathBuf {
    let base = ctx.store.root.join("run");
    if i == 0 {
        base.join("horcrux-scan")
    } else {
        base.join(format!("horcrux-scan-{i}"))
    }
}

fn encrypted(fs: &str) -> Option<&'static str> {
    match fs {
        "crypto_LUKS" => Some("LUKS"),
        "BitLocker" => Some("BitLocker"),
        _ => None,
    }
}

pub fn unmount(ctx: &Ctx, mountpoint: Option<&AbsPath>) -> OpResult {
    let mut lease = ctx.scan.lock().unwrap_or_else(|e| e.into_inner());
    let at = match mountpoint {
        Some(m) => lease.iter().position(|(d, _)| d.as_path() == m.as_path()),
        None if lease.len() == 1 => Some(0),
        None if lease.is_empty() => None,
        None => {
            return Err(OpError::refused(
                "several scans are held: name the mount point",
            ))
        }
    }
    .ok_or_else(|| OpError::refused("no helper scan"))?;
    let (mount, held) = lease[at].clone();
    tool(ctx, "umount", &[&mount.to_string_lossy()])?;
    release(ctx, &held)?;
    lease.remove(at);
    std::fs::remove_dir(mount).map_err(|e| OpError::failed(e.to_string()))?;
    Ok(serde_json::json!({}))
}
