//! Family 3, storage: Ceph RBD images (`rbd`, `ceph`).
//!
//! Where: only pools the policy names (`ceph_pools`; empty = every change is refused). Whose: the helper marks each image it
//! creates, clones or imports (`rbd image-meta set ... horcrux.managed 1`); removal, rollback, resize, protect and unmapping need
//! that mark, so another product's image in the same pool is never touched. In use: an image with a kernel mapping a running VM,
//! a mount or a stacked device holds is refused. The cephx identity (`--conf`, `--id`, `--keyring`) comes from the policy, files
//! owned by root only; a request carries no path and no secret. Nothing runs through a shell: the copy pipes two processes.
use super::own::{self, run};
use super::{Ctx, OpError, OpResult};
use crate::proto::{AbsPath, CephQuery, RbdDevice, RbdName, RbdPoolPath, SnapLabel, SourceFormat};
use serde_json::json;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

const MARK_KEY: &str = "horcrux.managed";

pub(super) fn tool(ctx: &Ctx, rbd: bool) -> Vec<String> {
    let (v, var, def) = if rbd {
        (&ctx.store.rbd_tool, "HORCRUX_RBD_BIN", "rbd")
    } else {
        (&ctx.store.ceph_tool, "HORCRUX_CEPH_BIN", "ceph")
    };
    if !v.is_empty() {
        return v.clone();
    }
    vec![std::env::var(var)
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| def.into())]
}

fn root_file(p: &Path) -> Result<String, OpError> {
    let m = std::fs::metadata(p).map_err(|e| OpError::refused(format!("{}: {e}", p.display())))?;
    if !m.is_file() || m.uid() != 0 || m.mode() & 0o022 != 0 {
        return Err(OpError::refused(format!(
            "{} is not a file owned by root and closed to others",
            p.display()
        )));
    }
    Ok(p.to_string_lossy().to_string())
}

/// The identity arguments: from the policy, root-owned files only. Nothing in direct mode (today's behaviour).
pub(super) fn ident(ctx: &Ctx) -> Result<Vec<String>, OpError> {
    let mut a = vec![];
    if !ctx.enforce {
        // the switch is off: the cluster and client id the node's environment names (as the VM code always passed them)
        if let Some(c) = std::env::var("HORCRUX_CEPH_CONF")
            .ok()
            .filter(|s| !s.trim().is_empty())
        {
            a.push("--conf".into());
            a.push(c);
        }
        if let Some(i) = std::env::var("HORCRUX_CEPH_ID")
            .ok()
            .map(|s| s.trim().trim_start_matches("client.").to_string())
            .filter(|s| !s.is_empty())
        {
            a.push("--id".into());
            a.push(i);
        }
        return Ok(a);
    }
    if let Some(c) = &ctx.policy.ceph_conf {
        a.push("--conf".into());
        a.push(root_file(c)?);
    }
    if let Some(i) = &ctx.policy.ceph_id {
        a.push("--id".into());
        a.push(i.clone());
    }
    if let Some(k) = &ctx.policy.ceph_keyring {
        a.push("--keyring".into());
        a.push(root_file(k)?);
    }
    Ok(a)
}

fn call(ctx: &Ctx, rbd: bool, args: &[&str]) -> Result<String, OpError> {
    let id = ident(ctx)?;
    let mut all: Vec<&str> = id.iter().map(String::as_str).collect();
    all.extend_from_slice(args);
    run(&tool(ctx, rbd), &all)
}

fn pool_allowed(ctx: &Ctx, pool: &RbdPoolPath) -> Result<(), OpError> {
    if !ctx.enforce {
        return Ok(());
    }
    let p = pool.as_str().split('/').next().unwrap_or("");
    if ctx.policy.ceph_pools.iter().any(|a| a == p) {
        Ok(())
    } else {
        Err(OpError::refused(format!(
            "Ceph pool {p} is not one the policy allows changes in (ceph_pools)"
        )))
    }
}

