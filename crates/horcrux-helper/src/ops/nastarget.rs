//! The local iSCSI target of a NAS (LIO, `targetcli`): create and delete a target, its initiator ACLs, its CHAP login, and LUNs
//! that sit on a zvol. The same gate as the SAN target operations: the name must be one the policy manages (`iscsi_targets`), and a
//! LUN is removed only when the helper made it (it carries the mark file). A LUN on a zvol needs a marked dataset below a
//! `zfs_roots` name. The CHAP secret reaches `targetcli` on its standard input, never in an argument list. There is no tgtd
//! variant, no ramdisk or pass-through LUN and no free command line.
use super::iscsi::{marker, target_ok, target_root};
use super::own::{run_raw, san_tool, tool_path, Raw};
use super::zfs::{require_managed, under_root};
use super::{Ctx, OpError, OpResult};
use crate::proto::{IscsiChap, IscsiIqn, TargetGlobal, TargetVerb, ZfsName};
use serde_json::json;
use std::io::{Read, Write};
use std::process::{Command, Stdio};

fn cli(ctx: &Ctx, args: &[&str]) -> Result<Raw, OpError> {
    run_raw(&san_tool(ctx, "targetcli"), args, 120)
}

fn must(ctx: &Ctx, what: &str, args: &[&str]) -> Result<Raw, OpError> {
    let r = cli(ctx, args)?;
    if !r.ok {
        return Err(OpError::failed(format!("{what}: {}", r.stderr.trim())));
    }
    Ok(r)
}

fn save(ctx: &Ctx) -> Result<(), OpError> {
    must(
        ctx,
        "Failed to save the target configuration",
        &["saveconfig"],
    )
    .map(|_| ())
}

fn tpg(iqn: &IscsiIqn) -> String {
    format!("/iscsi/{}/tpg1", iqn.as_str())
}

/// `targetcli` reads its commands from standard input (no arguments): what the command line must not carry.
fn cli_stdin(ctx: &Ctx, input: &str) -> Result<Raw, OpError> {
    let t = san_tool(ctx, "targetcli");
    let mut child = Command::new(&t[0])
        .args(&t[1..])
        .env_clear()
        .env("PATH", tool_path())
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| OpError::failed(format!("{}: {e}", t[0])))?;
    if let Some(mut si) = child.stdin.take() {
        let _ = si.write_all(input.as_bytes());
    }
    let mut so = child.stdout.take().expect("piped");
    let mut se = child.stderr.take().expect("piped");
    let a = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = so.by_ref().take(1 << 20).read_to_end(&mut b);
        b
    });
    let b = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = se.by_ref().take(1 << 20).read_to_end(&mut b);
        b
    });
    let end = std::time::Instant::now() + std::time::Duration::from_secs(120);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if std::time::Instant::now() < end => {
                std::thread::sleep(std::time::Duration::from_millis(20))
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(OpError::failed("targetcli did not finish within 120s"));
            }
            Err(e) => return Err(OpError::failed(format!("targetcli: {e}"))),
        }
    };
    Ok(Raw {
        ok: status.success(),
        stdout: String::from_utf8_lossy(&a.join().unwrap_or_default()).into_owned(),
        stderr: String::from_utf8_lossy(&b.join().unwrap_or_default()).into_owned(),
    })
}

fn chap(ctx: &Ctx, iqn: &IscsiIqn, c: &IscsiChap) -> OpResult {
    // the secret is one word for targetcli's own parser
    if c.secret.as_str().chars().any(|ch| {
        ch.is_whitespace() || ch.is_control() || matches!(ch, '"' | '\'' | '\\' | '#' | ';')
    }) {
        return Err(OpError::refused(
            "a CHAP secret for the local target has no blank, quote, backslash, '#' or ';'",
        ));
    }
    let script = format!(
        "cd {}\nset auth userid={} password={}\nset attribute authentication=1\nsaveconfig\nexit\n",
        tpg(iqn),
        c.user.as_str(),
        c.secret.as_str()
    );
    let r = cli_stdin(ctx, &script)?;
    if !r.ok {
        // the tool's own text may repeat the command: never hand it back
        return Err(OpError::failed("Failed to set CHAP on the target"));
    }
    Ok(json!(null))
}

fn read_marker(
    ctx: &Ctx,
    iqn: &IscsiIqn,
    lun: u16,
) -> Result<(std::path::PathBuf, String), OpError> {
    let root = target_root(ctx)?;
    let mk = marker(&root, iqn, lun);
    match std::fs::read_to_string(&mk) {
        Ok(s) => Ok((root, s.trim().to_string())),
        Err(_) if !ctx.enforce => Ok((root, String::new())),
        Err(_) => Err(OpError::refused(format!(
            "LUN {lun} of {} was not made by Horcrux (no mark)",
            iqn.as_str()
        ))),
    }
}

