//! Family 3, storage: LVM logical volumes.
//!
//! Whose: the helper changes only logical volumes in a volume group the policy lists (`lvm_vgs`) that carry its own tag `horcrux`,
//! put on at creation (or by `horcrux-helperd adopt --lvm-vg VG`). Another product's volume in the same group, or a group the policy
//! does not name, is refused. In use: a volume that is open (`lvs` attr), held by a running VM (the ledger), mounted, swap, or
//! stacked on by another device is never removed, renamed, merged or deactivated; an origin that still has snapshots is never
//! removed. How: fixed command layouts, names that passed the `VgName`/`LvName` checks, sizes in bytes, a cleared environment.
use super::image::qemu_img;
use super::own::{self, run};
use super::{Ctx, OpError, OpResult};
use crate::proto::{LvName, LvmActivation, LvmWhat, VgName, VmId};
use serde_json::json;
use std::io::{Read, Write};
use std::path::PathBuf;

const TAG: &str = "horcrux";

fn lvm(ctx: &Ctx, verb: &str, args: &[&str]) -> Result<String, OpError> {
    let mut tool = ctx.store.lvm_prefix.clone();
    if tool.is_empty() {
        // `$HORCRUX_VGS_BIN`, `$HORCRUX_LVS_BIN`, ...: the same override the API had for tests and unusual installs
        let var = format!("HORCRUX_{}_BIN", verb.to_ascii_uppercase());
        tool.push(
            std::env::var(&var)
                .ok()
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| verb.to_string()),
        );
    } else {
        tool.push(verb.to_string());
    }
    run(&tool, args)
}

fn vg_ok(ctx: &Ctx, vg: &VgName) -> Result<(), OpError> {
    if ctx.enforce && !ctx.policy.lvm_vgs.iter().any(|v| v == vg.as_str()) {
        return Err(OpError::refused(format!(
            "volume group {} is not one the policy lets Horcrux change (lvm_vgs)",
            vg.as_str()
        )));
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct Row {
    lv: String,
    tags: String,
    attr: String,
    origin: String,
}

impl Row {
    fn managed(&self) -> bool {
        self.tags.split(',').any(|t| t == TAG)
    }
    fn open(&self) -> bool {
        self.attr.chars().nth(5) == Some('o')
    }
}

fn rows(ctx: &Ctx, vg: &VgName) -> Result<Vec<Row>, OpError> {
    let t = lvm(
        ctx,
        "lvs",
        &[
            "--noheadings",
            "--separator",
            "|",
            "-o",
            "lv_name,lv_tags,lv_attr,origin",
            vg.as_str(),
        ],
    )?;
    Ok(t.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.trim().split('|').collect();
            (f.len() == 4).then(|| Row {
                lv: f[0].to_string(),
                tags: f[1].to_string(),
                attr: f[2].to_string(),
                origin: f[3].to_string(),
            })
        })
        .collect())
}

fn dev(ctx: &Ctx, vg: &VgName, lv: &LvName) -> PathBuf {
    ctx.store.dev_root.join(vg.as_str()).join(lv.as_str())
}

/// The volume's row; with the checks on, it must exist, carry the helper's tag, and be in a listed group.
fn mine(ctx: &Ctx, vg: &VgName, lv: &LvName) -> Result<Option<Row>, OpError> {
    vg_ok(ctx, vg)?;
    if !ctx.enforce {
        return Ok(None);
    }
    let r = rows(ctx, vg)?
        .into_iter()
        .find(|r| r.lv == lv.as_str())
        .ok_or_else(|| {
            OpError::refused(format!("{}/{} does not exist", vg.as_str(), lv.as_str()))
        })?;
    if !r.managed() {
        return Err(OpError::refused(format!(
            "{}/{} is not a volume Horcrux made (no `{TAG}` tag)",
            vg.as_str(),
            lv.as_str()
        )));
    }
    Ok(Some(r))
}

fn idle(ctx: &Ctx, vg: &VgName, lv: &LvName, row: &Option<Row>) -> Result<(), OpError> {
    if !ctx.enforce {
        return Ok(());
    }
    if row.as_ref().is_some_and(Row::open) {
        return Err(OpError::refused(format!(
            "{}/{} is open",
            vg.as_str(),
            lv.as_str()
        )));
    }
    if let Some(why) = own::device_in_use(ctx, &dev(ctx, vg, lv)) {
        return Err(OpError::refused(why));
    }
    Ok(())
}

fn absent(ctx: &Ctx, vg: &VgName, lv: &LvName) -> Result<(), OpError> {
    if ctx.enforce && rows(ctx, vg)?.iter().any(|r| r.lv == lv.as_str()) {
        return Err(OpError::refused(format!(
            "{}/{} exists already",
            vg.as_str(),
            lv.as_str()
        )));
    }
    Ok(())
}

