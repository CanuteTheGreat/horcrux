//! Family 3, storage: network file systems (NFS, CIFS, GlusterFS) mounted for storage pools.
//!
//! Where: a mount goes on a new directory the helper makes below a policy `mount_root` (`/var/lib/horcrux/mnt`); every directory
//! from the root down is closed to the API (not a link, not owned by the API, not writable by others). From whom: the server must
//! be listed in the policy (`mount_servers`; empty = no mount). How: fixed command layouts with `nosuid,nodev`, the source after
//! `--`, a CIFS password in the environment (never in the argument list), no free-form option. Unmounting is only for a mount the
//! helper's roots hold, of a network type, that no running VM has a disk in; never `-f` or `-l`.
use super::own::{run, run_env};
use super::{Ctx, OpError, OpResult};
use crate::proto::{AbsPath, GlusterWhat, MountHost, MountSpec};
use serde_json::json;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

fn tool(v: &[String], name: &str) -> Vec<String> {
    if v.is_empty() {
        vec![name.to_string()]
    } else {
        v.to_vec()
    }
}

fn server_ok(ctx: &Ctx, h: &MountHost) -> Result<(), OpError> {
    if !ctx.enforce {
        return Ok(());
    }
    let s = &ctx.policy.mount_servers;
    if s.iter()
        .any(|a| a == "*" || a.eq_ignore_ascii_case(h.as_str()))
    {
        Ok(())
    } else {
        Err(OpError::refused(format!(
            "{} is not a server the policy allows mounts from (mount_servers)",
            h.as_str()
        )))
    }
}

/// The mount root `target` is strictly below, with the path checked: plain, no links, every directory closed to the API.
fn under_root(ctx: &Ctx, target: &AbsPath) -> Result<PathBuf, OpError> {
    let t = Path::new(target.as_str());
    crate::paths::plain(t).map_err(OpError::refused)?;
    if !ctx.enforce {
        return Ok(t.to_path_buf());
    }
    let root = ctx
        .policy
        .mount_roots
        .iter()
        .find(|r| t != r.as_path() && t.starts_with(r))
        .ok_or_else(|| {
            OpError::refused(format!("{} is not below a mount root", target.as_str()))
        })?;
    let mut cur = root.clone();
    for c in t.strip_prefix(root).unwrap_or(t).components() {
        match std::fs::symlink_metadata(&cur) {
            Ok(m) => {
                if !m.is_dir() || ctx.policy.untrusted.contains(&m.uid()) || m.mode() & 0o022 != 0 {
                    return Err(OpError::refused(format!(
                        "{} is not a directory closed to the API",
                        cur.display()
                    )));
                }
            }
            Err(_) => break,
        }
        cur.push(c);
    }
    Ok(t.to_path_buf())
}

pub(super) fn mounted_at(ctx: &Ctx, dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(&ctx.store.proc_mounts).ok()?;
    let want = dir.to_str()?;
    text.lines().find_map(|l| {
        let mut f = l.split(' ');
        let (_src, mp, ty) = (f.next()?, f.next()?, f.next()?);
        (unescape(mp) == want).then(|| ty.to_string())
    })
}

/// What `/proc/self/mountinfo` says about the mount at `dir`: (file system type, source, st_dev as `major:minor`). The last entry
/// wins (the one on top).
pub(super) fn mountinfo_at(ctx: &Ctx, dir: &Path) -> Option<(String, String, String)> {
    let text = std::fs::read_to_string(&ctx.store.proc_mountinfo).ok()?;
    let want = dir.to_str()?;
    text.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split(' ').collect();
            let sep = f.iter().position(|w| *w == "-")?;
            (f.len() > sep + 2 && f.len() > 5 && unescape(f[4]) == want).then(|| {
                (
                    f[sep + 1].to_string(),
                    f[sep + 2].to_string(),
                    f[2].to_string(),
                )
            })
        })
        .next_back()
}

