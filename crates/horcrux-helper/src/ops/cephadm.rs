//! Family 3, storage: administering the Ceph cluster and the OSDs of this node (`ceph`, `ceph-volume`, the init scripts of the OSDs).
//!
//! * `ceph_admin_read`: one fixed verb (`status`, `osd tree`, ...), the cephx identity from the policy (as `ceph_query`). Always allowed.
//! * `ceph_admin`: one typed change. Off unless the policy says `ceph_admin = true`; pool changes also need the pool in `ceph_pools`.
//!   `osd purge` only takes an OSD that the cluster shows down and out; `pool delete` refuses a pool a kernel RBD mapping holds.
//! * `ceph_osd_local`: the daemon and the disk of an OSD on this node. A disk becomes an OSD only through the **disk guard** (listed in
//!   `ceph_osd_devices`, no holder, mount, swap, running VM, ZFS membership or signature). A purged OSD's disk is the one the OSD's own
//!   `block` link names (never one from the request): a Ceph-made volume, alone in its volume group, and only once the cluster no longer
//!   lists the OSD. Nothing runs through a shell.
use super::ceph::{ident, tool};
use super::own::{self, run_raw, san_tool};
use super::{san, Ctx, OpError, OpResult};
use crate::proto::{CephAct, CephRead, OsdCheck, OsdLocal};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// Written on OpenRC nodes: the OSD data directories are tmpfs that `ceph-volume lvm activate` fills, and without systemd nothing does that
/// after a reboot. OpenRC's `local` service runs it after the default runlevel started.
pub const OPENRC_OSD_BOOT_SCRIPT: &str = "#!/bin/sh\n\
# Written by Horcrux (Storage > Ceph): bring the OSDs of this node back after a boot.\n\
ceph-volume lvm activate --all --no-systemd >/dev/null 2>&1\n\
for d in /var/lib/ceph/osd/ceph-*; do\n\
  [ -d \"$d\" ] || continue\n\
  id=${d##*/ceph-}\n\
  [ -e /etc/init.d/ceph-osd.$id ] || ln -s ceph /etc/init.d/ceph-osd.$id\n\
  rc-service ceph-osd.$id status >/dev/null 2>&1 || rc-service ceph-osd.$id start\n\
done\n\
exit 0\n";

const BOOT_PATH: &str = "etc/local.d/50-horcrux-ceph-osd.start";

fn rp(ctx: &Ctx, p: &str) -> PathBuf {
    ctx.store.root.join(p.trim_start_matches('/'))
}

fn systemd(ctx: &Ctx) -> bool {
    rp(ctx, "run/systemd/system").exists()
}

fn osd_dir(ctx: &Ctx, osd: u16) -> PathBuf {
    rp(ctx, &format!("var/lib/ceph/osd/ceph-{osd}"))
}

fn admin_gate(ctx: &Ctx) -> Result<(), OpError> {
    if ctx.enforce && !ctx.policy.ceph_admin {
        return Err(OpError::refused(
            "Ceph administration is off in the policy (ceph_admin)",
        ));
    }
    Ok(())
}

fn pool_gate(ctx: &Ctx, pool: &str) -> Result<(), OpError> {
    if ctx.enforce && !ctx.policy.ceph_pools.iter().any(|p| p == pool) {
        return Err(OpError::refused(format!(
            "Ceph pool {pool} is not one the policy allows changes in (ceph_pools)"
        )));
    }
    Ok(())
}

/// The text a failed tool left, as the old runner reported it: `PROGRAM ARGS: stderr`.
fn failure(prog: &str, args: &[&str], r: &own::Raw) -> OpError {
    let err = if r.stderr.trim().is_empty() {
        &r.stdout
    } else {
        &r.stderr
    };
    OpError::failed(format!(
        "{prog} {}: {}",
        args.join(" "),
        err.trim().chars().take(600).collect::<String>()
    ))
}