fn vl(vg: &VgName, lv: &LvName) -> String {
    format!("{}/{}", vg.as_str(), lv.as_str())
}

pub fn create(ctx: &Ctx, vg: &VgName, lv: &LvName, size: u64, vm: Option<&VmId>) -> OpResult {
    vg_ok(ctx, vg)?;
    absent(ctx, vg, lv)?;
    lvm(
        ctx,
        "lvcreate",
        &[
            "-y",
            "-W",
            "y",
            "--addtag",
            TAG,
            "-L",
            &format!("{size}b"),
            "-n",
            lv.as_str(),
            vg.as_str(),
        ],
    )?;
    if let Some(vm) = vm {
        if let Err(e) = own::record_owner(ctx, &dev(ctx, vg, lv), vm.as_str()) {
            let _ = lvm(ctx, "lvremove", &["-y", &vl(vg, lv)]);
            return Err(e);
        }
    }
    Ok(json!({"device": dev(ctx, vg, lv).to_string_lossy()}))
}

pub fn remove(ctx: &Ctx, vg: &VgName, lv: &LvName) -> OpResult {
    let row = mine(ctx, vg, lv)?;
    idle(ctx, vg, lv, &row)?;
    if ctx.enforce && rows(ctx, vg)?.iter().any(|r| r.origin == lv.as_str()) {
        return Err(OpError::refused(format!(
            "{} still has snapshots: remove those first",
            vl(vg, lv)
        )));
    }
    lvm(ctx, "lvremove", &["-y", &vl(vg, lv)])?;
    own::forget_owner(ctx, &dev(ctx, vg, lv));
    Ok(serde_json::Value::Null)
}

pub fn rename(ctx: &Ctx, vg: &VgName, from: &LvName, to: &LvName) -> OpResult {
    let row = mine(ctx, vg, from)?;
    idle(ctx, vg, from, &row)?;
    absent(ctx, vg, to)?;
    lvm(ctx, "lvrename", &[vg.as_str(), from.as_str(), to.as_str()])?;
    Ok(serde_json::Value::Null)
}

pub fn snapshot(ctx: &Ctx, vg: &VgName, origin: &LvName, name: &LvName, size: u64) -> OpResult {
    mine(ctx, vg, origin)?;
    absent(ctx, vg, name)?;
    lvm(
        ctx,
        "lvcreate",
        &[
            "-y",
            "-s",
            "--addtag",
            TAG,
            "-n",
            name.as_str(),
            "-L",
            &format!("{size}b"),
            &vl(vg, origin),
        ],
    )?;
    Ok(serde_json::Value::Null)
}

pub fn merge(ctx: &Ctx, vg: &VgName, snap: &LvName) -> OpResult {
    let row = mine(ctx, vg, snap)?;
    if let Some(r) = &row {
        if r.origin.is_empty() {
            return Err(OpError::refused(format!(
                "{} is not a snapshot",
                vl(vg, snap)
            )));
        }
        let o = LvName::new(&r.origin).map_err(|e| OpError::refused(e.to_string()))?;
        let orow = mine(ctx, vg, &o)?;
        idle(ctx, vg, &o, &orow)?;
    }
    lvm(ctx, "lvconvert", &["-y", "--merge", &vl(vg, snap)])?;
    Ok(serde_json::Value::Null)
}

pub fn extend(ctx: &Ctx, vg: &VgName, lv: &LvName, size: u64) -> OpResult {
    mine(ctx, vg, lv)?;
    lvm(ctx, "lvextend", &["-L", &format!("{size}b"), &vl(vg, lv)])?;
    Ok(serde_json::Value::Null)
}

pub fn activate(ctx: &Ctx, vg: &VgName, lv: &LvName, mode: LvmActivation) -> OpResult {
    let row = mine(ctx, vg, lv)?;
    let flag = match mode {
        LvmActivation::Off => {
            idle(ctx, vg, lv, &row)?;
            "-an"
        }
        LvmActivation::Plain => "-ay",
        LvmActivation::Exclusive => "-aey",
    };
    lvm(ctx, "lvchange", &[flag, &vl(vg, lv)])?;
    Ok(serde_json::Value::Null)
}

pub fn image(
    ctx: &Ctx,
    vg: &VgName,
    lv: &LvName,
    virtual_bytes: u64,
    backing: Option<&LvName>,
) -> OpResult {
    let row = mine(ctx, vg, lv)?;
    idle(ctx, vg, lv, &row)?;
    let d = dev(ctx, vg, lv).to_string_lossy().to_string();
    let size = virtual_bytes.to_string();
    let mut args = vec!["create", "-q", "-f", "qcow2"];
    let b;
    if let Some(back) = backing {
        mine(ctx, vg, back)?;
        b = dev(ctx, vg, back).to_string_lossy().to_string();
        args.extend(["-b", &b, "-F", "qcow2"]);
    }
    args.extend([d.as_str(), size.as_str()]);
    run(&qemu_img(ctx), &args)?;
    Ok(serde_json::Value::Null)
}