fn lun_block(ctx: &Ctx, iqn: &IscsiIqn, lun: u16, zvol: &ZfsName) -> OpResult {
    under_root(ctx, zvol)?;
    require_managed(ctx, zvol.as_str(), false)?;
    let root = target_root(ctx)?;
    let mk = marker(&root, iqn, lun);
    if std::fs::symlink_metadata(&mk).is_ok() {
        return Err(OpError::refused(format!(
            "LUN {lun} of {} exists already",
            iqn.as_str()
        )));
    }
    let name = format!("blk-{}", zvol.as_str().replace('/', "-"));
    let dev = ctx
        .store
        .root
        .join("dev/zvol")
        .join(zvol.as_str())
        .to_string_lossy()
        .to_string();
    must(
        ctx,
        "Failed to create iSCSI backstore",
        &["/backstores/block", "create", &name, &dev],
    )?;
    let _ = std::fs::write(&mk, format!("block:{name}"));
    must(
        ctx,
        "Failed to create iSCSI LUN",
        &[
            &format!("{}/luns", tpg(iqn)),
            "create",
            &format!("/backstores/block/{name}"),
            &lun.to_string(),
        ],
    )?;
    save(ctx)?;
    Ok(json!({"lun": lun}))
}

fn backing_remove(ctx: &Ctx, iqn: &IscsiIqn, lun: u16) -> OpResult {
    let (root, m) = read_marker(ctx, iqn, lun)?;
    let (kind, name) = match m.strip_prefix("block:") {
        Some(n) => ("block", n.to_string()),
        None if m.is_empty() => ("fileio", format!("disk{lun}")),
        None => ("fileio", m.clone()),
    };
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(OpError::refused(
            "the mark of the LUN does not name a backstore",
        ));
    }
    must(
        ctx,
        "Failed to delete iSCSI backstore",
        &[&format!("/backstores/{kind}"), "delete", &name],
    )?;
    if kind == "fileio" {
        let _ = std::fs::remove_file(root.join(format!("disk{lun}.img")));
    }
    let _ = std::fs::remove_file(marker(&root, iqn, lun));
    save(ctx)?;
    Ok(json!(null))
}

pub fn target(ctx: &Ctx, iqn: &IscsiIqn, verb: &TargetVerb) -> OpResult {
    target_ok(ctx, iqn)?;
    let t = tpg(iqn);
    match verb {
        TargetVerb::Create => {
            must(
                ctx,
                "Failed to create target",
                &["/iscsi", "create", iqn.as_str()],
            )?;
            let _ = cli(
                ctx,
                &[
                    &t,
                    "set",
                    "attribute",
                    "authentication=0",
                    "generate_node_acls=1",
                    "demo_mode_write_protect=0",
                ],
            );
            save(ctx)?;
            Ok(json!(null))
        }
        TargetVerb::Delete => {
            must(
                ctx,
                "Failed to delete target",
                &["/iscsi", "delete", iqn.as_str()],
            )?;
            save(ctx)?;
            Ok(json!(null))
        }
        TargetVerb::Enable { on } => {
            let v = format!("demo_mode_write_protect={}", if *on { "0" } else { "1" });
            must(
                ctx,
                "Failed to update target",
                &[&t, "set", "attribute", &v],
            )?;
            save(ctx)?;
            Ok(json!(null))
        }
        TargetVerb::Acl { initiator, add } => {
            let acls = format!("{t}/acls");
            let w = if *add { "create" } else { "delete" };
            must(
                ctx,
                "Failed to change the ACL",
                &[&acls, w, initiator.as_str()],
            )?;
            save(ctx)?;
            Ok(json!(null))
        }
        TargetVerb::AclList => {
            let r = cli(ctx, &[&format!("{t}/acls"), "ls"])?;
            Ok(json!({"text": if r.ok { r.stdout } else { String::new() }}))
        }
        TargetVerb::Chap { chap: c } => chap(ctx, iqn, c),
        TargetVerb::LunBlock { lun_id, zvol } => lun_block(ctx, iqn, *lun_id, zvol),
        TargetVerb::LunRemove { lun_id } => {
            read_marker(ctx, iqn, *lun_id)?;
            must(
                ctx,
                "Failed to delete iSCSI LUN",
                &[&format!("{t}/luns/lun{lun_id}"), "delete"],
            )?;
            save(ctx)?;
            Ok(json!(null))
        }
        TargetVerb::BackingRemove { lun_id } => backing_remove(ctx, iqn, *lun_id),
    }
}

pub fn global(ctx: &Ctx, step: TargetGlobal) -> OpResult {
    if ctx.enforce && ctx.policy.iscsi_targets.is_empty() {
        return Err(OpError::refused(
            "the policy manages no local target (iscsi_targets)",
        ));
    }
    match step {
        TargetGlobal::List => {
            let r = cli(ctx, &["ls", "/iscsi", "-d", "1"])?;
            Ok(json!({"text": if r.ok { r.stdout } else { String::new() }}))
        }
        TargetGlobal::Sessions => {
            let r = cli(ctx, &["sessions", "detail"])?;
            Ok(json!({"text": if r.ok { r.stdout } else { String::new() }}))
        }
        TargetGlobal::Save => {
            save(ctx)?;
            Ok(json!(null))
        }
        TargetGlobal::Restore => {
            must(
                ctx,
                "Failed to restore the target configuration",
                &["restoreconfig"],
            )?;
            Ok(json!(null))
        }
    }
}
