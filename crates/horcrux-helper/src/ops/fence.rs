//! Cluster membership and agent settings come only from the root's fence inventory.
use super::{own, Ctx, OpError, OpResult};
use crate::proto::{FenceAgent, FenceVerb};
use std::{collections::BTreeMap, os::unix::fs::MetadataExt, path::Path};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Node {
    agent: FenceAgent,
    address: String,
    user: Option<String>,
    oid: Option<String>,
    reboot_value: Option<i32>,
}

fn closed(path: &Path, dir: bool) -> Result<(), OpError> {
    let m = std::fs::symlink_metadata(path)
        .map_err(|_| OpError::refused("missing fence configuration"))?;
    if m.uid() != nix::unistd::geteuid().as_raw()
        || (if dir {
            !m.is_dir() || m.mode() & 0o022 != 0
        } else {
            !m.is_file() || m.mode() & 0o077 != 0 || m.nlink() != 1
        })
    {
        return Err(OpError::refused("unsafe fence configuration"));
    }
    Ok(())
}

pub fn run(ctx: &Ctx, agent: FenceAgent, target: &str, verb: FenceVerb, dry_run: bool) -> OpResult {
    let name = |s: &str| {
        !s.is_empty()
            && s.len() <= 253
            && s.starts_with(|c: char| c.is_ascii_alphanumeric())
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
    };
    if !name(target) {
        return Err(OpError::refused("invalid node"));
    }
    let root = ctx.store.root.join("etc/horcrux/helper");
    closed(&root, true)?;
    let file = root.join("fence.toml");
    closed(&file, false)?;
    let text = std::fs::read_to_string(file)
        .map_err(|_| OpError::refused("cannot read fence inventory"))?;
    let nodes: BTreeMap<String, Node> =
        toml::from_str(&text).map_err(|_| OpError::refused("invalid fence inventory"))?;
    let node = nodes
        .get(target)
        .filter(|n| n.agent == agent && name(&n.address))
        .ok_or_else(|| OpError::refused("unlisted node or agent"))?;
    let addr = node.address.as_str();
    let dir = root.join(target);
    let mut env = Vec::new();
    let secret;
    let value;
    let (program, args) = match agent {
        FenceAgent::Libvirt => {
            let cmd = match verb {
                FenceVerb::Off => "destroy",
                FenceVerb::SoftOff => "shutdown",
                FenceVerb::On => "start",
                FenceVerb::Reboot => "reboot",
                FenceVerb::Status => "domstate",
            };
            ("virsh", vec!["-c", "qemu:///system", cmd, addr])
        }
        FenceAgent::Ipmi => {
            closed(&dir, true)?;
            let file = dir.join("password");
            closed(&file, false)?;
            secret = file.display().to_string();
            let user = node
                .user
                .as_deref()
                .filter(|s| name(s))
                .ok_or_else(|| OpError::refused("missing IPMI user"))?;
            let cmd = match verb {
                FenceVerb::Off => "off",
                FenceVerb::SoftOff => "soft",
                FenceVerb::On => "on",
                FenceVerb::Reboot => "reset",
                FenceVerb::Status => "status",
            };
            (
                "ipmitool",
                vec![
                    "-I", "lanplus", "-H", addr, "-U", user, "-f", &secret, "power", cmd,
                ],
            )
        }
        FenceAgent::Snmp => {
            closed(&dir, true)?;
            closed(&dir.join("snmp.conf"), false)?;
            secret = dir.display().to_string();
            env.push(("SNMPCONFPATH", secret.as_str()));
            let oid = node
                .oid
                .as_deref()
                .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
                .ok_or_else(|| OpError::refused("missing outlet OID"))?;
            if verb == FenceVerb::Status {
                ("snmpget", vec!["-v2c", addr, oid])
            } else {
                value = match verb {
                    FenceVerb::Off | FenceVerb::SoftOff => 2,
                    FenceVerb::On => 1,
                    FenceVerb::Reboot => node
                        .reboot_value
                        .ok_or_else(|| OpError::refused("missing reboot value"))?,
                    FenceVerb::Status => unreachable!(),
                }
                .to_string();
                ("snmpset", vec!["-v2c", addr, oid, "i", &value])
            }
        }
    };
    if !dry_run {
        let result = own::run_capture_env(&own::san_tool(ctx, program), &args, 30, false, &env)?;
        if !result.ok
            || (agent == FenceAgent::Ipmi
                && verb == FenceVerb::Status
                && !result.stdout.to_lowercase().contains("chassis power is"))
        {
            return Err(OpError::failed("fence agent failed"));
        }
    }
    Ok(serde_json::json!({"dry_run":dry_run}))
}