/// `--size` text: whole GiB as `NG` (what the API always passed), else MiB.
fn size_arg(b: u64) -> String {
    if b.is_multiple_of(1 << 30) {
        format!("{}G", b >> 30)
    } else {
        format!("{}M", b >> 20)
    }
}

fn spec(pool: &RbdPoolPath, image: &RbdName) -> String {
    format!("{}/{}", pool.as_str(), image.as_str())
}

fn snap_spec(pool: &RbdPoolPath, image: &RbdName, snap: &SnapLabel) -> String {
    format!("{}/{}@{}", pool.as_str(), image.as_str(), snap.as_str())
}

fn mark(ctx: &Ctx, s: &str) -> Result<(), OpError> {
    call(ctx, true, &["image-meta", "set", s, MARK_KEY, "1"]).map(|_| ())
}

fn require_managed(ctx: &Ctx, s: &str) -> Result<(), OpError> {
    if !ctx.enforce {
        return Ok(());
    }
    match call(ctx, true, &["image-meta", "get", s, MARK_KEY]) {
        Ok(v) if v.trim() == "1" => Ok(()),
        _ => Err(OpError::refused(format!(
            "{s} is not an image the helper made (no {MARK_KEY} mark); `horcrux-helperd adopt` marks older ones"
        ))),
    }
}

fn exists(ctx: &Ctx, s: &str) -> bool {
    call(ctx, true, &["info", "--format", "json", s]).is_ok()
}

fn require_new(ctx: &Ctx, s: &str) -> Result<(), OpError> {
    if exists(ctx, s) {
        return Err(OpError::refused(format!("{s} exists already")));
    }
    Ok(())
}

/// Kernel mappings of `pool/image` (devices `/dev/rbdN`) from sysfs.
fn mappings(ctx: &Ctx, pool: &RbdPoolPath, image: &RbdName) -> Vec<std::path::PathBuf> {
    let (p, ns) = match pool.as_str().split_once('/') {
        Some((p, n)) => (p, n),
        None => (pool.as_str(), ""),
    };
    let mut out = vec![];
    if let Ok(rd) = std::fs::read_dir(&ctx.store.sys_rbd) {
        for e in rd.flatten() {
            let rd = |f: &str| {
                std::fs::read_to_string(e.path().join(f))
                    .map(|s| s.trim().to_string())
                    .unwrap_or_default()
            };
            if rd("pool") == p && rd("name") == image.as_str() && rd("pool_ns") == ns {
                out.push(
                    ctx.store
                        .dev_dir
                        .join(format!("rbd{}", e.file_name().to_string_lossy())),
                );
            }
        }
    }
    out
}

fn require_idle(ctx: &Ctx, pool: &RbdPoolPath, image: &RbdName) -> Result<(), OpError> {
    if !ctx.enforce {
        return Ok(());
    }
    for d in mappings(ctx, pool, image) {
        if let Some(why) = own::device_in_use(ctx, &d) {
            return Err(OpError::refused(why));
        }
    }
    Ok(())
}

pub fn create(ctx: &Ctx, pool: &RbdPoolPath, image: &RbdName, size_bytes: u64) -> OpResult {
    pool_allowed(ctx, pool)?;
    let s = spec(pool, image);
    let size = size_arg(size_bytes);
    call(ctx, true, &["create", "--size", &size, &s])?;
    if ctx.enforce {
        if let Err(e) = mark(ctx, &s) {
            let _ = call(ctx, true, &["rm", &s]);
            return Err(e);
        }
    } else {
        // the switch is off: best effort, so a later switch-on finds the image marked
        let _ = mark(ctx, &s);
    }
    Ok(json!({"image": s}))
}

pub fn remove(ctx: &Ctx, pool: &RbdPoolPath, image: &RbdName) -> OpResult {
    pool_allowed(ctx, pool)?;
    let s = spec(pool, image);
    require_managed(ctx, &s)?;
    require_idle(ctx, pool, image)?;
    call(ctx, true, &["rm", &s])?;
    Ok(serde_json::Value::Null)
}

