//! Family 2, network: Open vSwitch (`ovs-vsctl`, `ovs-ofctl`).
//!
//! Which bridges: only names that match the policy's `ovs_bridges` (empty = none). Whose: a bridge the helper creates is marked
//! (`external_ids:horcrux-managed=1`, as are its ports); delete, port, VLAN and flow changes only touch what carries the mark. What:
//! typed verbs; flows are a table, a priority, `field=word` matches and `word` actions, each word a validated token that cannot
//! contain `,` `=` or blanks, so a field cannot become a second flow or option. Reads (version, lists, flow dump) are typed too.
use super::own::run;
use super::{Ctx, OpError, OpResult};
use crate::policy::glob_match;
use crate::proto::{
    OvsController, OvsFailMode, OvsField, OvsName, OvsPortKind, OvsProtocol, OvsToken, OvsWhat,
};
use serde_json::json;

const MARK: &str = "external_ids:horcrux-managed";

fn tool(v: &[String], name: &str) -> Vec<String> {
    if v.is_empty() {
        vec![std::env::var(format!(
            "HORCRUX_{}_BIN",
            name.to_ascii_uppercase().replace('-', "_")
        ))
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| name.to_string())]
    } else {
        v.to_vec()
    }
}
fn vsctl(ctx: &Ctx, args: &[&str]) -> Result<String, OpError> {
    run(&tool(&ctx.store.ovs_vsctl, "ovs-vsctl"), args)
}
fn ofctl(ctx: &Ctx, args: &[&str]) -> Result<String, OpError> {
    run(&tool(&ctx.store.ovs_ofctl, "ovs-ofctl"), args)
}

fn allowed(ctx: &Ctx, bridge: &OvsName) -> Result<(), OpError> {
    if ctx.enforce
        && !ctx
            .policy
            .ovs_bridges
            .iter()
            .any(|g| glob_match(g, bridge.as_str()))
    {
        return Err(OpError::refused(format!(
            "Open vSwitch bridge {} is not one the policy lets Horcrux change (ovs_bridges)",
            bridge.as_str()
        )));
    }
    Ok(())
}

fn marked(ctx: &Ctx, table: &str, name: &str) -> Result<bool, OpError> {
    let t = vsctl(ctx, &["--if-exists", "get", table, name, MARK])?;
    Ok(t.trim().trim_matches('"') == "1")
}

fn mine_bridge(ctx: &Ctx, bridge: &OvsName) -> Result<(), OpError> {
    allowed(ctx, bridge)?;
    if ctx.enforce && !marked(ctx, "bridge", bridge.as_str())? {
        return Err(OpError::refused(format!(
            "bridge {} is not one Horcrux made (no {MARK})",
            bridge.as_str()
        )));
    }
    Ok(())
}

fn tolerate(r: Result<String, OpError>, texts: &[&str]) -> Result<(), OpError> {
    match r {
        Err(e) if texts.iter().any(|t| e.msg.contains(t)) => Ok(()),
        Err(e) => Err(e),
        Ok(_) => Ok(()),
    }
}

pub fn bridge_create(
    ctx: &Ctx,
    name: &OvsName,
    netdev: bool,
    fail_mode: Option<OvsFailMode>,
    protocols: &[OvsProtocol],
    controller: Option<&OvsController>,
) -> OpResult {
    allowed(ctx, name)?;
    if ctx.enforce {
        // an existing bridge of someone else's is not taken over by "create"
        let have = vsctl(ctx, &["list-br"])?;
        if have.lines().any(|l| l.trim() == name.as_str()) && !marked(ctx, "bridge", name.as_str())?
        {
            return Err(OpError::refused(format!(
                "bridge {} exists and is not one Horcrux made",
                name.as_str()
            )));
        }
    }
    let mark = format!("{MARK}=1");
    let mut args = vec!["add-br", name.as_str()];
    if netdev {
        args.extend(["--", "set", "bridge", name.as_str(), "datapath_type=netdev"]);
    }
    tolerate(vsctl(ctx, &args), &["already exists"])?;
    vsctl(ctx, &["set", "bridge", name.as_str(), &mark])?;
    if let Some(m) = fail_mode {
        let m = match m {
            OvsFailMode::Standalone => "standalone",
            OvsFailMode::Secure => "secure",
        };
        vsctl(ctx, &["set-fail-mode", name.as_str(), m])?;
    }
    if !protocols.is_empty() {
        let p: Vec<&str> = protocols.iter().map(|p| p.as_str()).collect();
        vsctl(
            ctx,
            &[
                "set",
                "bridge",
                name.as_str(),
                &format!("protocols={}", p.join(",")),
            ],
        )?;
    }
    if let Some(c) = controller {
        vsctl(ctx, &["set-controller", name.as_str(), c.as_str()])?;
    }
    Ok(serde_json::Value::Null)
}

