//! Fixed init operations. The daemon selects the init system and program.
use super::{own, Ctx, OpError, OpResult};
use crate::proto::{PowerAction, ServiceUnit, ServiceVerb};
use std::path::Path;

pub fn control(ctx: &Ctx, unit: ServiceUnit, verb: ServiceVerb) -> OpResult {
    if ctx.enforce && !ctx.policy.services.contains(&unit) {
        return Err(OpError::refused("unit absent from services policy"));
    }
    let name = unit.as_str();
    let action = verb.as_str();
    let (tool, args) = if !Path::new("/run/systemd/system").exists()
        && (Path::new("/sbin/rc-service").exists() || Path::new("/usr/sbin/rc-service").exists())
    {
        ("rc-service", vec![name, action])
    } else if verb == ServiceVerb::Status {
        ("systemctl", vec!["is-active", name])
    } else {
        ("systemctl", vec![action, name])
    };
    Ok(own::run_raw(&own::san_tool(ctx, tool), &args, 120)?.json())
}

pub fn power(ctx: &Ctx, action: PowerAction) -> OpResult {
    if ctx.enforce && !ctx.policy.allow_reboot {
        return Err(OpError::refused("allow_reboot is off"));
    }
    match action {
        PowerAction::Reboot => Ok(own::run_raw(&own::san_tool(ctx, "reboot"), &[], 10)?.json()),
    }
}
