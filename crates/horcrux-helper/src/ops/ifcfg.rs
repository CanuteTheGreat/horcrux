//! Family 2, network: the two link edits the node's network page needs besides what `net.rs` has (MTU, clearing the IPv4 addresses).
//! Same rule as the other link operations: only bridges, VLAN and VXLAN links are changed by name, never a physical NIC, a loopback
//! or someone else's veth. Clearing addresses also needs the interface in the policy's `interface_addresses` (the list of
//! `"DEV CIDR"` pairs the node owner allows to be set): a device the owner never named keeps its addresses.
use super::net::{kind, LinkKind};
use super::{Ctx, OpError, OpResult};
use crate::proto::IfName;

fn managed(ctx: &Ctx, what: &str, name: &IfName) -> Result<(), OpError> {
    if !ctx.enforce {
        // a root API that runs the operations itself did these edits by name before: the kernel is the judge
        return Ok(());
    }
    match kind(ctx, name.as_str()) {
        None => Err(OpError::failed(format!(
            "{what}: {} does not exist",
            name.as_str()
        ))),
        Some(LinkKind::Bridge | LinkKind::Vlan | LinkKind::Vxlan) => Ok(()),
        Some(_) => Err(OpError::refused(format!(
            "{what}: {} is not a link Horcrux manages here (only bridges, VLAN and VXLAN links are changed by name)",
            name.as_str()
        ))),
    }
}

fn ip(ctx: &Ctx, args: &[&str]) -> Result<(), OpError> {
    super::tap::TapEnv::run(&ctx.net.ip, args).map_err(OpError::failed)
}

pub fn link_mtu(ctx: &Ctx, name: &IfName, mtu: u16) -> OpResult {
    if !(576..=9216).contains(&mtu) {
        return Err(OpError::refused("MTU out of range (576 to 9216)"));
    }
    managed(ctx, "mtu", name)?;
    ip(
        ctx,
        &["link", "set", "dev", name.as_str(), "mtu", &mtu.to_string()],
    )?;
    Ok(serde_json::Value::Null)
}

pub fn addr_flush(ctx: &Ctx, dev: &IfName) -> OpResult {
    managed(ctx, "flush", dev)?;
    if ctx.enforce
        && !ctx
            .policy
            .interface_addresses
            .iter()
            .any(|p| p.split(' ').next() == Some(dev.as_str()))
    {
        return Err(OpError::refused(
            "interface absent from the interface_addresses policy",
        ));
    }
    ip(ctx, &["-4", "addr", "flush", "dev", dev.as_str()])?;
    Ok(serde_json::Value::Null)
}
