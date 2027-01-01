//! Encrypted volumes of the node (the saved guest memory): a LUKS2 volume in a file with ext4 on it, or a natively encrypted ZFS
//! dataset, each mounted at a directory the policy names.
//!
//! * the key is a file of 32 random bytes the helper makes (root, 0400) at the first existing or the first listed place of
//!   `crypt_key_files`; the API never sees it, a request never names it;
//! * a new LUKS file is created (never replaced) in a directory below `crypt_roots` that is closed to the API, preallocated, and
//!   only a regular file is ever passed to `cryptsetup`: a block device is refused, so there is no disk to wipe (the disk guard of
//!   the SAN `vgcreate` has nothing to guard here); an existing volume is opened only if its file is a regular file the API account
//!   does not own or write, and only with the helper's own key;
//! * a dataset must match a `crypt_datasets` pattern, a mount point must be one of `crypt_mountpoints`; the mount of a LUKS volume is
//!   the system call on a directory descriptor opened without following a link, so the API cannot redirect it;
//! * after a mount the top of the volume belongs to the API account (0700), as the saved memory is written by it.
use super::own::{self, run};
use super::{mounts, zfs, Ctx, OpError, OpResult};
use crate::paths;
use crate::policy::glob_match;
use crate::proto::{AbsPath, CryptVolume, ZfsName};
use serde_json::json;
use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

pub const MAPPER: &str = "horcrux-saved-state";

fn dataset_ok(ctx: &Ctx, d: &ZfsName) -> Result<(), OpError> {
    if !ctx.enforce {
        return Ok(());
    }
    if ctx
        .policy
        .crypt_datasets
        .iter()
        .any(|g| glob_match(g, d.as_str()))
    {
        Ok(())
    } else {
        Err(OpError::refused(format!(
            "{} is not a dataset the policy allows an encrypted volume on (crypt_datasets)",
            d.as_str()
        )))
    }
}

fn mountpoint_ok(ctx: &Ctx, mp: &AbsPath) -> Result<PathBuf, OpError> {
    let p = mp.as_path();
    paths::plain(p).map_err(OpError::refused)?;
    if ctx.enforce && !ctx.policy.crypt_mountpoints.iter().any(|m| m == p) {
        return Err(OpError::refused(format!(
            "{} is not a mount point the policy lists (crypt_mountpoints)",
            mp.as_str()
        )));
    }
    Ok(p.to_path_buf())
}

/// An existing key file: a plain file of root (not the API's), nobody else may read it.
fn existing_key(ctx: &Ctx) -> Option<PathBuf> {
    ctx.policy.crypt_key_files.iter().find_map(|f| {
        let m = std::fs::symlink_metadata(f).ok()?;
        (m.is_file() && m.mode() & 0o077 == 0 && !ctx.policy.untrusted.contains(&m.uid()))
            .then(|| f.clone())
    })
}

/// The key file, made when `create` and there is none.
fn key_file(ctx: &Ctx, create: bool) -> Result<PathBuf, OpError> {
    if let Some(k) = existing_key(ctx) {
        return Ok(k);
    }
    if !create {
        return Err(OpError::failed(
            "the key file of the encrypted volume is missing: the volume cannot be unlocked",
        ));
    }
    let k = ctx
        .policy
        .crypt_key_files
        .first()
        .ok_or_else(|| OpError::refused("the policy lists no key file (crypt_key_files)"))?;
    let dir = k.parent().unwrap_or(Path::new("/"));
    if ctx.enforce {
        paths::closed_dir(&ctx.policy, &[dir.to_path_buf()], dir, false)
            .map_err(OpError::refused)?;
    } else {
        std::fs::create_dir_all(dir)
            .map_err(|e| OpError::failed(format!("{}: {e}", dir.display())))?;
    }
    let mut bytes = [0u8; 32];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut r| std::io::Read::read_exact(&mut r, &mut bytes))
        .map_err(|e| OpError::failed(format!("/dev/urandom: {e}")))?;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o400)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(k)
        .and_then(|mut f| f.write_all(&bytes))
        .map_err(|e| OpError::failed(format!("{}: {e}", k.display())))?;
    Ok(k.clone())
}

// statvfs field widths differ by platform: the casts are needed on 32-bit
#[allow(clippy::unnecessary_cast)]
fn free_bytes(dir: &Path) -> u64 {
    nix::sys::statvfs::statvfs(dir)
        .map(|s| s.blocks_available() as u64 * s.fragment_size() as u64)
        .unwrap_or(0)
}