fn unescape(s: &str) -> String {
    s.replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

pub fn mount(ctx: &Ctx, spec: &MountSpec, target: &AbsPath) -> OpResult {
    let t = under_root(ctx, target)?;
    let (ty, source, mut opts, secret): (&str, String, Vec<String>, Option<&str>) = match spec {
        MountSpec::Nfs {
            server,
            export,
            version,
        } => {
            server_ok(ctx, server)?;
            let mut o = vec![];
            if let Some(v) = version {
                o.push(format!("vers={}", v.as_str()));
            }
            (
                "nfs",
                format!("{}:{}", server.as_str(), export.as_str()),
                o,
                None,
            )
        }
        MountSpec::Cifs {
            server,
            share,
            username,
            password,
            domain,
            version,
            read_only,
        } => {
            server_ok(ctx, server)?;
            let mut o = vec![format!("vers={}", version.as_str())];
            if *read_only {
                o.push("ro".into());
            }
            if let Some(u) = username {
                o.push(format!("username={}", u.as_str()));
            }
            if let Some(d) = domain {
                o.push(format!("domain={}", d.as_str()));
            }
            (
                "cifs",
                format!(
                    "//{}/{}",
                    server.as_str(),
                    share.as_str().trim_start_matches('/')
                ),
                o,
                password.as_ref().map(|p| p.as_str()),
            )
        }
        MountSpec::Glusterfs {
            server,
            volume,
            rdma,
            backup_servers,
        } => {
            server_ok(ctx, server)?;
            for b in backup_servers {
                server_ok(ctx, b)?;
            }
            let mut o = vec![
                format!("transport={}", if *rdma { "rdma" } else { "tcp" }),
                "log-level=WARNING".to_string(),
            ];
            if !backup_servers.is_empty() {
                let v: Vec<&str> = backup_servers.iter().map(|b| b.as_str()).collect();
                o.push(format!("backup-volfile-servers={}", v.join(":")));
            }
            (
                "glusterfs",
                format!(
                    "{}:/{}",
                    server.as_str(),
                    volume.as_str().trim_start_matches('/')
                ),
                o,
                None,
            )
        }
    };
    opts.insert(0, "nodev".into());
    opts.insert(0, "nosuid".into());
    // the directory: new, or an empty one that is not a mount point
    if ctx.enforce && mounted_at(ctx, &t).is_some() {
        return Err(OpError::refused(format!(
            "{} is a mount point already",
            t.display()
        )));
    }
    match std::fs::symlink_metadata(&t) {
        Ok(_) if !ctx.enforce => {}
        Ok(m) => {
            let empty = m.is_dir()
                && std::fs::read_dir(&t)
                    .map(|mut d| d.next().is_none())
                    .unwrap_or(false);
            if !empty {
                return Err(OpError::refused(format!(
                    "{} is not an empty directory",
                    t.display()
                )));
            }
        }
        Err(_) => {
            std::fs::create_dir_all(&t)
                .map_err(|e| OpError::failed(format!("{}: {e}", t.display())))?;
        }
    }
    let o = opts.join(",");
    let tgt = t.to_string_lossy().to_string();
    let env: Vec<(&str, &str)> = secret.map(|s| ("PASSWD", s)).into_iter().collect();
    let r = run_env(
        &tool(&ctx.store.mount_tool, "mount"),
        &["-t", ty, "-o", &o, "--", &source, &tgt],
        &env,
    );
    if let Err(e) = r {
        let _ = std::fs::remove_dir(&t);
        return Err(e);
    }
    Ok(json!({"mounted": tgt}))
}

pub fn umount(ctx: &Ctx, target: &AbsPath) -> OpResult {
    let t = under_root(ctx, target)?;
    if !ctx.enforce {
        // a root API in its own process: the switch is off, today's behaviour (no check of what is mounted there)
        run(
            &tool(&ctx.store.umount_tool, "umount"),
            &["--", &t.to_string_lossy()],
        )?;
        let _ = std::fs::remove_dir(&t);
        return Ok(json!({"unmounted": t.to_string_lossy()}));
    }
    match mounted_at(ctx, &t) {
        Some(ty) if matches!(ty.as_str(), "nfs" | "nfs4" | "cifs" | "fuse.glusterfs") => {}
        Some(ty) => {
            return Err(OpError::refused(format!(
                "{} is a {ty} mount, not a network mount of the helper",
                t.display()
            )))
        }
        None => return Err(OpError::refused(format!("{} is not mounted", t.display()))),
    }
    if ctx.enforce
        && horcrux_isolate::rw_paths_of_other_vms("")
            .iter()
            .any(|h| h.starts_with(&t))
    {
        return Err(OpError::refused(format!(
            "a running VM has a disk below {}",
            t.display()
        )));
    }
    run(
        &tool(&ctx.store.umount_tool, "umount"),
        &["--", &t.to_string_lossy()],
    )?;
    let _ = std::fs::remove_dir(&t);
    Ok(json!({"unmounted": t.to_string_lossy()}))
}

pub fn show_mount(ctx: &Ctx, server: &MountHost) -> OpResult {
    server_ok(ctx, server)?;
    let out = run(
        &tool(&ctx.store.showmount_tool, "showmount"),
        &["-e", "--", server.as_str()],
    )?;
    Ok(json!({"text": out}))
}

pub fn gluster_query(ctx: &Ctx, server: &MountHost, what: &GlusterWhat) -> OpResult {
    server_ok(ctx, server)?;
    let t = tool(&ctx.store.gluster_tool, "gluster");
    let out = match what {
        GlusterWhat::List {} => run(&t, &["--remote-host", server.as_str(), "volume", "list"])?,
        GlusterWhat::Info { volume } => run(
            &t,
            &[
                "--remote-host",
                server.as_str(),
                "volume",
                "info",
                volume.as_str(),
            ],
        )?,
    };
    Ok(json!({"text": out}))
}