/// `ceph ARGS` with the policy's identity.
fn ceph(ctx: &Ctx, args: &[&str], secs: u32) -> Result<String, OpError> {
    ceph_limit(ctx, args, secs, false)
}

/// `big`: keep up to 1 MiB of the answer (a dump that the caller shrinks before it replies).
fn ceph_limit(ctx: &Ctx, args: &[&str], secs: u32, big: bool) -> Result<String, OpError> {
    let id = ident(ctx)?;
    let mut all: Vec<&str> = id.iter().map(String::as_str).collect();
    all.extend_from_slice(args);
    let t = tool(ctx, false);
    let r = if big {
        own::run_raw_big(&t, &all, secs)?
    } else {
        run_raw(&t, &all, secs)?
    };
    if r.ok {
        Ok(r.stdout)
    } else {
        Err(failure("ceph", args, &r))
    }
}

fn plain(ctx: &Ctx, prog: &str, args: &[&str], secs: u32) -> Result<String, OpError> {
    let r = run_raw(&san_tool(ctx, prog), args, secs)?;
    if r.ok {
        Ok(r.stdout)
    } else {
        Err(failure(prog, args, &r))
    }
}

/// Keep only the named keys of each object of `v[key]`.
fn project(v: &mut Value, list: &str, keep: &[&str]) {
    if let Some(a) = v[list].as_array_mut() {
        for o in a {
            if let Some(m) = o.as_object_mut() {
                m.retain(|k, _| keep.contains(&k.as_str()));
            }
        }
    }
}

pub fn read(ctx: &Ctx, verb: CephRead) -> OpResult {
    let mut a: Vec<&str> = verb.words().to_vec();
    a.extend(["--connect-timeout", "8", "-f", "json"]);
    let mut text = ceph_limit(ctx, &a, 30, true)?;
    // a big cluster's answer must still fit one reply: keep what the console reads
    match verb {
        CephRead::OsdTree => {
            if let Ok(mut v) = serde_json::from_str::<Value>(&text) {
                project(
                    &mut v,
                    "nodes",
                    &[
                        "id",
                        "name",
                        "type",
                        "type_id",
                        "children",
                        "status",
                        "reweight",
                        "crush_weight",
                        "device_class",
                    ],
                );
                v.as_object_mut().map(|m| m.remove("stray"));
                text = v.to_string();
            }
        }
        CephRead::PoolLsDetail => {
            if let Ok(mut v) = serde_json::from_str::<Value>(&text) {
                if let Some(a) = v.as_array_mut() {
                    for o in a {
                        if let Some(m) = o.as_object_mut() {
                            m.retain(|k, _| {
                                [
                                    "pool",
                                    "pool_name",
                                    "size",
                                    "min_size",
                                    "pg_num",
                                    "crush_rule",
                                    "application_metadata",
                                ]
                                .contains(&k.as_str())
                            });
                        }
                    }
                }
                text = v.to_string();
            }
        }
        CephRead::OsdDump => {
            if let Ok(mut v) = serde_json::from_str::<Value>(&text) {
                project(&mut v, "osds", &["osd", "up", "in"]);
                if let Some(m) = v.as_object_mut() {
                    m.retain(|k, _| {
                        matches!(
                            k.as_str(),
                            "epoch"
                                | "fsid"
                                | "flags"
                                | "flags_set"
                                | "require_osd_release"
                                | "require_min_compat_client"
                                | "osds"
                                | "max_osd"
                        )
                    });
                }
                text = v.to_string();
            }
        }
        _ => {}
    }
    if text.len() > own::MAX_OUT {
        return Err(OpError::failed(
            "the cluster's answer is too large for one reply",
        ));
    }
    Ok(json!({"text": text}))
}

