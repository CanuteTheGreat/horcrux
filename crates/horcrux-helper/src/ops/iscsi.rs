//! Family 3, storage: iSCSI initiator (`iscsiadm`) and the local target's file-backed LUNs (`targetcli`).
//!
//! Who: a portal must be listed in the policy (`iscsi_portals`) and a target name in `iscsi_iqns`; both lists are empty by default.
//! What: one fixed command line per operation; names are typed (no option can be made of them). The CHAP secret never reaches a
//! command line: it is written into the root-owned node record. A session is not logged out while a running VM holds one of its
//! disks. Local LUNs are files created new below a target root and marked (`.horcrux-lun-*`); only a marked LUN is deleted.
use super::own::{run_raw, san_tool, Raw};
use super::{Ctx, OpError, OpResult};
use crate::proto::{IscsiChap, IscsiIqn, IscsiPortal};
use serde_json::json;
use std::path::{Path, PathBuf};

fn listed(list: &[String], v: &str) -> bool {
    list.iter()
        .any(|a| a == "*" || a == v || a.strip_suffix('*').is_some_and(|p| v.starts_with(p)))
}

/// `host`, `port` of a portal (`10.0.0.1`, `10.0.0.1:3261,1`, `[fe80::1]:3260`); the port defaults to 3260.
pub fn split_portal(p: &str) -> (String, String) {
    let p = p.split(',').next().unwrap_or(p);
    if let Some(r) = p.strip_prefix('[') {
        if let Some((h, rest)) = r.split_once(']') {
            return (
                h.to_string(),
                rest.strip_prefix(':').unwrap_or("3260").to_string(),
            );
        }
    }
    match p.rsplit_once(':') {
        Some((h, port)) if !h.contains(':') => (h.to_string(), port.to_string()),
        _ => (p.to_string(), "3260".to_string()),
    }
}

fn path_ok(ctx: &Ctx, iqn: &IscsiIqn, portal: &IscsiPortal) -> Result<(), OpError> {
    if !ctx.enforce {
        return Ok(());
    }
    portal_ok(ctx, portal)?;
    if !listed(&ctx.policy.iscsi_iqns, iqn.as_str()) {
        return Err(OpError::refused(format!(
            "{} is not a target the policy allows (iscsi_iqns)",
            iqn.as_str()
        )));
    }
    Ok(())
}

fn portal_ok(ctx: &Ctx, portal: &IscsiPortal) -> Result<(), OpError> {
    if !ctx.enforce {
        return Ok(());
    }
    let (h, port) = split_portal(portal.as_str());
    let l = &ctx.policy.iscsi_portals;
    if listed(l, &h) || listed(l, &format!("{h}:{port}")) {
        Ok(())
    } else {
        Err(OpError::refused(format!(
            "{} is not a portal the policy allows (iscsi_portals)",
            portal.as_str()
        )))
    }
}

fn adm(ctx: &Ctx, args: &[&str], secs: u32) -> Result<Raw, OpError> {
    run_raw(&san_tool(ctx, "iscsiadm"), args, secs)
}

/// A disk of this target that a running VM holds.
fn held_by_vm(ctx: &Ctx, iqn: &IscsiIqn) -> Option<String> {
    let dir = ctx.store.root.join("dev/disk/by-path");
    let held = horcrux_isolate::rw_paths_of_other_vms("");
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        if !e.file_name().to_string_lossy().contains(iqn.as_str()) {
            continue;
        }
        let real = super::own::canon(&e.path());
        if held
            .iter()
            .any(|h| super::own::canon(h) == real || h == &e.path())
        {
            return Some(format!("{} is open in a running VM", real.display()));
        }
    }
    None
}

pub fn discover(ctx: &Ctx, portal: &IscsiPortal, secs: u32) -> OpResult {
    portal_ok(ctx, portal)?;
    let r = adm(
        ctx,
        &[
            "-m",
            "discovery",
            "-t",
            "sendtargets",
            "-p",
            portal.as_str(),
        ],
        secs,
    )?;
    Ok(r.json())
}

fn node_dir(ctx: &Ctx, iqn: &IscsiIqn, portal: &IscsiPortal) -> Result<PathBuf, OpError> {
    let (h, port) = split_portal(portal.as_str());
    let base = ctx
        .store
        .root
        .join("var/lib/iscsi/nodes")
        .join(iqn.as_str());
    let want = format!("{h},{port},");
    for e in std::fs::read_dir(&base)
        .map_err(|e| OpError::failed(format!("{}: {e}", base.display())))?
        .flatten()
    {
        if e.file_name().to_string_lossy().starts_with(&want) {
            return Ok(e.path());
        }
    }
    Err(OpError::failed(format!(
        "no node record for {} at {}",
        iqn.as_str(),
        portal.as_str()
    )))
}

