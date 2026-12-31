//! Family 2, network: what the SDN zones need besides the bridge, VLAN and address operations of `net.rs`.
//!
//! * `vxlan_link`: the zone's carrier `vx<vni>` (no underlay device), enslaved to the zone's bridge;
//! * `fdb_flood`: one head-end replication entry (`00:00:00:00:00:00`) of a VXLAN link;
//! * `ipv6_off`: no kernel-assigned link-local address on a zone bridge (nothing of the host listens on it);
//! * `ip_forward_on`: the node routes for the SNAT subnets.
//!
//! Policy `sdn_bridges` (globs, empty by default) names the bridges of the SDN zones. A carrier is created only for such a bridge, an
//! address may be put on one without a line in `interface_addresses`, and the two sysctl edits need it. Nothing else changes: a VXLAN
//! link is only edited by name when sysfs says it is a VXLAN link, endpoints are unicast addresses.
use super::net::{kind, LinkKind};
use super::tap::TapEnv;
use super::{Ctx, OpError, OpResult};
use crate::policy::glob_match;
use crate::proto::{AbsPath, ContainerName, IfName};
use std::net::IpAddr;

/// `dev` is a bridge (by sysfs) the policy lists in `sdn_bridges`.
pub(super) fn own_bridge(ctx: &Ctx, dev: &IfName) -> bool {
    ctx.policy
        .sdn_bridges
        .iter()
        .any(|g| glob_match(g, dev.as_str()))
        && kind(ctx, dev.as_str()) == Some(LinkKind::Bridge)
}

fn unicast(a: &IpAddr) -> bool {
    !a.is_multicast() && !a.is_unspecified()
}

fn ip(ctx: &Ctx, args: &[&str]) -> Result<(), OpError> {
    TapEnv::run(&ctx.net.ip, args).map_err(OpError::failed)
}

pub fn vxlan_link(
    ctx: &Ctx,
    name: &IfName,
    vni: u32,
    port: u16,
    local: Option<&IpAddr>,
    bridge: &IfName,
) -> OpResult {
    if vni == 0 || vni > 16_777_215 || port == 0 {
        return Err(OpError::refused(
            "VXLAN carrier: the VNI is 1-16777215 and the port is not 0",
        ));
    }
    if ctx.enforce {
        if name.as_str() != format!("vx{vni}") {
            return Err(OpError::refused(
                "VXLAN carrier: the name must be vx<vni> of its VNI",
            ));
        }
        if local.is_some_and(|l| !unicast(l)) {
            return Err(OpError::refused(
                "VXLAN carrier: the local address is unicast",
            ));
        }
        if !own_bridge(ctx, bridge) {
            return Err(OpError::refused(format!(
                "VXLAN carrier: {} is not a bridge the policy lists in sdn_bridges",
                bridge.as_str()
            )));
        }
        match kind(ctx, name.as_str()) {
            None | Some(LinkKind::Vxlan) => {}
            Some(_) => {
                return Err(OpError::refused(format!(
                    "{} exists and is not a VXLAN link",
                    name.as_str()
                )))
            }
        }
    }
    let (vni_s, port_s) = (vni.to_string(), port.to_string());
    let mut args = vec![
        "link",
        "add",
        name.as_str(),
        "type",
        "vxlan",
        "id",
        &vni_s,
        "dstport",
        &port_s,
    ];
    let l;
    if let Some(local) = local {
        l = local.to_string();
        args.extend(["local", &l]);
    }
    ip(ctx, &args)?;
    ip(
        ctx,
        &[
            "link",
            "set",
            "dev",
            name.as_str(),
            "master",
            bridge.as_str(),
        ],
    )?;
    Ok(serde_json::Value::Null)
}

pub fn fdb_flood(ctx: &Ctx, dev: &IfName, dst: &IpAddr, add: bool) -> OpResult {
    if ctx.enforce {
        if !unicast(dst) {
            return Err(OpError::refused("VXLAN: remote endpoints are unicast"));
        }
        if kind(ctx, dev.as_str()) != Some(LinkKind::Vxlan) {
            return Err(OpError::refused(format!(
                "{} is not a VXLAN link",
                dev.as_str()
            )));
        }
    }
    let d = dst.to_string();
    super::own::run(
        &ctx.net.bridge,
        &[
            "fdb",
            if add { "append" } else { "del" },
            "00:00:00:00:00:00",
            "dev",
            dev.as_str(),
            "dst",
            &d,
        ],
    )?;
    Ok(serde_json::Value::Null)
}

fn write_one(path: &std::path::Path) -> std::io::Result<()> {
    std::fs::write(path, "1")
}

pub fn ipv6_off(ctx: &Ctx, dev: &IfName) -> OpResult {
    if ctx.enforce && !own_bridge(ctx, dev) {
        return Err(OpError::refused(format!(
            "{} is not a bridge the policy lists in sdn_bridges",
            dev.as_str()
        )));
    }
    let f = ctx
        .net
        .proc_sys
        .join("net/ipv6/conf")
        .join(dev.as_str())
        .join("disable_ipv6");
    match write_one(&f) {
        Ok(()) => Ok(serde_json::Value::Null),
        // no IPv6 stack, nothing to switch off
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(serde_json::Value::Null),
        Err(e) => Err(OpError::failed(format!(
            "isolating {} from the host ({}): {e}",
            dev.as_str(),
            f.display()
        ))),
    }
}

pub fn ip_forward_on(ctx: &Ctx) -> OpResult {
    if ctx.enforce && ctx.policy.sdn_bridges.is_empty() {
        return Err(OpError::refused(
            "IP forwarding: the policy lists no SDN bridge (sdn_bridges)",
        ));
    }
    let f = ctx.net.proc_sys.join("net/ipv4/ip_forward");
    write_one(&f).map_err(|e| OpError::failed(format!("{}: {e}", f.display())))?;
    Ok(serde_json::Value::Null)
}

/// `lxc-info -n NAME -p -H`: the init PID of a running LXC container (the API account cannot ask a privileged container's monitor).
pub fn lxc_init_pid(ctx: &Ctx, name: &ContainerName, lxc_path: Option<&AbsPath>) -> OpResult {
    if let Some(p) = lxc_path {
        if ctx.enforce
            && !ctx
                .policy
                .lxc_paths
                .iter()
                .any(|r| r.as_path() == p.as_path())
        {
            return Err(OpError::refused(format!(
                "{} is not an LXC path the policy lists (lxc_paths)",
                p.as_str()
            )));
        }
    }
    let mut args: Vec<&str> = Vec::new();
    if let Some(p) = lxc_path {
        args.extend(["-P", p.as_str()]);
    }
    args.extend(["-n", name.as_str(), "-p", "-H"]);
    let text = super::own::run(&super::own::san_tool(ctx, "lxc-info"), &args)?;
    Ok(serde_json::json!({"text": text.trim()}))
}