fn image_name_ok(p: &Path) -> bool {
    p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
        !n.is_empty()
            && !n.starts_with(['-', '.'])
            && n.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    })
}

/// An existing LUKS file: a regular file (no link, no device) the API cannot write.
fn existing_image(ctx: &Ctx, image: &AbsPath) -> Result<PathBuf, OpError> {
    let p = image.as_path();
    paths::plain(p).map_err(OpError::refused)?;
    let f = own::open_nosym(p, nix::libc::O_RDONLY, 0)
        .map_err(|e| OpError::refused(format!("{}: {e}", image.as_str())))?;
    let m = f
        .metadata()
        .map_err(|e| OpError::failed(format!("{}: {e}", image.as_str())))?;
    if !m.is_file() {
        return Err(OpError::refused(format!(
            "{} is not a regular file (only a file volume is opened, never a device)",
            image.as_str()
        )));
    }
    if ctx.enforce && (ctx.policy.untrusted.contains(&m.uid()) || m.mode() & 0o022 != 0) {
        return Err(OpError::refused(format!(
            "{} belongs to the API account or is writable by others",
            image.as_str()
        )));
    }
    Ok(p.to_path_buf())
}

fn cryptsetup(ctx: &Ctx, args: &[&str]) -> Result<String, OpError> {
    run(&own::san_tool(ctx, "cryptsetup"), args)
}

fn mapper_dev(ctx: &Ctx) -> PathBuf {
    ctx.store.dev_dir.join("mapper").join(MAPPER)
}

/// Mount `dev` (ext4) on the directory `mp`: the system call on a descriptor of the directory opened without following links.
fn mount_dev(ctx: &Ctx, dev: &Path, mp: &Path) -> Result<(), OpError> {
    if !ctx.store.mount_tool.is_empty() {
        return run(
            &ctx.store.mount_tool,
            &[&dev.to_string_lossy(), &mp.to_string_lossy()],
        )
        .map(|_| ());
    }
    let d = own::open_nosym(mp, nix::libc::O_RDONLY | nix::libc::O_DIRECTORY, 0)
        .map_err(|e| OpError::refused(format!("{}: {e}", mp.display())))?;
    let via = format!("/proc/self/fd/{}", std::os::fd::AsRawFd::as_raw_fd(&d));
    nix::mount::mount(
        Some(dev),
        via.as_str(),
        Some("ext4"),
        nix::mount::MsFlags::MS_NOSUID | nix::mount::MsFlags::MS_NODEV,
        None::<&str>,
    )
    .map_err(|e| OpError::failed(format!("mount {} on {}: {e}", dev.display(), mp.display())))
}

/// The top of the volume is the API account's, private (by descriptor: the directory is not looked up twice).
fn hand_over(ctx: &Ctx, mp: &Path) {
    let Ok(d) = own::open_nosym(mp, nix::libc::O_RDONLY | nix::libc::O_DIRECTORY, 0) else {
        return;
    };
    hand_over_fd(ctx, &d);
}

fn hand_over_fd(ctx: &Ctx, d: &std::fs::File) {
    if let Some((uid, gid)) = ctx.policy.api.filter(|_| ctx.enforce) {
        let _ = std::os::unix::fs::fchown(d, Some(uid), Some(gid));
    }
    let _ = d.set_permissions(std::fs::Permissions::from_mode(0o700));
}

fn dev_key(m: &std::fs::Metadata) -> String {
    let d = m.dev();
    format!("{}:{}", nix::sys::stat::major(d), nix::sys::stat::minor(d))
}

/// The directory `mp` is the mount of the ZFS file system `d`: the descriptor's device is the one `mountinfo` gives for a `zfs`
/// mount of `d` at that path. A directory a taken-over API swapped in, or a mount that landed elsewhere, does not match.
fn verify_zfs_mount(ctx: &Ctx, d: &str, mp: &Path, fd: &std::fs::File) -> Result<(), OpError> {
    let m = fd
        .metadata()
        .map_err(|e| OpError::failed(format!("{}: {e}", mp.display())))?;
    match mounts::mountinfo_at(ctx, mp) {
        Some((ty, src, dev)) if ty == "zfs" && src == d && dev == dev_key(&m) => Ok(()),
        _ => Err(OpError::refused(format!(
            "{} is not the mount of {d} (the directory changed while it was mounted)",
            mp.display()
        ))),
    }
}

