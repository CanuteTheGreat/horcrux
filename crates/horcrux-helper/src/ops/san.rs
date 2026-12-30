//! Family 3, storage: NVMe-oF, multipath, and shared LVM on a SAN LUN (lvmlockd + sanlock).
//!
//! Each operation is one fixed command line over typed names. What reaches a device is gated:
//! * `vgcreate --shared` writes a disk, so it passes the **disk guard** first: the device is listed in `san_devices` (by the path
//!   given and by the path it resolves to), is a block device, is neither mounted (itself or any partition: that covers the boot
//!   and root disk), nor swap, nor has a holder (device-mapper, md, loop), nor is a member of a ZFS pool, nor is held by a running
//!   VM, and `blkid -p` finds no signature on it. The check is not "ask the caller": every fact is read from the kernel and the tools.
//! * volume group verbs only in the `san_vgs` of the policy; scrubbing an LV (`blkdiscard`) is refused while the LV is open or a
//!   running VM holds it.
//! * NVMe hosts and subsystem names come from the policy; multipathd is told about WWIDs only when `san_multipath` is on.
use super::own::{self, canon, run_raw, san_tool, Raw};
use super::{Ctx, OpError, OpResult};
use crate::policy::glob_match;
use crate::proto::{
    AbsPath, BlockName, LvmName, MountHost, MpWhat, NvmeCtrl, NvmeNqn, NvmeTr, SanConf, Wwid,
};
use serde_json::json;
use std::path::{Path, PathBuf};

fn listed(list: &[String], v: &str) -> bool {
    list.iter()
        .any(|a| a == "*" || a == v || a.strip_suffix('*').is_some_and(|p| v.starts_with(p)))
}

// ------------------------------------------------------------------------------- NVMe

pub fn nvme_load_transport(ctx: &Ctx, tr: NvmeTr) -> OpResult {
    let m = tr.module();
    let loaded = || ctx.store.root.join("sys/module").join(m).exists();
    if !loaded() {
        let _ = run_raw(&san_tool(ctx, "modprobe"), &[m], 60);
    }
    if loaded() {
        Ok(json!(null))
    } else {
        Err(OpError::failed(format!(
            "kernel module {m} is not available"
        )))
    }
}

fn valid_nqn(s: &str) -> bool {
    s.starts_with("nqn.")
        && s.len() <= 223
        && !s.chars().any(|c| c.is_whitespace() || c.is_control())
}

pub fn nvme_ensure_hostnqn(ctx: &Ctx) -> OpResult {
    let p = ctx.store.root.join("etc/nvme/hostnqn");
    if std::fs::read_to_string(&p).is_ok_and(|s| valid_nqn(s.trim())) {
        return Ok(json!({"nqn": null}));
    }
    let r = run_raw(&san_tool(ctx, "nvme"), &["gen-hostnqn"], 30)?;
    let nqn = r.stdout.trim().to_string();
    if !r.ok || !valid_nqn(&nqn) {
        return Err(OpError::failed(format!(
            "nvme gen-hostnqn: {}",
            r.stderr.trim()
        )));
    }
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(|e| OpError::failed(format!("{}: {e}", d.display())))?;
    }
    std::fs::write(&p, format!("{nqn}\n"))
        .map_err(|e| OpError::failed(format!("{}: {e}", p.display())))?;
    Ok(json!({"nqn": nqn}))
}

fn nvme_host_ok(ctx: &Ctx, h: &MountHost) -> Result<(), OpError> {
    if ctx.enforce && !listed(&ctx.policy.nvme_hosts, h.as_str()) {
        return Err(OpError::refused(format!(
            "{} is not an NVMe host the policy allows (nvme_hosts)",
            h.as_str()
        )));
    }
    Ok(())
}

fn nvme_nqn_ok(ctx: &Ctx, n: &str) -> Result<(), OpError> {
    if ctx.enforce && !listed(&ctx.policy.nvme_subsystems, n) {
        return Err(OpError::refused(format!(
            "{n} is not a subsystem the policy allows (nvme_subsystems)"
        )));
    }
    Ok(())
}