/// The OSDs of `ceph osd dump`: id, up, in.
fn dump_osds(ctx: &Ctx) -> Result<Vec<(u64, bool, bool)>, OpError> {
    let t = ceph_limit(
        ctx,
        &["osd", "dump", "--connect-timeout", "8", "-f", "json"],
        30,
        true,
    )?;
    let v: Value = serde_json::from_str(&t)
        .map_err(|e| OpError::failed(format!("ceph osd dump: unreadable JSON: {e}")))?;
    Ok(v["osds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|o| {
            Some((
                o["osd"].as_u64()?,
                o["up"].as_u64().unwrap_or(0) == 1,
                o["in"].as_u64().unwrap_or(0) == 1,
            ))
        })
        .collect())
}

/// An OSD may only be purged once the cluster shows it down and out (`osd purge` also destroys its cephx key and CRUSH entry).
fn require_down_and_out(ctx: &Ctx, osd: u16) -> Result<(), OpError> {
    for round in 0..10 {
        let osds = dump_osds(ctx)?;
        let Some(&(_, up, is_in)) = osds.iter().find(|o| o.0 == u64::from(osd)) else {
            return Err(OpError::refused(format!(
                "osd.{osd} is not in this cluster"
            )));
        };
        if is_in {
            return Err(OpError::refused(format!(
                "osd.{osd} is still in: mark it out and let its data move first"
            )));
        }
        if !up {
            return Ok(());
        }
        if round == 9 {
            break;
        }
        // a stopped daemon is marked down by the monitors within moments
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
    Err(OpError::refused(format!(
        "osd.{osd} is still up: stop its daemon first"
    )))
}

fn pool_mapped(ctx: &Ctx, pool: &str) -> bool {
    std::fs::read_dir(&ctx.store.sys_rbd).is_ok_and(|rd| {
        rd.flatten()
            .any(|e| std::fs::read_to_string(e.path().join("pool")).is_ok_and(|p| p.trim() == pool))
    })
}

pub fn act(ctx: &Ctx, act: &CephAct) -> OpResult {
    admin_gate(ctx)?;
    let ct = ["--connect-timeout", "8"];
    let with =
        |a: &[&str]| -> Vec<String> { a.iter().chain(ct.iter()).map(|s| s.to_string()).collect() };
    let go = |ctx: &Ctx, a: &[&str], secs: u32| -> Result<String, OpError> {
        let v = with(a);
        let r: Vec<&str> = v.iter().map(String::as_str).collect();
        ceph(ctx, &r, secs)
    };
    match act {
        CephAct::Flag { flag, set } => {
            let out = go(
                ctx,
                &["osd", if *set { "set" } else { "unset" }, flag.as_str()],
                180,
            )?;
            Ok(json!({"out": out}))
        }
        CephAct::OsdMark { osd, mark } => {
            let out = go(ctx, &["osd", mark.as_str(), &osd.to_string()], 180)?;
            Ok(json!({"out": out}))
        }
        CephAct::OsdCheck { osd, check } => {
            let c = match check {
                OsdCheck::OkToStop => "ok-to-stop",
                OsdCheck::SafeToDestroy => "safe-to-destroy",
            };
            let out = go(ctx, &["osd", c, &osd.to_string()], 180)?;
            Ok(json!({"out": out}))
        }
        CephAct::OsdPurge { osd } => {
            if ctx.enforce {
                require_down_and_out(ctx, *osd)?;
            }
            let out = go(
                ctx,
                &["osd", "purge", &osd.to_string(), "--yes-i-really-mean-it"],
                180,
            )?;
            Ok(json!({"out": out}))
        }
        CephAct::Tune { key, value } => {
            let out = go(
                ctx,
                &["config", "set", "osd", key.as_str(), value.as_str()],
                180,
            )?;
            Ok(json!({"out": out}))
        }
        CephAct::PoolCreate {
            pool,
            pg_num,
            size,
            min_size,
            crush_rule,
            application,
        } => {
            pool_gate(ctx, pool.as_str())?;
            if ctx.enforce {
                let list = ceph(ctx, &["osd", "pool", "ls", "--connect-timeout", "8"], 30)?;
                if list.lines().any(|l| l.trim() == pool.as_str()) {
                    return Err(OpError::refused(format!(
                        "pool {} exists already",
                        pool.as_str()
                    )));
                }
            }
            let p = pool.as_str();
            // a mon that is busy electing or peering a fresh cluster answers a pool create after a minute or more
            go(ctx, &["osd", "pool", "create", p, &pg_num.to_string()], 180)?;
            go(
                ctx,
                &["osd", "pool", "set", p, "size", &size.to_string()],
                180,
            )?;
            if let Some(r) = crush_rule {
                go(
                    ctx,
                    &["osd", "pool", "set", p, "crush_rule", r.as_str()],
                    180,
                )?;
            }
            if let Some(m) = min_size {
                go(
                    ctx,
                    &["osd", "pool", "set", p, "min_size", &m.to_string()],
                    180,
                )?;
            }
            if let Some(a) = application {
                go(
                    ctx,
                    &["osd", "pool", "application", "enable", p, a.as_str()],
                    180,
                )?;
            }
            Ok(json!({"created": p}))
        }
        CephAct::PoolDelete { pool } => {
            let p = pool.as_str();
            pool_gate(ctx, p)?;
            if ctx.enforce && pool_mapped(ctx, p) {
                return Err(OpError::refused(format!(
                    "pool {p} has an image mapped on this node"
                )));
            }
            go(
                ctx,
                &[
                    "osd",
                    "pool",
                    "delete",
                    p,
                    p,
                    "--yes-i-really-really-mean-it",
                ],
                180,
            )?;
            Ok(json!({"deleted": p}))
        }
        CephAct::CrushRule {
            name,
            root,
            failure_domain,
            device_class,
        } => {
            let mut a = vec![
                "osd",
                "crush",
                "rule",
                "create-replicated",
                name.as_str(),
                root.as_str(),
                failure_domain.as_str(),
            ];
            if let Some(c) = device_class {
                a.push(c.as_str());
            }
            let out = go(ctx, &a, 180)?;
            Ok(json!({"out": out}))
        }
    }
}

// ------------------------------------------------------------------------------ the OSDs of this node

pub fn local(ctx: &Ctx, act: &OsdLocal) -> OpResult {
    if let OsdLocal::Present { osd } = act {
        return Ok(json!({"present": osd_dir(ctx, *osd).is_dir()}));
    }
    admin_gate(ctx)?;
    match act {
        OsdLocal::Present { .. } => unreachable!("answered above"),
        OsdLocal::Stop { osd } => {
            if !osd_dir(ctx, *osd).is_dir() {
                return Err(OpError::refused(format!(
                    "osd.{osd} has no data directory on this node"
                )));
            }
            if systemd(ctx) {
                plain(
                    ctx,
                    "systemctl",
                    &["stop", &format!("ceph-osd@{osd}.service")],
                    120,
                )?;
            } else {
                plain(
                    ctx,
                    "rc-service",
                    &[&format!("ceph-osd.{osd}"), "stop"],
                    120,
                )?;
            }
            Ok(json!({"stopped": osd}))
        }
        OsdLocal::StartAllOpenrc {} => start_all_openrc(ctx),
        OsdLocal::Create { device } => {
            let dev = if ctx.enforce {
                san::disk_guard_in(
                    ctx,
                    device,
                    &ctx.policy.ceph_osd_devices,
                    "ceph_osd_devices",
                )?
                .to_string_lossy()
                .to_string()
            } else {
                device.as_str().to_string()
            };
            // ceph-volume's systemd hooks crash on OpenRC nodes (NameError: systemctl): there it only prepares the OSD
            let sd = systemd(ctx);
            let mut a = vec!["lvm", "create", "--data", dev.as_str()];
            if !sd {
                a.push("--no-systemd");
            }
            plain(ctx, "ceph-volume", &a, 600)?;
            if !sd {
                start_all_openrc(ctx)?;
            }
            Ok(json!({"created": dev}))
        }
        OsdLocal::Remove { osd } => remove(ctx, *osd),
    }
}

fn start_all_openrc(ctx: &Ctx) -> OpResult {
    use std::os::unix::fs::PermissionsExt;
    if systemd(ctx) {
        return Err(OpError::refused("this node runs systemd"));
    }
    let boot = rp(ctx, BOOT_PATH);
    let w = |e: std::io::Error| OpError::failed(format!("{}: {e}", boot.display()));
    if let Some(d) = boot.parent() {
        std::fs::create_dir_all(d).map_err(w)?;
    }
    std::fs::write(&boot, OPENRC_OSD_BOOT_SCRIPT).map_err(w)?;
    std::fs::set_permissions(&boot, std::fs::Permissions::from_mode(0o755)).map_err(w)?;
    let mut ids: Vec<u16> = std::fs::read_dir(rp(ctx, "var/lib/ceph/osd"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| {
            e.file_name()
                .to_string_lossy()
                .strip_prefix("ceph-")?
                .parse()
                .ok()
        })
        .collect();
    ids.sort_unstable();
    for id in ids {
        let svc = format!("ceph-osd.{id}");
        let link = rp(ctx, &format!("etc/init.d/{svc}"));
        if !link.exists() && std::fs::symlink_metadata(&link).is_err() {
            std::os::unix::fs::symlink("ceph", &link)
                .map_err(|e| OpError::failed(format!("{}: {e}", link.display())))?;
        }
        let _ = run_raw(&san_tool(ctx, "rc-update"), &["add", &svc, "default"], 60);
        if plain(ctx, "rc-service", &[&svc, "start"], 120).is_err() {
            plain(ctx, "rc-service", &[&svc, "status"], 60)?;
        }
    }
    Ok(json!({"started": true}))
}

/// `/dev/ceph-VG/osd-block-LV`: where ceph-volume puts the volume of an OSD. Returns (vg, lv).
fn ceph_volume_path(p: &str) -> Option<(&str, &str)> {
    let rest = p.strip_prefix("/dev/")?;
    let (vg, lv) = rest.split_once('/')?;
    let plain = |s: &str| {
        !s.is_empty()
            && s.len() <= 128
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    (vg.starts_with("ceph-") && lv.starts_with("osd-block-") && plain(vg) && plain(lv))
        .then_some((vg, lv))
}

fn mounted(ctx: &Ctx, dir: &Path) -> bool {
    std::fs::read_to_string(&ctx.store.proc_mounts).is_ok_and(|t| {
        t.lines()
            .any(|l| l.split_whitespace().nth(1) == Some(&dir.to_string_lossy()))
    })
}

fn remove(ctx: &Ctx, osd: u16) -> OpResult {
    let dir = osd_dir(ctx, osd);
    if !dir.is_dir() {
        return Err(OpError::refused(format!(
            "osd.{osd} has no data directory on this node"
        )));
    }
    // the cluster must have let go of the OSD (purge ran): a wiped disk of an OSD that is still a member is lost data
    if dump_osds(ctx)?.iter().any(|o| o.0 == u64::from(osd)) {
        return Err(OpError::refused(format!(
            "osd.{osd} is still in the cluster: purge it first"
        )));
    }
    // the volume comes from the OSD's own link, never from the request
    let target = std::fs::read_link(dir.join("block")).ok();
    let target = target.map(|t| t.to_string_lossy().to_string());
    let sd = systemd(ctx);
    let lvpath = match (&target, sd) {
        (Some(t), _) => {
            if ceph_volume_path(t).is_none() {
                return Err(OpError::refused(format!(
                    "{t} is not a volume ceph-volume made (/dev/ceph-*/osd-block-*)"
                )));
            }
            Some(t.clone())
        }
        (None, true) => None,
        (None, false) => {
            return Err(OpError::refused(format!(
                "osd.{osd}: its block device link is missing, the disk cannot be found"
            )))
        }
    };
    let n = osd.to_string();
    if sd {
        plain(
            ctx,
            "ceph-volume",
            &["lvm", "zap", "--osd-id", &n, "--destroy"],
            300,
        )?;
        // zap wipes the disk but leaves the OSD's tmpfs directory mounted and its units enabled: the node would still list the OSD
        // (and activate a volume that no longer exists at the next boot)
        let _ = run_raw(&san_tool(ctx, "umount"), &[&dir.to_string_lossy()], 60);
        drop_dir(ctx, &dir)?;
        let _ = run_raw(
            &san_tool(ctx, "systemctl"),
            &["disable", &format!("ceph-osd@{osd}.service")],
            60,
        );
        let pat = format!("ceph-volume@lvm-{osd}-*");
        if let Ok(r) = run_raw(
            &san_tool(ctx, "systemctl"),
            &["list-unit-files", &pat, "--no-legend"],
            60,
        ) {
            let prefix = format!("ceph-volume@lvm-{osd}-");
            for u in r
                .stdout
                .lines()
                .filter_map(|l| l.split_whitespace().next())
                .filter(|u| {
                    u.starts_with(&prefix)
                        && u.chars().all(|c| {
                            c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '@')
                        })
                })
            {
                let _ = run_raw(&san_tool(ctx, "systemctl"), &["disable", u], 60);
            }
        }
        let _ = run_raw(
            &san_tool(ctx, "systemctl"),
            &["reset-failed", &format!("ceph-osd@{osd}.service")],
            60,
        );
    } else {
        // `ceph-volume lvm zap` crashes on OpenRC nodes (NameError: systemctl): take the LVM volume apart and wipe the disk here
        let lv = lvpath.expect("checked above");
        let (vg, lvname) = ceph_volume_path(&lv).expect("checked above");
        let seen = plain(ctx, "lvs", &["--noheadings", "-o", "vg_name", &lv], 60)?;
        if seen.trim() != vg {
            return Err(OpError::refused(format!(
                "{lv} is not in volume group {vg}"
            )));
        }
        let all = plain(ctx, "lvs", &["--noheadings", "-o", "lv_name", vg], 60)?;
        let names: Vec<&str> = all.split_whitespace().collect();
        if names != [lvname] {
            return Err(OpError::refused(format!(
                "volume group {vg} holds more than this OSD's volume: not taking it apart"
            )));
        }
        let pvs = plain(
            ctx,
            "pvs",
            &[
                "--noheadings",
                "-o",
                "pv_name",
                "-S",
                &format!("vg_name={vg}"),
            ],
            60,
        )?;
        let pv = pvs.split_whitespace().next().unwrap_or("").to_string();
        if !pv.starts_with("/dev/") || pv.contains("..") {
            return Err(OpError::refused(format!(
                "volume group {vg} has no physical volume under /dev"
            )));
        }
        let _ = run_raw(&san_tool(ctx, "umount"), &[&dir.to_string_lossy()], 60);
        plain(ctx, "lvremove", &["-f", &lv], 300)?;
        plain(ctx, "vgremove", &["-f", vg], 300)?;
        plain(ctx, "pvremove", &["-f", &pv], 300)?;
        plain(ctx, "wipefs", &["-a", &pv], 300)?;
        drop_dir(ctx, &dir)?;
        let _ = std::fs::remove_file(rp(ctx, &format!("etc/init.d/ceph-osd.{osd}")));
        let _ = run_raw(
            &san_tool(ctx, "rc-update"),
            &["del", &format!("ceph-osd.{osd}"), "default"],
            60,
        );
    }
    Ok(json!({"removed": osd}))
}

fn drop_dir(ctx: &Ctx, dir: &Path) -> Result<(), OpError> {
    if mounted(ctx, dir) {
        return Err(OpError::failed(format!(
            "{} is still mounted",
            dir.display()
        )));
    }
    std::fs::remove_dir_all(dir).map_err(|e| OpError::failed(format!("{}: {e}", dir.display())))?;
    if dir.exists() {
        return Err(OpError::failed(format!("{} is still there", dir.display())));
    }
    Ok(())
}