/// Mount or create a ZFS file system whose mount point is `mp`, without trusting the path twice: the directory is opened without
/// following a link BEFORE the mount (device and inode noted) and again AFTER; the new handle must be a different directory that
/// `mountinfo` names as the mount of `d`, else the mount is taken back and nothing is handed over. `zfs` resolves the path itself,
/// so this cannot prevent a swap, it makes it fail closed: the API's ownership never lands on a directory that is not the dataset.
fn zfs_mount_checked(
    ctx: &Ctx,
    d: &str,
    mp: &Path,
    mount: impl FnOnce() -> Result<(), OpError>,
) -> Result<std::fs::File, OpError> {
    let pre = own::open_nosym(mp, nix::libc::O_RDONLY | nix::libc::O_DIRECTORY, 0)
        .map_err(|e| OpError::refused(format!("{}: {e}", mp.display())))?;
    let m0 = pre
        .metadata()
        .map_err(|e| OpError::failed(format!("{}: {e}", mp.display())))?;
    if ctx.enforce && (ctx.policy.untrusted.contains(&m0.uid()) || m0.mode() & 0o022 != 0) {
        return Err(OpError::refused(format!(
            "{} belongs to the API account or is writable by others",
            mp.display()
        )));
    }
    mount()?;
    let checked = own::open_nosym(mp, nix::libc::O_RDONLY | nix::libc::O_DIRECTORY, 0)
        .map_err(|e| OpError::refused(format!("{}: {e}", mp.display())))
        .and_then(|post| {
            let m1 = post
                .metadata()
                .map_err(|e| OpError::failed(format!("{}: {e}", mp.display())))?;
            if (m1.dev(), m1.ino()) == (m0.dev(), m0.ino()) {
                return Err(OpError::refused(format!(
                    "{} is still the directory it was before the mount",
                    mp.display()
                )));
            }
            verify_zfs_mount(ctx, d, mp, &post)?;
            Ok(post)
        });
    if checked.is_err() {
        let _ = zfs::zfs(ctx, &["unmount", "--", d]);
    }
    checked
}

fn make_mountpoint(mp: &Path) -> Result<(), OpError> {
    match std::fs::symlink_metadata(mp) {
        Ok(m) if m.is_dir() => Ok(()),
        Ok(_) => Err(OpError::refused(format!(
            "{} exists and is not a directory",
            mp.display()
        ))),
        Err(_) => std::fs::create_dir_all(mp)
            .map_err(|e| OpError::failed(format!("{}: {e}", mp.display()))),
    }
}

fn luks_unlocked(ctx: &Ctx) -> bool {
    mapper_dev(ctx).exists()
}

pub fn query(ctx: &Ctx, v: &CryptVolume) -> OpResult {
    match v {
        CryptVolume::Luks { image } => {
            let p = image.as_path();
            paths::plain(p).map_err(OpError::refused)?;
            let m = std::fs::symlink_metadata(p).ok();
            Ok(json!({
                "exists": m.as_ref().is_some_and(|m| m.is_file()),
                "size_bytes": m.map(|m| m.len()).unwrap_or(0),
                "unlocked": luks_unlocked(ctx),
                "free_bytes": free_bytes(p.parent().unwrap_or(Path::new("/"))),
            }))
        }
        CryptVolume::Zfs { dataset } => {
            dataset_ok(ctx, dataset)?;
            let d = dataset.as_str();
            let exists = zfs::zfs(ctx, &["list", "-H", "-o", "name", "--", d]).is_ok();
            let props = if exists {
                zfs::zfs(
                    ctx,
                    &[
                        "get",
                        "-H",
                        "-o",
                        "value",
                        "encryption,keystatus,mounted,mountpoint",
                        "--",
                        d,
                    ],
                )
                .unwrap_or_default()
            } else {
                String::new()
            };
            let l: Vec<&str> = props.lines().collect();
            let parent = d.rsplit_once('/').map(|x| x.0).unwrap_or(d);
            let pool = d.split('/').next().unwrap_or(d);
            let parent_exists = zfs::zfs(ctx, &["list", "-H", "-o", "name", "--", parent]).is_ok();
            let avail_of = if parent_exists { parent } else { pool };
            let avail = zfs::zfs(
                ctx,
                &["get", "-Hp", "-o", "value", "available", "--", avail_of],
            )
            .ok()
            .and_then(|t| t.trim().parse::<u64>().ok());
            Ok(json!({
                "exists": exists,
                "encryption": l.first().unwrap_or(&""),
                "keystatus": l.get(1).unwrap_or(&""),
                "mounted": l.get(2).is_some_and(|m| *m == "yes"),
                "mountpoint": l.get(3).unwrap_or(&""),
                "parent_exists": parent_exists,
                "available_bytes": avail,
            }))
        }
    }
}