pub fn nvme_discover(ctx: &Ctx, tr: NvmeTr, host: &MountHost, port: u16, secs: u32) -> OpResult {
    nvme_host_ok(ctx, host)?;
    let port = port.to_string();
    Ok(run_raw(
        &san_tool(ctx, "nvme"),
        &[
            "discover",
            "-t",
            tr.as_str(),
            "-a",
            host.as_str(),
            "-s",
            &port,
            "-o",
            "json",
        ],
        secs,
    )?
    .json())
}

#[allow(clippy::too_many_arguments)]
pub fn nvme_connect(
    ctx: &Ctx,
    tr: NvmeTr,
    host: &MountHost,
    port: u16,
    nqn: &NvmeNqn,
    loss: i32,
    delay: u32,
    secs: u32,
) -> OpResult {
    nvme_host_ok(ctx, host)?;
    nvme_nqn_ok(ctx, nqn.as_str())?;
    let (port, loss, delay) = (
        port.to_string(),
        format!("--ctrl-loss-tmo={loss}"),
        format!("--reconnect-delay={delay}"),
    );
    Ok(run_raw(
        &san_tool(ctx, "nvme"),
        &[
            "connect",
            "-t",
            tr.as_str(),
            "-a",
            host.as_str(),
            "-s",
            &port,
            "-n",
            nqn.as_str(),
            &loss,
            &delay,
        ],
        secs,
    )?
    .json())
}

pub fn nvme_disconnect(ctx: &Ctx, ctrl: &NvmeCtrl, secs: u32) -> OpResult {
    if ctx.enforce {
        let f = ctx
            .store
            .root
            .join("sys/class/nvme")
            .join(ctrl.as_str())
            .join("subsysnqn");
        let nqn = std::fs::read_to_string(&f)
            .map_err(|_| OpError::refused(format!("{} is not a controller here", ctrl.as_str())))?;
        nvme_nqn_ok(ctx, nqn.trim())?;
    }
    Ok(run_raw(
        &san_tool(ctx, "nvme"),
        &["disconnect", "-d", ctrl.as_str()],
        secs,
    )?
    .json())
}

// ------------------------------------------------------------------------------ multipath

fn block_exists(ctx: &Ctx, d: &BlockName) -> Result<(), OpError> {
    if ctx.enforce && !ctx.store.sys_block.join(d.as_str()).exists() {
        return Err(OpError::refused(format!(
            "{} is not a block device here",
            d.as_str()
        )));
    }
    Ok(())
}

fn mp_allowed(ctx: &Ctx) -> Result<(), OpError> {
    if ctx.enforce && !ctx.policy.san_multipath {
        return Err(OpError::refused(
            "the policy does not allow changes to multipath (san_multipath)",
        ));
    }
    Ok(())
}