pub fn bridge_delete(ctx: &Ctx, name: &OvsName) -> OpResult {
    allowed(ctx, name)?;
    if ctx.enforce {
        let have = vsctl(ctx, &["list-br"])?;
        if !have.lines().any(|l| l.trim() == name.as_str()) {
            return Ok(serde_json::Value::Null); // gone already
        }
        mine_bridge(ctx, name)?;
    }
    tolerate(vsctl(ctx, &["del-br", name.as_str()]), &["no bridge named"])?;
    Ok(serde_json::Value::Null)
}

pub fn port_add(
    ctx: &Ctx,
    bridge: &OvsName,
    port: &OvsName,
    kind: &OvsPortKind,
    tag: Option<u16>,
    trunks: &[u16],
) -> OpResult {
    mine_bridge(ctx, bridge)?;
    let (b, p) = (bridge.as_str(), port.as_str());
    let mut a: Vec<String> = ["add-port", b, p].map(String::from).to_vec();
    let set_if = |extra: Vec<String>| -> Vec<String> {
        let mut v: Vec<String> = ["--", "set", "interface", p].map(String::from).to_vec();
        v.extend(extra);
        v
    };
    match kind {
        OvsPortKind::Internal {} => a.extend(set_if(vec!["type=internal".into()])),
        OvsPortKind::System {} => {}
        OvsPortKind::Patch { peer } => a.extend(set_if(vec![
            "type=patch".into(),
            format!("options:peer={}", peer.as_str()),
        ])),
        OvsPortKind::Vxlan { remote_ip, key } => {
            let mut e = vec![
                "type=vxlan".to_string(),
                format!("options:remote_ip={remote_ip}"),
            ];
            if let Some(k) = key {
                if *k > 16_777_215 {
                    return Err(OpError::refused("VXLAN key must be 0-16777215"));
                }
                e.push(format!("options:key={k}"));
            }
            a.extend(set_if(e));
        }
        OvsPortKind::Gre { remote_ip } => a.extend(set_if(vec![
            "type=gre".into(),
            format!("options:remote_ip={remote_ip}"),
        ])),
        OvsPortKind::Geneve { remote_ip } => a.extend(set_if(vec![
            "type=geneve".into(),
            format!("options:remote_ip={remote_ip}"),
        ])),
    }
    a.extend(["--", "set", "port", p].map(String::from));
    a.push(format!("{MARK}=1"));
    let args: Vec<&str> = a.iter().map(String::as_str).collect();
    vsctl(ctx, &args)?;
    if let Some(t) = tag {
        vsctl(ctx, &["set", "port", p, &format!("tag={t}")])?;
    }
    if !trunks.is_empty() {
        port_set_trunks(ctx, port, trunks)?;
    }
    Ok(serde_json::Value::Null)
}

fn mine_port(ctx: &Ctx, port: &OvsName) -> Result<(), OpError> {
    if !ctx.enforce {
        return Ok(());
    }
    let br = vsctl(ctx, &["port-to-br", port.as_str()])?;
    let br = OvsName::new(br.trim()).map_err(|e| OpError::refused(e.to_string()))?;
    mine_bridge(ctx, &br)?;
    if !marked(ctx, "port", port.as_str())? {
        return Err(OpError::refused(format!(
            "port {} is not one Horcrux made (no {MARK})",
            port.as_str()
        )));
    }
    Ok(())
}

pub fn port_delete(ctx: &Ctx, bridge: &OvsName, port: &OvsName) -> OpResult {
    mine_bridge(ctx, bridge)?;
    if ctx.enforce {
        let ports = vsctl(ctx, &["list-ports", bridge.as_str()])?;
        if !ports.lines().any(|l| l.trim() == port.as_str()) {
            return Ok(serde_json::Value::Null);
        }
        if !marked(ctx, "port", port.as_str())? {
            return Err(OpError::refused(format!(
                "port {} is not one Horcrux made",
                port.as_str()
            )));
        }
    }
    tolerate(
        vsctl(ctx, &["del-port", bridge.as_str(), port.as_str()]),
        &["no port named"],
    )?;
    Ok(serde_json::Value::Null)
}