fn undo_luks(ctx: &Ctx, image: &Path) {
    let _ = cryptsetup(ctx, &["close", MAPPER]);
    let _ = std::fs::remove_file(image);
}

pub fn create(ctx: &Ctx, v: &CryptVolume, mountpoint: &AbsPath, size: u64) -> OpResult {
    let mp = mountpoint_ok(ctx, mountpoint)?;
    match v {
        CryptVolume::Luks { image } => {
            let img = image.as_path();
            paths::plain(img).map_err(OpError::refused)?;
            let dir = img.parent().unwrap_or(Path::new("/"));
            if !image_name_ok(img) {
                return Err(OpError::refused(format!(
                    "{} is not a plain file name",
                    image.as_str()
                )));
            }
            if ctx.enforce {
                paths::closed_dir(&ctx.policy, &ctx.policy.crypt_roots, dir, true)
                    .map_err(OpError::refused)?;
            } else {
                std::fs::create_dir_all(dir)
                    .map_err(|e| OpError::failed(format!("{}: {e}", dir.display())))?;
            }
            if luks_unlocked(ctx) {
                return Err(OpError::refused(
                    "an encrypted save volume is open already on this node",
                ));
            }
            if free_bytes(dir) < size + (1 << 30) {
                return Err(OpError::refused(format!(
                    "{} has too little free space for a {} GiB volume",
                    dir.display(),
                    size >> 30
                )));
            }
            let key = key_file(ctx, true)?;
            let key_s = key.to_string_lossy().to_string();
            // new, never replaced; a regular file is all `cryptsetup` is ever given
            let f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(nix::libc::O_NOFOLLOW)
                .open(img)
                .map_err(|e| OpError::refused(format!("{}: {e}", img.display())))?;
            // fallocate, not sparse: the space must exist when the guests are saved
            if let Err(e) =
                nix::fcntl::posix_fallocate(std::os::fd::AsRawFd::as_raw_fd(&f), 0, size as i64)
            {
                let _ = std::fs::remove_file(img);
                return Err(OpError::failed(format!("{}: {e}", img.display())));
            }
            drop(f);
            let img_s = img.to_string_lossy().to_string();
            let fail = |e: OpError| {
                undo_luks(ctx, img);
                Err(e)
            };
            if let Err(e) = cryptsetup(
                ctx,
                &[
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
                    &key_s,
                    &img_s,
                ],
            ) {
                return fail(e);
            }
            if let Err(e) = cryptsetup(ctx, &["open", "--key-file", &key_s, &img_s, MAPPER]) {
                return fail(e);
            }
            let dev = mapper_dev(ctx);
            if let Err(e) = run(
                &own::san_tool(ctx, "mkfs.ext4"),
                &["-q", "-m", "0", &dev.to_string_lossy()],
            ) {
                return fail(e);
            }
            if let Err(e) = make_mountpoint(&mp).and_then(|_| mount_dev(ctx, &dev, &mp)) {
                return fail(e);
            }
            hand_over(ctx, &mp);
            Ok(json!({"image": img_s, "key_file": key_s}))
        }
        CryptVolume::Zfs { dataset } => {
            dataset_ok(ctx, dataset)?;
            let d = dataset.as_str();
            if zfs::zfs(ctx, &["list", "-H", "-o", "name", "--", d]).is_ok() {
                return Err(OpError::refused(format!("{d} exists already")));
            }
            let comps: Vec<&str> = d.split('/').collect();
            if comps.len() != 3 {
                return Err(OpError::refused(
                    "the dataset must be POOL/NAME/NAME (its parent is made if it is missing)",
                ));
            }
            let parent = format!("{}/{}", comps[0], comps[1]);
            let parent_exists = zfs::zfs(ctx, &["list", "-H", "-o", "name", "--", &parent]).is_ok();
            let avail_of = if parent_exists {
                parent.as_str()
            } else {
                comps[0]
            };
            let avail: u64 = zfs::zfs(
                ctx,
                &["get", "-Hp", "-o", "value", "available", "--", avail_of],
            )?
            .trim()
            .parse()
            .map_err(|_| OpError::failed(format!("cannot read the free space of {avail_of}")))?;
            if size > avail {
                return Err(OpError::refused(format!(
                    "{avail_of} has too little free space for a {} GiB quota",
                    size >> 30
                )));
            }
            let key = key_file(ctx, true)?;
            if !parent_exists {
                zfs::zfs(
                    ctx,
                    &[
                        "create",
                        "-o",
                        "canmount=off",
                        "-o",
                        "mountpoint=none",
                        "--",
                        &parent,
                    ],
                )?;
            }
            make_mountpoint(&mp)?;
            let args = [
                "create".to_string(),
                "-o".into(),
                "encryption=aes-256-gcm".into(),
                "-o".into(),
                "keyformat=raw".into(),
                "-o".into(),
                format!("keylocation=file://{}", key.display()),
                "-o".into(),
                format!("mountpoint={}", mp.display()),
                "-o".into(),
                "atime=off".into(),
                "-o".into(),
                format!("quota={size}"),
                "-o".into(),
                "com.horcrux:purpose=saved-state".into(),
                "--".into(),
                d.to_string(),
            ];
            let top = zfs_mount_checked(ctx, d, &mp, || {
                zfs::zfs(ctx, &args.iter().map(String::as_str).collect::<Vec<_>>()).map(|_| ())
            })?;
            hand_over_fd(ctx, &top);
            Ok(json!({"dataset": d, "key_file": key.to_string_lossy()}))
        }
    }
}