fn wwid_from_props(t: &str) -> Option<String> {
    t.lines()
        .find_map(|l| l.strip_prefix("ID_SERIAL="))
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

pub fn multipath(ctx: &Ctx, what: &MpWhat, secs: u32) -> OpResult {
    match what {
        MpWhat::WwidOf { dev } => {
            block_exists(ctx, dev)?;
            let path = format!("/dev/{}", dev.as_str());
            if let Ok(r) = run_raw(
                &san_tool(ctx, "udevadm"),
                &["info", "--query=property", "--name", &path],
                secs,
            ) {
                if let Some(w) = wwid_from_props(&r.stdout).filter(|_| r.ok) {
                    return Ok(json!({"wwid": w}));
                }
            }
            for prog in ["/usr/lib/udev/scsi_id", "/lib/udev/scsi_id"] {
                if ctx.store.root.join(prog.trim_start_matches('/')).exists() {
                    let tool = vec![ctx
                        .store
                        .root
                        .join(prog.trim_start_matches('/'))
                        .display()
                        .to_string()];
                    if let Ok(r) = run_raw(&tool, &["-g", "-u", "-d", &path], secs) {
                        let w = r.stdout.trim().to_string();
                        if r.ok && !w.is_empty() {
                            return Ok(json!({"wwid": w}));
                        }
                    }
                }
            }
            Ok(json!({"wwid": null}))
        }
        MpWhat::AddWwid { wwid } => add_wwid(ctx, wwid, secs),
        MpWhat::AddPath { dev } => {
            mp_allowed(ctx)?;
            block_exists(ctx, dev)?;
            Ok(run_raw(
                &san_tool(ctx, "multipathd"),
                &["add", "path", dev.as_str()],
                secs,
            )?
            .json())
        }
        MpWhat::Settle { secs: s } => {
            let a = format!("--timeout={s}");
            Ok(run_raw(&san_tool(ctx, "udevadm"), &["settle", &a], secs.max(*s))?.json())
        }
        MpWhat::Reconfigure {} => {
            mp_allowed(ctx)?;
            Ok(run_raw(&san_tool(ctx, "multipathd"), &["reconfigure"], secs)?.json())
        }
        MpWhat::ShowMaps {} => Ok(run_raw(
            &san_tool(ctx, "multipathd"),
            &["show", "maps", "json"],
            secs,
        )?
        .json()),
    }
}

fn add_wwid(ctx: &Ctx, wwid: &Wwid, secs: u32) -> OpResult {
    mp_allowed(ctx)?;
    let r = run_raw(&san_tool(ctx, "multipath"), &["-a", wwid.as_str()], secs)?;
    if !r.ok && !r.stdout.contains("already") && !r.stderr.contains("already") {
        return Err(OpError::failed(format!(
            "multipath -a {}: {}",
            wwid.as_str(),
            r.stderr.trim()
        )));
    }
    let _ = run_raw(
        &san_tool(ctx, "multipathd"),
        &["add", "map", wwid.as_str()],
        secs,
    );
    Ok(json!(null))
}

// -------------------------------------------------------------------------- shared LVM (san-lvm)

fn vg_ok(ctx: &Ctx, vg: &LvmName) -> Result<(), OpError> {
    if ctx.enforce && !listed(&ctx.policy.san_vgs, vg.as_str()) {
        return Err(OpError::refused(format!(
            "{} is not a volume group the policy manages (san_vgs)",
            vg.as_str()
        )));
    }
    Ok(())
}

fn lv_dev(ctx: &Ctx, vg: &LvmName, lv: &LvmName) -> PathBuf {
    ctx.store
        .root
        .join("dev")
        .join(vg.as_str())
        .join(lv.as_str())
}

fn lv_held_by_vm(ctx: &Ctx, vg: &LvmName, lv: &LvmName) -> bool {
    let real = canon(&lv_dev(ctx, vg, lv));
    horcrux_isolate::rw_paths_of_other_vms("")
        .iter()
        .any(|h| canon(h) == real)
}

pub fn lvm_lock_type(ctx: &Ctx, vg: &LvmName, secs: u32) -> OpResult {
    Ok(run_raw(
        &san_tool(ctx, "vgs"),
        &["--noheadings", "-o", "vg_name,vg_lock_type", vg.as_str()],
        secs,
    )?
    .json())
}

pub fn lvm_lock(ctx: &Ctx, vg: &LvmName, start: bool, secs: u32) -> OpResult {
    vg_ok(ctx, vg)?;
    if start {
        let _ = run_raw(&san_tool(ctx, "pvscan"), &["--cache"], secs);
    }
    let flag = if start { "--lockstart" } else { "--lockstop" };
    Ok(run_raw(&san_tool(ctx, "vgchange"), &[flag, vg.as_str()], secs)?.json())
}

pub fn lvm_activate(ctx: &Ctx, vg: &LvmName, lv: &LvmName, active: bool, secs: u32) -> OpResult {
    vg_ok(ctx, vg)?;
    if ctx.enforce && !active && lv_held_by_vm(ctx, vg, lv) {
        return Err(OpError::refused(format!(
            "{}/{} is open in a running VM",
            vg.as_str(),
            lv.as_str()
        )));
    }
    let name = format!("{}/{}", vg.as_str(), lv.as_str());
    let flag = if active { "-aey" } else { "-an" };
    Ok(run_raw(&san_tool(ctx, "lvchange"), &[flag, &name], secs)?.json())
}

pub fn lvm_scrub(
    ctx: &Ctx,
    vg: &LvmName,
    lv: &LvmName,
    wipe: bool,
    discard: bool,
    secs: u32,
) -> OpResult {
    vg_ok(ctx, vg)?;
    let name = format!("{}/{}", vg.as_str(), lv.as_str());
    if ctx.enforce {
        if lv_held_by_vm(ctx, vg, lv) {
            return Err(OpError::refused(format!("{name} is open in a running VM")));
        }
        // lv_attr: the 6th character is `o` while the device is open
        let r = run_raw(
            &san_tool(ctx, "lvs"),
            &["--noheadings", "-o", "lv_attr", &name],
            secs,
        )?;
        let attr = r.stdout.trim();
        if !r.ok || attr.len() < 6 {
            return Err(OpError::refused(format!(
                "{name}: cannot tell whether it is in use"
            )));
        }
        if attr.as_bytes()[5] == b'o' {
            return Err(OpError::refused(format!("{name} is open")));
        }
    }
    let dev = lv_dev(ctx, vg, lv).to_string_lossy().to_string();
    let t = san_tool(ctx, "blkdiscard");
    if wipe {
        let r = run_raw(&t, &["--zeroout", &dev], secs)?;
        if !r.ok {
            return Err(OpError::failed(format!(
                "blkdiscard --zeroout {dev}: {}",
                r.stderr.trim()
            )));
        }
    }
    if discard {
        let r = run_raw(&t, &[&dev], secs)?;
        if !r.ok
            && !(r.stderr.contains("Operation not supported")
                || r.stderr.contains("BLKDISCARD ioctl failed"))
        {
            return Err(OpError::failed(format!(
                "blkdiscard {dev}: {}",
                r.stderr.trim()
            )));
        }
    }
    Ok(json!(null))
}

// ------------------------------------------------------------------------------ disk guard

/// Names of the device and of its partitions in `sys_block`.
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

/// Why `dev` must not be written, or `None`.
pub fn disk_guard(ctx: &Ctx, dev: &AbsPath) -> Result<PathBuf, OpError> {
    disk_guard_in(ctx, dev, &ctx.policy.san_devices, "san_devices")
}

/// The same guard against another policy list of devices (`list_name` is what a refusal calls it).
pub fn disk_guard_in(
    ctx: &Ctx,
    dev: &AbsPath,
    list: &[String],
    list_name: &str,
) -> Result<PathBuf, OpError> {
    use std::os::unix::fs::FileTypeExt;
    let given = Path::new(dev.as_str());
    crate::paths::plain(given).map_err(OpError::refused)?;
    let real = canon(given);
    let ls: Vec<&str> = list.iter().map(String::as_str).collect();
    let listed_path = |p: &Path| ls.iter().any(|g| glob_match(g, &p.to_string_lossy()));
    if !listed_path(given) || !listed_path(&real) {
        return Err(OpError::refused(format!(
            "{} is not a device the policy allows ({list_name})",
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
    if !ctx.store.sys_block.join(&name).exists() {
        return Err(OpError::refused(format!(
            "{name} is unknown to the kernel (not in sysfs)"
        )));
    }
    let names = names_of(ctx, &name);
    // holders: device-mapper, md, loop on the disk or on one of its partitions
    for n in &names {
        if let Ok(mut rd) = std::fs::read_dir(
            ctx.store
                .sys_block
                .join(&name)
                .join(if *n == name { String::new() } else { n.clone() })
                .join("holders"),
        ) {
            if rd.next().is_some() {
                return Err(OpError::refused(format!(
                    "{n} has holders (device-mapper, md or loop on top of it)"
                )));
            }
        }
    }
    // mounted (itself or a partition: this is also the root and boot disk) or swap
    for (table, what) in [
        (&ctx.store.proc_mounts, "mounted"),
        (&ctx.store.proc_swaps, "used as swap"),
    ] {
        if let Ok(t) = std::fs::read_to_string(table) {
            for l in t.lines() {
                let first = l.split_whitespace().next().unwrap_or("");
                if first.starts_with('/') {
                    let rn = canon(Path::new(first))
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string());
                    if rn.is_some_and(|rn| names.contains(&rn)) {
                        return Err(OpError::refused(format!(
                            "{name} (or a partition of it) is {what}"
                        )));
                    }
                }
            }
        }
    }
    // a running VM's disk
    for h in horcrux_isolate::rw_paths_of_other_vms("") {
        let rn = canon(&h)
            .file_name()
            .map(|n| n.to_string_lossy().to_string());
        if rn.is_some_and(|rn| names.contains(&rn)) {
            return Err(OpError::refused(format!("{name} is open in a running VM")));
        }
    }
    // a member of a ZFS pool
    let zt = if ctx.store.zpool.is_empty() {
        san_tool(ctx, "zpool")
    } else {
        ctx.store.zpool.clone()
    };
    if let Ok(r) = run_raw(&zt, &["list", "-v", "-H", "-P"], 30) {
        for tok in r.stdout.split_whitespace().filter(|t| t.starts_with('/')) {
            let rn = canon(Path::new(tok))
                .file_name()
                .map(|n| n.to_string_lossy().to_string());
            if rn.is_some_and(|rn| names.contains(&rn)) {
                return Err(OpError::refused(format!(
                    "{name} is a member of a ZFS pool"
                )));
            }
        }
    }
    // a signature: a file system, a RAID or LVM member, a partition table. No tool = no answer = no.
    let r = run_raw(
        &san_tool(ctx, "blkid"),
        &["-p", "-o", "export", &real.to_string_lossy()],
        30,
    )
    .map_err(|e| OpError::refused(format!("cannot look for a signature on {name}: {}", e.msg)))?;
    if r.ok || !r.stdout.trim().is_empty() || !matches!(r.stderr.trim(), "") {
        return Err(OpError::refused(format!("{name} has a signature on it (a file system, a member of something or a partition table)")));
    }
    Ok(real)
}

pub fn lvm_vg_create_shared(ctx: &Ctx, vg: &LvmName, device: &AbsPath, secs: u32) -> OpResult {
    vg_ok(ctx, vg)?;
    let dev = if ctx.enforce {
        disk_guard(ctx, device)?.to_string_lossy().to_string()
    } else {
        device.as_str().to_string()
    };
    // no separate pvcreate: it needs lvmlockd's global lock, which only exists once the first shared VG does
    Ok(run_raw(
        &san_tool(ctx, "vgcreate"),
        &["--shared", "--locktype", "sanlock", vg.as_str(), &dev],
        secs,
    )?
    .json())
}

// ------------------------------------------------------------------------ owned config files

pub const HEADER: &str =
    "# Managed by Horcrux (shared LVM on SAN storage). Do not edit: changes are overwritten.";

fn conf_path(ctx: &Ctx, c: &SanConf) -> PathBuf {
    let p = match c {
        SanConf::Lvmlocal { .. } => "etc/lvm/lvmlocal.conf",
        SanConf::Sanlock { .. } => "etc/sanlock/sanlock.conf",
    };
    ctx.store.root.join(p)
}

fn only_comments(text: &str) -> bool {
    text.lines()
        .map(|l| l.split('#').next().unwrap_or("").trim())
        .filter(|t| !t.is_empty())
        .flat_map(|t| t.split_whitespace())
        .all(|w| matches!(w, "{" | "}" | "local" | "local{" | "global" | "global{"))
}

fn write_owned(path: &Path, content: &str) -> Result<bool, OpError> {
    let f = |e: std::io::Error, p: &Path| OpError::failed(format!("{}: {e}", p.display()));
    match std::fs::read_to_string(path) {
        Ok(old) if old == content => return Ok(false),
        Ok(old) if old.starts_with(HEADER) => {}
        Ok(old) if only_comments(&old) => {
            let keep = path.with_extension("conf.horcrux-orig");
            if !keep.exists() {
                std::fs::write(&keep, old).map_err(|e| f(e, &keep))?;
            }
        }
        Ok(_) => {
            return Err(OpError::refused(format!(
                "{} has settings that are not Horcrux's; shared LVM needs Horcrux to own it (move the settings to lvm.conf)",
                path.display()
            )))
        }
        Err(_) => {}
    }
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| f(e, d))?;
    }
    let tmp = path.with_extension("horcrux-tmp");
    std::fs::write(&tmp, content).map_err(|e| f(e, &tmp))?;
    std::fs::rename(&tmp, path).map_err(|e| f(e, path))?;
    Ok(true)
}

fn remove_owned(path: &Path) -> Result<bool, OpError> {
    match std::fs::read_to_string(path) {
        Ok(old) if old.starts_with(HEADER) => {
            let keep = path.with_extension("conf.horcrux-orig");
            let r = if keep.exists() {
                std::fs::rename(&keep, path)
            } else {
                std::fs::remove_file(path)
            };
            r.map_err(|e| OpError::failed(format!("{}: {e}", path.display())))?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn render_lvmlocal(host_id: u16) -> String {
    format!("{HEADER}\nglobal {{\n\tuse_lvmlockd = 1\n}}\nlocal {{\n\thost_id = {host_id}\n}}\n")
}

pub fn conf_write(ctx: &Ctx, c: &SanConf) -> OpResult {
    let p = conf_path(ctx, c);
    let changed = match c {
        SanConf::Lvmlocal { host_id } => write_owned(&p, &render_lvmlocal(*host_id))?,
        SanConf::Sanlock { watchdog: false } => {
            write_owned(&p, &format!("{HEADER}\nuse_watchdog = 0\n"))?
        }
        // with a watchdog, sanlock needs no file of ours
        SanConf::Sanlock { watchdog: true } => remove_owned(&p)?,
    };
    Ok(json!({"changed": changed}))
}

pub fn conf_remove(ctx: &Ctx, c: &SanConf) -> OpResult {
    Ok(json!({"changed": remove_owned(&conf_path(ctx, c))?}))
}

#[allow(dead_code)]
fn _t(_: &Raw, _: &own::StorageEnv) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lvmlocal() {
        let c = render_lvmlocal(7);
        assert!(c.starts_with(HEADER));
        assert!(c.contains("global {\n\tuse_lvmlockd = 1\n}\n"));
        assert!(c.ends_with("local {\n\thost_id = 7\n}\n"));
    }

    #[test]
    fn owned_files_keep_the_packaged_default_and_never_take_admin_settings() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("lvmlocal.conf");
        std::fs::write(&p, "# packaged default\n\n#local {\n#}\n").unwrap();
        let mine = format!("{HEADER}\nlocal {{\n\thost_id = 1\n}}\n");
        assert!(write_owned(&p, &mine).unwrap());
        assert!(d.path().join("lvmlocal.conf.horcrux-orig").exists());
        assert!(!write_owned(&p, &mine).unwrap());
        assert!(remove_owned(&p).unwrap());
        assert_eq!(
            std::fs::read_to_string(&p).unwrap(),
            "# packaged default\n\n#local {\n#}\n"
        );
        std::fs::write(&p, "local {\n\thost_id = 9\n}\n").unwrap();
        assert!(write_owned(&p, &mine).is_err());
        assert!(!remove_owned(&p).unwrap());
    }
}
