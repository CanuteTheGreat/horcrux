//! Family 3, storage: BtrFS subvolumes, snapshots, compression property, defragmentation.
//!
//! Where: every path is below a write root of the policy (`rw_roots`) and every directory down to it is closed to the API (the
//! same walk as for images). Whose: a subvolume the helper made (or a snapshot of one it made) carries a root-owned record
//! (`<sidecar>/.isolation/btrfs-managed/..`); only such a subvolume is deleted, snapshotted, defragmented or given a compression property, and never one a running VM has a disk in.
//! How: fixed argument layouts, paths after `--`, a compression enum; no free-form option. Deleting never recurses over a mount
//! point or a path outside the roots, and the filesystem root of a pool (a write root itself) is never a target.
use super::own::run;
use super::{Ctx, OpError, OpResult};
use crate::paths::{self, Kind};
use crate::proto::{AbsPath, BtrfsCompress, BtrfsWhat};
use serde_json::json;
use std::path::{Path, PathBuf};

fn tool(ctx: &Ctx) -> Vec<String> {
    if ctx.store.btrfs_tool.is_empty() {
        vec!["btrfs".to_string()]
    } else {
        ctx.store.btrfs_tool.clone()
    }
}

fn mark_file(ctx: &Ctx, p: &Path) -> Option<PathBuf> {
    let name = p.to_str()?.replace('%', "%25").replace('/', "%2F");
    (name.len() <= 200).then(|| {
        ctx.policy
            .sidecar_dir
            .join(".isolation")
            .join("btrfs-managed")
            .join(name)
    })
}

fn mark(ctx: &Ctx, p: &Path) -> Result<(), OpError> {
    use std::os::unix::fs::PermissionsExt;
    let f = mark_file(ctx, p).ok_or_else(|| OpError::refused("path too long"))?;
    let d = f.parent().unwrap();
    std::fs::create_dir_all(d).map_err(|e| OpError::failed(format!("{}: {e}", d.display())))?;
    let _ = std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700));
    std::fs::write(&f, b"1").map_err(|e| OpError::failed(format!("{}: {e}", f.display())))
}

fn marked(ctx: &Ctx, p: &Path) -> bool {
    mark_file(ctx, p).is_some_and(|f| f.exists())
}

/// A path that must not exist yet, parent closed, below a write root.
fn new_path(ctx: &Ctx, p: &AbsPath) -> Result<PathBuf, OpError> {
    if std::fs::symlink_metadata(p.as_str()).is_ok() {
        return Err(OpError::refused(format!("{} exists already", p.as_str())));
    }
    if !ctx.enforce {
        return Ok(PathBuf::from(p.as_str()));
    }
    paths::check_new(&ctx.policy, Path::new(p.as_str()), Kind::File).map_err(OpError::refused)
}

/// An existing directory strictly below a write root, closed to the API all the way down (itself included).
fn existing_dir(ctx: &Ctx, p: &AbsPath) -> Result<PathBuf, OpError> {
    let t = Path::new(p.as_str());
    if !ctx.enforce {
        return Ok(t.to_path_buf());
    }
    let m = std::fs::symlink_metadata(t)
        .map_err(|e| OpError::refused(format!("{}: {e}", t.display())))?;
    if !m.is_dir() {
        return Err(OpError::refused(format!(
            "{} is not a directory",
            t.display()
        )));
    }
    // the walk for a would-be child checks every directory down to `t` itself
    let probe = t.join(".horcrux-probe");
    paths::check_new(&ctx.policy, &probe, Kind::File).map_err(OpError::refused)?;
    Ok(t.to_path_buf())
}

fn need_mark(ctx: &Ctx, p: &Path) -> Result<(), OpError> {
    if ctx.enforce && !marked(ctx, p) {
        return Err(OpError::refused(format!(
            "{} is not a subvolume the helper made",
            p.display()
        )));
    }
    Ok(())
}

fn held_below(ctx: &Ctx, dir: &Path) -> Result<(), OpError> {
    if !ctx.enforce {
        return Ok(());
    }
    let real = super::own::canon(dir);
    if horcrux_isolate::rw_paths_of_other_vms("")
        .iter()
        .any(|h| super::own::canon(h).starts_with(&real))
    {
        return Err(OpError::refused(format!(
            "a running VM has a disk in {}",
            dir.display()
        )));
    }
    Ok(())
}

pub fn create(ctx: &Ctx, path: &AbsPath) -> OpResult {
    let p = new_path(ctx, path)?;
    run(
        &tool(ctx),
        &["subvolume", "create", "--", &p.to_string_lossy()],
    )?;
    mark(ctx, &p)?;
    Ok(json!({"path": p.to_string_lossy()}))
}

pub fn delete(ctx: &Ctx, path: &AbsPath) -> OpResult {
    let p = existing_dir(ctx, path)?;
    need_mark(ctx, &p)?;
    held_below(ctx, &p)?;
    run(
        &tool(ctx),
        &["subvolume", "delete", "--", &p.to_string_lossy()],
    )?;
    if let Some(f) = mark_file(ctx, &p) {
        let _ = std::fs::remove_file(f);
    }
    Ok(serde_json::Value::Null)
}

pub fn snapshot(ctx: &Ctx, source: &AbsPath, dest: &AbsPath, readonly: bool) -> OpResult {
    let s = existing_dir(ctx, source)?;
    need_mark(ctx, &s)?;
    let d = new_path(ctx, dest)?;
    let (s, d) = (
        s.to_string_lossy().to_string(),
        d.to_string_lossy().to_string(),
    );
    let mut a = vec!["subvolume", "snapshot"];
    if readonly {
        a.push("-r");
    }
    a.extend(["--", &s, &d]);
    run(&tool(ctx), &a)?;
    mark(ctx, Path::new(&d))?;
    Ok(json!({"path": d}))
}

pub fn query(ctx: &Ctx, what: &BtrfsWhat) -> OpResult {
    let text = match what {
        BtrfsWhat::Snapshots { path } => {
            let p = existing_dir(ctx, path)?;
            run(
                &tool(ctx),
                &["subvolume", "list", "-s", "--", &p.to_string_lossy()],
            )?
        }
        BtrfsWhat::Usage { path } => {
            let p = existing_dir(ctx, path)?;
            run(
                &tool(ctx),
                &["filesystem", "usage", "-b", "--", &p.to_string_lossy()],
            )?
        }
    };
    Ok(json!({"text": text}))
}

pub fn set_compression(ctx: &Ctx, path: &AbsPath, algo: BtrfsCompress) -> OpResult {
    let p = existing_dir(ctx, path)?;
    need_mark(ctx, &p)?;
    run(
        &tool(ctx),
        &[
            "property",
            "set",
            &p.to_string_lossy(),
            "compression",
            algo.as_str(),
        ],
    )?;
    Ok(serde_json::Value::Null)
}

pub fn defrag(ctx: &Ctx, path: &AbsPath) -> OpResult {
    let p = existing_dir(ctx, path)?;
    need_mark(ctx, &p)?;
    held_below(ctx, &p)?;
    run(
        &tool(ctx),
        &["filesystem", "defragment", "-r", "--", &p.to_string_lossy()],
    )?;
    Ok(serde_json::Value::Null)
}