pub fn open(ctx: &Ctx, v: &CryptVolume, mountpoint: &AbsPath) -> OpResult {
    let mp = mountpoint_ok(ctx, mountpoint)?;
    match v {
        CryptVolume::Luks { image } => {
            let img = existing_image(ctx, image)?;
            let key = key_file(ctx, false)?;
            let dev = mapper_dev(ctx);
            if !luks_unlocked(ctx) {
                cryptsetup(
                    ctx,
                    &[
                        "open",
                        "--key-file",
                        &key.to_string_lossy(),
                        &img.to_string_lossy(),
                        MAPPER,
                    ],
                )?;
            }
            if mounts::mounted_at(ctx, &mp).is_none() {
                make_mountpoint(&mp)?;
                mount_dev(ctx, &dev, &mp)?;
            }
            hand_over(ctx, &mp);
            Ok(json!({"unlocked": true}))
        }
        CryptVolume::Zfs { dataset } => {
            dataset_ok(ctx, dataset)?;
            let d = dataset.as_str();
            let props = zfs::zfs(
                ctx,
                &[
                    "get",
                    "-H",
                    "-o",
                    "value",
                    "keystatus,mounted,mountpoint",
                    "--",
                    d,
                ],
            )
            .map_err(|_| {
                OpError::failed(format!(
                    "the saved-state dataset {d} does not exist (pool not imported?)"
                ))
            })?;
            let l: Vec<&str> = props.lines().collect();
            // the directory that gets the API's ownership is the dataset's own mount point, and the one the policy lists
            if l.get(2).copied() != mp.to_str() {
                return Err(OpError::refused(format!(
                    "{d} is mounted at {}, not at {}",
                    l.get(2).unwrap_or(&"?"),
                    mp.display()
                )));
            }
            if l.first().copied() != Some("available") {
                zfs::zfs(ctx, &["load-key", "--", d])?;
            }
            let top = if l.get(1).copied() != Some("yes") {
                zfs_mount_checked(ctx, d, &mp, || zfs::zfs(ctx, &["mount", d]).map(|_| ()))?
            } else {
                let fd = own::open_nosym(&mp, nix::libc::O_RDONLY | nix::libc::O_DIRECTORY, 0)
                    .map_err(|e| OpError::refused(format!("{}: {e}", mp.display())))?;
                verify_zfs_mount(ctx, d, &mp, &fd)?;
                fd
            };
            hand_over_fd(ctx, &top);
            Ok(json!({"unlocked": true}))
        }
    }
}