/// Put the CHAP password into the node record file (root-owned, 0600): `iscsiadm -v` would show it in the process list.
fn write_password(
    ctx: &Ctx,
    iqn: &IscsiIqn,
    portal: &IscsiPortal,
    secret: &str,
) -> Result<(), OpError> {
    use std::os::unix::fs::PermissionsExt;
    let f = node_dir(ctx, iqn, portal)?.join("default");
    let old = std::fs::read_to_string(&f)
        .map_err(|e| OpError::failed(format!("{}: {e}", f.display())))?;
    const K: &str = "node.session.auth.password";
    let mut out = String::new();
    let mut done = false;
    for l in old.lines() {
        if l.split('=').next().map(str::trim) == Some(K) {
            out.push_str(&format!("{K} = {secret}\n"));
            done = true;
        } else {
            out.push_str(l);
            out.push('\n');
        }
    }
    if !done {
        out.push_str(&format!("{K} = {secret}\n"));
    }
    let tmp = f.with_extension("new");
    std::fs::write(&tmp, out).map_err(|e| OpError::failed(format!("{}: {e}", tmp.display())))?;
    let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    std::fs::rename(&tmp, &f).map_err(|e| OpError::failed(format!("{}: {e}", f.display())))?;
    Ok(())
}

fn update(
    ctx: &Ctx,
    iqn: &IscsiIqn,
    portal: &IscsiPortal,
    k: &str,
    v: &str,
    secs: u32,
) -> Result<(), OpError> {
    let r = adm(
        ctx,
        &[
            "-m",
            "node",
            "-T",
            iqn.as_str(),
            "-p",
            portal.as_str(),
            "-o",
            "update",
            "-n",
            k,
            "-v",
            v,
        ],
        secs,
    )?;
    if r.ok {
        Ok(())
    } else {
        // never echo the value: it may be a secret
        Err(OpError::failed(format!(
            "{}: setting {k}: {}",
            portal.as_str(),
            r.stderr.trim()
        )))
    }
}

#[allow(clippy::too_many_arguments)]
pub fn ensure_path(
    ctx: &Ctx,
    iqn: &IscsiIqn,
    portal: &IscsiPortal,
    startup_automatic: bool,
    replacement_timeout_secs: u32,
    login_timeout_secs: u32,
    chap: &Option<IscsiChap>,
    secs: u32,
) -> OpResult {
    path_ok(ctx, iqn, portal)?;
    let (i, p) = (iqn.as_str(), portal.as_str());
    let base = ["-m", "node", "-T", i, "-p", p];
    if !adm(ctx, &base, secs)?.ok {
        let r = adm(ctx, &["-m", "node", "-T", i, "-p", p, "-o", "new"], secs)?;
        if !r.ok {
            return Err(OpError::failed(format!(
                "{p}: node record: {}",
                r.stderr.trim()
            )));
        }
    }
    update(
        ctx,
        iqn,
        portal,
        "node.startup",
        if startup_automatic {
            "automatic"
        } else {
            "manual"
        },
        secs,
    )?;
    update(
        ctx,
        iqn,
        portal,
        "node.session.timeo.replacement_timeout",
        &replacement_timeout_secs.to_string(),
        secs,
    )?;
    update(
        ctx,
        iqn,
        portal,
        "node.conn[0].timeo.login_timeout",
        &login_timeout_secs.to_string(),
        secs,
    )?;
    match chap {
        Some(c) => {
            update(
                ctx,
                iqn,
                portal,
                "node.session.auth.authmethod",
                "CHAP",
                secs,
            )?;
            update(
                ctx,
                iqn,
                portal,
                "node.session.auth.username",
                c.user.as_str(),
                secs,
            )?;
            write_password(ctx, iqn, portal, c.secret.as_str())?;
        }
        None => update(
            ctx,
            iqn,
            portal,
            "node.session.auth.authmethod",
            "None",
            secs,
        )?,
    }
    let r = adm(ctx, &["-m", "node", "-T", i, "-p", p, "--login"], secs)?;
    if r.ok || r.stderr.contains("already present") || r.stderr.contains("session exists") {
        Ok(json!(null))
    } else {
        Err(OpError::failed(format!("{p}: login: {}", r.stderr.trim())))
    }
}

pub fn set_chap(ctx: &Ctx, iqn: &IscsiIqn, portal: &IscsiPortal, chap: &IscsiChap) -> OpResult {
    path_ok(ctx, iqn, portal)?;
    update(ctx, iqn, portal, "node.session.auth.authmethod", "CHAP", 60)?;
    update(
        ctx,
        iqn,
        portal,
        "node.session.auth.username",
        chap.user.as_str(),
        60,
    )?;
    write_password(ctx, iqn, portal, chap.secret.as_str())?;
    Ok(json!(null))
}

pub fn login(ctx: &Ctx, iqn: &IscsiIqn, portal: &IscsiPortal, secs: u32) -> OpResult {
    path_ok(ctx, iqn, portal)?;
    Ok(adm(
        ctx,
        &[
            "-m",
            "node",
            "-T",
            iqn.as_str(),
            "-p",
            portal.as_str(),
            "--login",
        ],
        secs,
    )?
    .json())
}