pub fn snap_create(ctx: &Ctx, pool: &RbdPoolPath, image: &RbdName, snap: &SnapLabel) -> OpResult {
    pool_allowed(ctx, pool)?;
    require_managed(ctx, &spec(pool, image))?;
    call(
        ctx,
        true,
        &["snap", "create", &snap_spec(pool, image, snap)],
    )?;
    Ok(serde_json::Value::Null)
}

pub fn snap_remove(ctx: &Ctx, pool: &RbdPoolPath, image: &RbdName, snap: &SnapLabel) -> OpResult {
    pool_allowed(ctx, pool)?;
    require_managed(ctx, &spec(pool, image))?;
    let s = snap_spec(pool, image, snap);
    // a protected snapshot cannot be removed; unprotecting one that is not protected is harmless
    let _ = call(ctx, true, &["snap", "unprotect", &s]);
    call(ctx, true, &["snap", "rm", &s])?;
    Ok(serde_json::Value::Null)
}

pub fn flatten(ctx: &Ctx, pool: &RbdPoolPath, image: &RbdName) -> OpResult {
    pool_allowed(ctx, pool)?;
    let s = spec(pool, image);
    require_managed(ctx, &s)?;
    call(ctx, true, &["flatten", &s])?;
    Ok(serde_json::Value::Null)
}

pub fn rename(ctx: &Ctx, pool: &RbdPoolPath, from: &RbdName, to: &RbdName) -> OpResult {
    pool_allowed(ctx, pool)?;
    let f = spec(pool, from);
    require_managed(ctx, &f)?;
    require_idle(ctx, pool, from)?;
    let t = spec(pool, to);
    if ctx.enforce {
        require_new(ctx, &t)?;
    }
    call(ctx, true, &["rename", &f, &t])?;
    Ok(serde_json::Value::Null)
}

pub fn snap_protect(ctx: &Ctx, pool: &RbdPoolPath, image: &RbdName, snap: &SnapLabel) -> OpResult {
    pool_allowed(ctx, pool)?;
    require_managed(ctx, &spec(pool, image))?;
    call(
        ctx,
        true,
        &["snap", "protect", &snap_spec(pool, image, snap)],
    )?;
    Ok(serde_json::Value::Null)
}

pub fn snap_rollback(ctx: &Ctx, pool: &RbdPoolPath, image: &RbdName, snap: &SnapLabel) -> OpResult {
    pool_allowed(ctx, pool)?;
    require_managed(ctx, &spec(pool, image))?;
    require_idle(ctx, pool, image)?;
    call(
        ctx,
        true,
        &["snap", "rollback", &snap_spec(pool, image, snap)],
    )?;
    Ok(serde_json::Value::Null)
}

pub fn clone(
    ctx: &Ctx,
    pool: &RbdPoolPath,
    image: &RbdName,
    snap: &SnapLabel,
    clone: &RbdName,
) -> OpResult {
    pool_allowed(ctx, pool)?;
    require_managed(ctx, &spec(pool, image))?;
    let dst = spec(pool, clone);
    if ctx.enforce {
        require_new(ctx, &dst)?;
    }
    call(ctx, true, &["clone", &snap_spec(pool, image, snap), &dst])?;
    if ctx.enforce {
        if let Err(e) = mark(ctx, &dst) {
            let _ = call(ctx, true, &["rm", &dst]);
            return Err(e);
        }
    } else {
        let _ = mark(ctx, &dst);
    }
    Ok(json!({"image": dst}))
}

