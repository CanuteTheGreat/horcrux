//! Family 2, network: VXLAN links (`ip link add ... type vxlan`, `bridge fdb`).
//!
//! The link's name is derived from its VNI (`vxlan<vni>`), never given. A link is changed or deleted only when sysfs says it is a
//! VXLAN link; it is bound only to a device the policy lists (`vxlan_devices`) and enslaved only to a Linux bridge. Addresses are
//! parsed `IpAddr`s: the local one is unicast, remote endpoints are unicast, the group (if any) is multicast.
use super::net::{kind, LinkKind};
use super::own::run;
use super::{Ctx, OpError, OpResult};
use crate::policy::glob_match;
use crate::proto::{IfName, VxlanWhat};
use serde_json::json;
use std::net::IpAddr;

fn ip(ctx: &Ctx, args: &[&str]) -> Result<String, OpError> {
    run(&ctx.net.ip, args)
}
fn bridge_tool(ctx: &Ctx, args: &[&str]) -> Result<String, OpError> {
    run(&ctx.net.bridge, args)
}

fn name(vni: u32) -> String {
    format!("vxlan{vni}")
}

fn unicast(a: &IpAddr) -> bool {
    !a.is_multicast() && !a.is_unspecified()
}

#[allow(clippy::too_many_arguments)]
pub fn create(
    ctx: &Ctx,
    vni: u32,
    local: &IpAddr,
    group: Option<&IpAddr>,
    remotes: &[IpAddr],
    port: u16,
    bridge: &IfName,
    device: &IfName,
) -> OpResult {
    let iface = name(vni);
    if ctx.enforce {
        if !unicast(local)
            || remotes.iter().any(|r| !unicast(r))
            || group.is_some_and(|g| !g.is_multicast())
        {
            return Err(OpError::refused(
                "VXLAN: local and remote addresses must be unicast, the group multicast",
            ));
        }
        if !ctx
            .policy
            .vxlan_devices
            .iter()
            .any(|g| glob_match(g, device.as_str()))
        {
            return Err(OpError::refused(format!(
                "VXLAN: {} is not a device the policy lets a VXLAN link use (vxlan_devices)",
                device.as_str()
            )));
        }
        match kind(ctx, device.as_str()) {
            None => {
                return Err(OpError::failed(format!(
                    "VXLAN: {} does not exist",
                    device.as_str()
                )))
            }
            Some(LinkKind::Vxlan) | Some(LinkKind::Tap) => {
                return Err(OpError::refused(
                    "VXLAN: a VXLAN link cannot ride on a VXLAN link or a tap",
                ))
            }
            Some(_) => {}
        }
        if kind(ctx, bridge.as_str()) != Some(LinkKind::Bridge) {
            return Err(OpError::refused(format!(
                "VXLAN: {} is not a bridge",
                bridge.as_str()
            )));
        }
        if let Some(k) = kind(ctx, &iface) {
            if k != LinkKind::Vxlan {
                return Err(OpError::refused(format!(
                    "{iface} exists and is not a VXLAN link"
                )));
            }
        }
    }
    let (vni_s, port_s, local_s) = (vni.to_string(), port.to_string(), local.to_string());
    let mut args = vec![
        "link", "add", &iface, "type", "vxlan", "id", &vni_s, "dstport", &port_s, "local", &local_s,
    ];
    let g;
    if let Some(group) = group {
        g = group.to_string();
        args.extend(["group", &g]);
    }
    args.extend(["dev", device.as_str()]);
    ip(ctx, &args)?;
    for r in remotes {
        fdb(ctx, &iface, r, true)?;
    }
    ip(ctx, &["link", "set", "dev", &iface, "up"])?;
    ip(
        ctx,
        &["link", "set", "dev", &iface, "master", bridge.as_str()],
    )?;
    Ok(serde_json::Value::Null)
}

fn fdb(ctx: &Ctx, iface: &str, remote: &IpAddr, add: bool) -> Result<(), OpError> {
    let r = remote.to_string();
    bridge_tool(
        ctx,
        &[
            "fdb",
            if add { "append" } else { "delete" },
            "00:00:00:00:00:00",
            "dev",
            iface,
            "dst",
            &r,
        ],
    )
    .map(|_| ())
}

pub fn delete(ctx: &Ctx, vni: u32) -> OpResult {
    let iface = name(vni);
    match kind(ctx, &iface) {
        None if ctx.enforce => return Ok(serde_json::Value::Null),
        Some(k) if ctx.enforce && k != LinkKind::Vxlan => {
            return Err(OpError::refused(format!("{iface} is not a VXLAN link")))
        }
        _ => {}
    }
    match ip(ctx, &["link", "delete", &iface]) {
        Err(e) if e.msg.contains("Cannot find device") => Ok(serde_json::Value::Null),
        Err(e) => Err(e),
        Ok(_) => Ok(serde_json::Value::Null),
    }
}

pub fn remote(ctx: &Ctx, vni: u32, remote: &IpAddr, add: bool) -> OpResult {
    let iface = name(vni);
    if ctx.enforce {
        if !unicast(remote) {
            return Err(OpError::refused("VXLAN: remote endpoints are unicast"));
        }
        if kind(ctx, &iface) != Some(LinkKind::Vxlan) {
            return Err(OpError::refused(format!("{iface} is not a VXLAN link")));
        }
    }
    fdb(ctx, &iface, remote, add)?;
    Ok(serde_json::Value::Null)
}

pub fn query(ctx: &Ctx, q: &VxlanWhat) -> OpResult {
    let text = match q {
        VxlanWhat::List {} => ip(ctx, &["-d", "link", "show", "type", "vxlan"])?,
        VxlanWhat::Info { vni } => ip(ctx, &["-d", "-j", "link", "show", &name(*vni)])?,
    };
    Ok(json!({"text": text}))
}