pub fn rebase(ctx: &Ctx, vg: &VgName, lv: &LvName, parent: Option<&LvName>) -> OpResult {
    let row = mine(ctx, vg, lv)?;
    idle(ctx, vg, lv, &row)?;
    let d = dev(ctx, vg, lv).to_string_lossy().to_string();
    let p = match parent {
        Some(p) => {
            mine(ctx, vg, p)?;
            dev(ctx, vg, p).to_string_lossy().to_string()
        }
        None => String::new(),
    };
    let mut args = vec!["rebase", "-f", "qcow2", "-b", p.as_str()];
    if parent.is_some() {
        args.extend(["-F", "qcow2"]);
    }
    args.push(&d);
    run(&qemu_img(ctx), &args)?;
    Ok(serde_json::Value::Null)
}

/// `dd if=src of=dst bs=4M` without a shell: both volumes in the same listed group, the destination the helper's and idle.
pub fn copy(ctx: &Ctx, vg: &VgName, src: &LvName, dst: &LvName) -> OpResult {
    vg_ok(ctx, vg)?;
    if ctx.enforce && !rows(ctx, vg)?.iter().any(|r| r.lv == src.as_str()) {
        return Err(OpError::refused(format!("{} does not exist", vl(vg, src))));
    }
    let row = mine(ctx, vg, dst)?;
    idle(ctx, vg, dst, &row)?;
    if src == dst {
        return Err(OpError::refused(
            "source and destination are the same volume",
        ));
    }
    let mut from = std::fs::File::open(dev(ctx, vg, src))
        .map_err(|e| OpError::failed(format!("{}: {e}", vl(vg, src))))?;
    let mut to = std::fs::OpenOptions::new()
        .write(true)
        .open(dev(ctx, vg, dst))
        .map_err(|e| OpError::failed(format!("{}: {e}", vl(vg, dst))))?;
    let mut buf = vec![0u8; 4 << 20];
    let mut total = 0u64;
    loop {
        let n = from
            .read(&mut buf)
            .map_err(|e| OpError::failed(format!("read {}: {e}", vl(vg, src))))?;
        if n == 0 {
            break;
        }
        to.write_all(&buf[..n])
            .map_err(|e| OpError::failed(format!("write {}: {e}", vl(vg, dst))))?;
        total += n as u64;
    }
    to.sync_all().map_err(|e| OpError::failed(e.to_string()))?;
    Ok(json!({"copied": total}))
}

pub fn query(ctx: &Ctx, q: &LvmWhat) -> OpResult {
    let text = match q {
        LvmWhat::Groups {} if ctx.enforce => ctx.policy.lvm_vgs.join("\n"),
        LvmWhat::Groups {} => lvm(ctx, "vgs", &["--noheadings", "-o", "vg_name"])?,
        LvmWhat::VgCapacity { vg } => {
            vg_ok(ctx, vg)?;
            lvm(
                ctx,
                "vgs",
                &[
                    "--noheadings",
                    "--units",
                    "b",
                    "--nosuffix",
                    "-o",
                    "vg_size,vg_free",
                    "--",
                    vg.as_str(),
                ],
            )?
        }
        LvmWhat::Lvs { vg } => {
            vg_ok(ctx, vg)?;
            lvm(
                ctx,
                "lvs",
                &[
                    "--noheadings",
                    "--units",
                    "b",
                    "--nosuffix",
                    "--separator",
                    "|",
                    "-o",
                    "lv_name,lv_size,origin",
                    vg.as_str(),
                ],
            )?
        }
        LvmWhat::Chain { vg, lv } => {
            vg_ok(ctx, vg)?;
            let d = dev(ctx, vg, lv).to_string_lossy().to_string();
            run(
                &qemu_img(ctx),
                &["info", "-U", "--backing-chain", "--output=json", &d],
            )?
        }
    };
    Ok(json!({"text": text}))
}

pub fn measure(ctx: &Ctx, size: u64) -> OpResult {
    let t = run(
        &qemu_img(ctx),
        &[
            "measure",
            "--output=json",
            "-O",
            "qcow2",
            "--size",
            &size.to_string(),
        ],
    )?;
    Ok(json!({"text": t}))
}

/// `horcrux-helperd adopt --lvm-vg VG`: tag every untagged volume of the group (an administrator's act).
pub fn adopt(ctx: &Ctx, vg: &VgName) -> Result<Vec<String>, OpError> {
    vg_ok(ctx, vg)?;
    let mut done = vec![];
    for r in rows(ctx, vg)? {
        if !r.managed() && !r.lv.starts_with('[') {
            lvm(
                ctx,
                "lvchange",
                &["--addtag", TAG, &format!("{}/{}", vg.as_str(), r.lv)],
            )?;
            done.push(r.lv);
        }
    }
    Ok(done)
}