/// `rbd export POOL/IMAGE@SNAP - | rbd import - POOL/TARGET`, the pipe made here, no shell.
pub fn copy(
    ctx: &Ctx,
    pool: &RbdPoolPath,
    image: &RbdName,
    snap: &SnapLabel,
    target: &RbdName,
) -> OpResult {
    use std::process::{Command, Stdio};
    pool_allowed(ctx, pool)?;
    require_managed(ctx, &spec(pool, image))?;
    let dst = spec(pool, target);
    require_new(ctx, &dst)?;
    let t = tool(ctx, true);
    let id = ident(ctx)?;
    let base = |extra: &[&str]| {
        let mut c = Command::new(&t[0]);
        c.args(&t[1..])
            .args(&id)
            .args(extra)
            .env_clear()
            .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
            .env("LC_ALL", "C");
        if !ctx.enforce {
            if let Ok(p) = std::env::var("PATH") {
                c.env("PATH", p);
            }
        }
        c
    };
    let mut exp = base(&["export", &snap_spec(pool, image, snap), "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| OpError::failed(format!("rbd export: {e}")))?;
    let pipe = exp
        .stdout
        .take()
        .ok_or_else(|| OpError::failed("rbd export: no pipe"))?;
    let imp = base(&["import", "-", &dst])
        .stdin(Stdio::from(pipe))
        .output()
        .map_err(|e| OpError::failed(format!("rbd import: {e}")))?;
    let out = exp
        .wait_with_output()
        .map_err(|e| OpError::failed(format!("rbd export: {e}")))?;
    if !out.status.success() || !imp.status.success() {
        let why = [&out.stderr, &imp.stderr]
            .iter()
            .map(|b| String::from_utf8_lossy(b).trim().to_string())
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join("; ");
        if imp.status.success() {
            let _ = call(ctx, true, &["rm", &dst]);
        }
        return Err(OpError::failed(format!("rbd copy: {why}")));
    }
    if ctx.enforce {
        if let Err(e) = mark(ctx, &dst) {
            let _ = call(ctx, true, &["rm", &dst]);
            return Err(e);
        }
    } else {
        let _ = mark(ctx, &dst);
    }
    Ok(json!({"image": dst}))
}

pub fn resize(ctx: &Ctx, pool: &RbdPoolPath, image: &RbdName, size_bytes: u64) -> OpResult {
    pool_allowed(ctx, pool)?;
    let s = spec(pool, image);
    require_managed(ctx, &s)?;
    if ctx.enforce {
        let info = call(ctx, true, &["info", "--format", "json", &s])?;
        let cur = serde_json::from_str::<serde_json::Value>(&info)
            .ok()
            .and_then(|v| v["size"].as_u64())
            .ok_or_else(|| OpError::failed("rbd info gave no size"))?;
        if size_bytes < cur {
            return Err(OpError::refused(
                "an image is only grown: shrinking cuts off the end of its data",
            ));
        }
    }
    let size = size_arg(size_bytes);
    call(ctx, true, &["resize", "--size", &size, &s])?;
    Ok(serde_json::Value::Null)
}

/// The disk import of a VM whose first disk is an RBD image: the image of this VM (marked by the helper) gets the size of the
/// import and the converted contents. Only a managed image in a listed pool; the source is a readable file below a policy root.
pub fn image_to_rbd(
    ctx: &Ctx,
    src: &AbsPath,
    src_format: SourceFormat,
    pool: &RbdPoolPath,
    image: &RbdName,
    size_bytes: u64,
) -> OpResult {
    pool_allowed(ctx, pool)?;
    let s = spec(pool, image);
    require_managed(ctx, &s)?;
    super::image::native_only(ctx, Some(src_format))?;
    let from = super::image::existing(ctx, src, crate::paths::Want::Ro)?;
    let size = size_arg(size_bytes);
    call(
        ctx,
        true,
        &["resize", "--allow-shrink", "--size", &size, &s],
    )?;
    // qemu-img names the cluster and identity in the target string
    let mut target = format!("rbd:{s}");
    let id = ident(ctx)?;
    for pair in id.chunks(2) {
        if let [flag, val] = pair {
            let key = match flag.as_str() {
                "--conf" => "conf",
                "--id" => "id",
                "--keyring" => "keyring",
                _ => continue,
            };
            // a separator in the value would start another option
            if val.contains([':', '=', '\\']) {
                return Err(OpError::refused(
                    "the Ceph identity names a path with a separator",
                ));
            }
            target.push_str(&format!(":{key}={val}"));
        }
    }
    run(
        &super::image::qemu_img(ctx),
        &[
            "convert",
            "-n",
            "-f",
            src_format.as_str(),
            "-O",
            "raw",
            &from.to_string_lossy(),
            &target,
        ],
    )?;
    Ok(serde_json::Value::Null)
}

pub fn map(ctx: &Ctx, pool: &RbdPoolPath, image: &RbdName) -> OpResult {
    pool_allowed(ctx, pool)?;
    let s = spec(pool, image);
    require_managed(ctx, &s)?;
    let out = call(ctx, true, &["map", &s])?;
    Ok(json!({"device": out.trim()}))
}

pub fn unmap(ctx: &Ctx, device: &RbdDevice) -> OpResult {
    if ctx.enforce {
        let n = device.as_str().trim_start_matches("/dev/rbd");
        let rd = |f: &str| {
            std::fs::read_to_string(ctx.store.sys_rbd.join(n).join(f))
                .map(|s| s.trim().to_string())
                .unwrap_or_default()
        };
        let (p, ns, img) = (rd("pool"), rd("pool_ns"), rd("name"));
        let path = if ns.is_empty() {
            p.clone()
        } else {
            format!("{p}/{ns}")
        };
        let (Ok(pp), Ok(im)) = (RbdPoolPath::new(&path), RbdName::new(&img)) else {
            return Err(OpError::refused(format!(
                "{} is not a mapped RBD device",
                device.as_str()
            )));
        };
        pool_allowed(ctx, &pp)?;
        require_managed(ctx, &spec(&pp, &im))?;
        if let Some(why) = own::device_in_use(ctx, &ctx.store.dev_dir.join(format!("rbd{n}"))) {
            return Err(OpError::refused(why));
        }
    }
    call(ctx, true, &["unmap", device.as_str()])?;
    Ok(serde_json::Value::Null)
}

pub fn query(ctx: &Ctx, q: &CephQuery) -> OpResult {
    let text = match q {
        CephQuery::Pools {} => call(ctx, false, &["osd", "pool", "ls"])?,
        CephQuery::Df {} => call(
            ctx,
            false,
            &["--connect-timeout", "5", "df", "--format", "json"],
        )?,
        CephQuery::Images { pool } => {
            pool_allowed(ctx, pool)?;
            call(ctx, true, &["ls", "-l", "--format", "json", pool.as_str()])?
        }
        CephQuery::SnapList { pool, image } => {
            pool_allowed(ctx, pool)?;
            call(
                ctx,
                true,
                &["snap", "ls", "--format", "json", &spec(pool, image)],
            )?
        }
        CephQuery::Children { pool, image } => {
            pool_allowed(ctx, pool)?;
            call(
                ctx,
                true,
                &["children", "--all", "--format", "json", &spec(pool, image)],
            )?
        }
        CephQuery::ImageInfo { pool, image } => {
            pool_allowed(ctx, pool)?;
            call(ctx, true, &["info", "--format", "json", &spec(pool, image)])?
        }
    };
    Ok(json!({"text": text}))
}

/// For an administrator (`horcrux-helperd adopt`): mark every unmarked image in the policy's pools as the helper's own.
pub fn adopt(ctx: &Ctx) -> Result<Vec<String>, OpError> {
    let mut done = vec![];
    for p in &ctx.policy.ceph_pools {
        let names = call(ctx, true, &["ls", "--", p])?;
        for n in names.lines().map(str::trim).filter(|n| !n.is_empty()) {
            let s = format!("{p}/{n}");
            if RbdName::new(n).is_err() {
                continue;
            }
            let marked = call(ctx, true, &["image-meta", "get", &s, MARK_KEY])
                .is_ok_and(|v| v.trim() == "1");
            if !marked {
                mark(ctx, &s)?;
                done.push(s);
            }
        }
    }
    Ok(done)
}