pub fn port_set_tag(ctx: &Ctx, port: &OvsName, tag: u16) -> OpResult {
    mine_port(ctx, port)?;
    vsctl(ctx, &["set", "port", port.as_str(), &format!("tag={tag}")])?;
    Ok(serde_json::Value::Null)
}

pub fn port_set_trunks(ctx: &Ctx, port: &OvsName, trunks: &[u16]) -> OpResult {
    mine_port(ctx, port)?;
    let t: Vec<String> = trunks.iter().map(|v| v.to_string()).collect();
    vsctl(
        ctx,
        &[
            "set",
            "port",
            port.as_str(),
            &format!("trunks=[{}]", t.join(",")),
        ],
    )?;
    Ok(serde_json::Value::Null)
}

/// `ovs-ofctl` with the newest OpenFlow version the bridge speaks (as the API did).
fn of_args(ctx: &Ctx, cmd: &str, bridge: &OvsName, flow: Option<&str>) -> Vec<String> {
    let mut a = vec![];
    if let Ok(t) = vsctl(ctx, &["get", "bridge", bridge.as_str(), "protocols"]) {
        let newest = t
            .trim()
            .trim_matches(|c| c == '[' || c == ']')
            .split(',')
            .map(|p| p.trim().trim_matches('"'))
            .filter(|p| {
                p.len() > 8
                    && p.starts_with("OpenFlow")
                    && p[8..].chars().all(|c| c.is_ascii_digit())
            })
            .max_by_key(|p| p[8..].parse::<u32>().unwrap_or(0))
            .map(str::to_string);
        if let Some(v) = newest {
            a.push("-O".into());
            a.push(v);
        }
    }
    a.push(cmd.into());
    a.push(bridge.as_str().into());
    a.extend(flow.map(str::to_string));
    a
}

pub fn flow_add(
    ctx: &Ctx,
    bridge: &OvsName,
    table: u8,
    priority: u16,
    matches: &[(OvsField, OvsToken)],
    actions: &[OvsToken],
) -> OpResult {
    mine_bridge(ctx, bridge)?;
    let mut f = format!("table={table},priority={priority}");
    for (k, v) in matches {
        f.push_str(&format!(",{}={}", k.as_str(), v.as_str()));
    }
    let acts: Vec<&str> = actions.iter().map(|a| a.as_str()).collect();
    f.push_str(&format!(",actions={}", acts.join(",")));
    let a = of_args(ctx, "add-flow", bridge, Some(&f));
    let args: Vec<&str> = a.iter().map(String::as_str).collect();
    ofctl(ctx, &args)?;
    Ok(serde_json::Value::Null)
}

pub fn flows_delete(ctx: &Ctx, bridge: &OvsName) -> OpResult {
    mine_bridge(ctx, bridge)?;
    let a = of_args(ctx, "del-flows", bridge, None);
    let args: Vec<&str> = a.iter().map(String::as_str).collect();
    ofctl(ctx, &args)?;
    Ok(serde_json::Value::Null)
}

pub fn query(ctx: &Ctx, q: &OvsWhat) -> OpResult {
    let text = match q {
        OvsWhat::Version {} => vsctl(ctx, &["--version"])?,
        OvsWhat::ListBridges {} => vsctl(ctx, &["list-br"])?,
        OvsWhat::ListPorts { bridge } => {
            allowed(ctx, bridge)?;
            vsctl(ctx, &["list-ports", bridge.as_str()])?
        }
        OvsWhat::BridgeInfo { bridge } => {
            allowed(ctx, bridge)?;
            vsctl(ctx, &["list", "bridge", bridge.as_str()])?
        }
        OvsWhat::DumpFlows { bridge } => {
            allowed(ctx, bridge)?;
            let a = of_args(ctx, "dump-flows", bridge, None);
            let args: Vec<&str> = a.iter().map(String::as_str).collect();
            ofctl(ctx, &args)?
        }
    };
    Ok(json!({"text": text}))
}