pub fn logout(ctx: &Ctx, iqn: &IscsiIqn, portal: &IscsiPortal, secs: u32) -> OpResult {
    path_ok(ctx, iqn, portal)?;
    if ctx.enforce {
        if let Some(m) = held_by_vm(ctx, iqn) {
            return Err(OpError::refused(m));
        }
    }
    Ok(adm(
        ctx,
        &[
            "-m",
            "node",
            "-T",
            iqn.as_str(),
            "-p",
            portal.as_str(),
            "--logout",
        ],
        secs,
    )?
    .json())
}

pub fn remove_path(ctx: &Ctx, iqn: &IscsiIqn, portal: &IscsiPortal, secs: u32) -> OpResult {
    path_ok(ctx, iqn, portal)?;
    if ctx.enforce {
        if let Some(m) = held_by_vm(ctx, iqn) {
            return Err(OpError::refused(m));
        }
    }
    let (i, p) = (iqn.as_str(), portal.as_str());
    let _ = adm(ctx, &["-m", "node", "-T", i, "-p", p, "--logout"], secs)?;
    Ok(adm(ctx, &["-m", "node", "-T", i, "-p", p, "-o", "delete"], secs)?.json())
}

pub fn sessions(ctx: &Ctx, detail: bool, secs: u32) -> OpResult {
    let args: &[&str] = if detail {
        &["-m", "session", "-P", "3"]
    } else {
        &["-m", "session"]
    };
    Ok(adm(ctx, args, secs)?.json())
}

// ------------------------------------------------------------------ local target

pub(super) fn target_ok(ctx: &Ctx, iqn: &IscsiIqn) -> Result<(), OpError> {
    if ctx.enforce && !listed(&ctx.policy.iscsi_targets, iqn.as_str()) {
        return Err(OpError::refused(format!(
            "{} is not a local target the policy manages (iscsi_targets)",
            iqn.as_str()
        )));
    }
    Ok(())
}

pub(super) fn target_root(ctx: &Ctx) -> Result<PathBuf, OpError> {
    let r = ctx
        .policy
        .iscsi_target_roots
        .first()
        .ok_or_else(|| OpError::refused("no iscsi_target_roots in the policy"))?;
    Ok(ctx.store.root.join(r.strip_prefix("/").unwrap_or(r)))
}

pub(super) fn marker(root: &Path, iqn: &IscsiIqn, lun: u16) -> PathBuf {
    root.join(format!(".horcrux-lun-{}-{lun}", iqn.as_str()))
}

pub fn lun_create(ctx: &Ctx, iqn: &IscsiIqn, lun: u16, size: u64) -> OpResult {
    use std::os::unix::fs::MetadataExt;
    target_ok(ctx, iqn)?;
    let root = target_root(ctx)?;
    if ctx.enforce {
        let m = std::fs::symlink_metadata(&root)
            .map_err(|e| OpError::refused(format!("{}: {e}", root.display())))?;
        if !m.is_dir() || ctx.policy.untrusted.contains(&m.uid()) || m.mode() & 0o022 != 0 {
            return Err(OpError::refused(format!(
                "{} is not a directory closed to the API",
                root.display()
            )));
        }
    }
    let name = format!("disk{lun}");
    let file = root.join(format!("{name}.img"));
    if std::fs::symlink_metadata(&file).is_ok() {
        return Err(OpError::refused(format!(
            "{} exists already",
            file.display()
        )));
    }
    let f = file.to_string_lossy().to_string();
    let t = san_tool(ctx, "targetcli");
    let r = run_raw(
        &t,
        &["/backstores/fileio", "create", &name, &f, &size.to_string()],
        120,
    )?;
    if !r.ok {
        return Err(OpError::failed(format!(
            "Failed to create iSCSI backstore: {}",
            r.stderr.trim()
        )));
    }
    let _ = std::fs::write(marker(&root, iqn, lun), &name);
    let r = run_raw(
        &t,
        &[
            &format!("/iscsi/{}/tpg1/luns", iqn.as_str()),
            "create",
            &format!("/backstores/fileio/{name}"),
            &lun.to_string(),
        ],
        120,
    )?;
    if !r.ok {
        return Err(OpError::failed(format!(
            "Failed to create iSCSI LUN: {}",
            r.stderr.trim()
        )));
    }
    Ok(json!({"lun": lun}))
}

pub fn lun_delete(ctx: &Ctx, iqn: &IscsiIqn, lun: u16) -> OpResult {
    target_ok(ctx, iqn)?;
    let root = target_root(ctx)?;
    let mk = marker(&root, iqn, lun);
    if ctx.enforce && !mk.is_file() {
        return Err(OpError::refused(format!(
            "LUN {lun} of {} was not made by Horcrux (no mark)",
            iqn.as_str()
        )));
    }
    let r = run_raw(
        &san_tool(ctx, "targetcli"),
        &[
            &format!("/iscsi/{}/tpg1/luns/lun{lun}", iqn.as_str()),
            "delete",
        ],
        120,
    )?;
    if !r.ok {
        return Err(OpError::failed(format!(
            "Failed to delete iSCSI LUN: {}",
            r.stderr.trim()
        )));
    }
    let _ = std::fs::remove_file(mk);
    Ok(json!(null))
}
