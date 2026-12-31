//! Family 2, network: bridges, ports, links, routes, nftables.
//!
//! Every operation is one verb on named things, never an argument list from the caller:
//! * interface names are validated types; what is changed by name must be the right kind of link, read from sysfs
//!   (a bridge, a VLAN or VXLAN link, a tap: never a physical NIC, a loopback or a veth that belongs to a container runtime);
//! * a port is only added to a bridge that is a bridge, and only a port that is not itself a bridge;
//! * nftables: only tables the policy lists, only the typed commands of `proto::NftCmd`, whose rule text has no statement separator.
use super::{Ctx, OpError, OpResult};
use crate::policy::glob_match;
use crate::proto::{IfName, ModuleName, NftCmd, NftScript, VlanProtocol};
use std::net::IpAddr;
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    Bridge,
    Vlan,
    Vxlan,
    Tap,
    /// anything else: physical NIC, loopback, veth, bond, ...
    Other,
}

pub(super) fn kind(ctx: &Ctx, name: &str) -> Option<LinkKind> {
    let dir = ctx.net.sys_class_net.join(name);
    if !dir.exists() {
        return None;
    }
    if dir.join("bridge").is_dir() {
        return Some(LinkKind::Bridge);
    }
    if dir.join("tun_flags").exists() {
        return Some(LinkKind::Tap);
    }
    let uevent = std::fs::read_to_string(dir.join("uevent")).unwrap_or_default();
    Some(
        match uevent.lines().find_map(|l| l.strip_prefix("DEVTYPE=")) {
            Some("vlan") => LinkKind::Vlan,
            Some("vxlan") => LinkKind::Vxlan,
            _ => LinkKind::Other,
        },
    )
}

fn exact(ctx: &Ctx, what: &str, name: &IfName, ok: &[LinkKind]) -> Result<LinkKind, OpError> {
    if !ctx.enforce {
        // a root API that runs the operations itself did these edits by name before: the kernel is the judge
        return Ok(kind(ctx, name.as_str()).unwrap_or(LinkKind::Other));
    }
    match kind(ctx, name.as_str()) {
        None => Err(OpError::failed(format!("{what}: {} does not exist", name.as_str()))),
        Some(k) if ok.contains(&k) => Ok(k),
        Some(_) => Err(OpError::refused(format!(
            "{what}: {} is not a link Horcrux manages here (only bridges, VLAN and VXLAN links and taps are changed by name)",
            name.as_str()
        ))),
    }
}

fn ip(ctx: &Ctx, args: &[&str]) -> Result<(), OpError> {
    super::tap::TapEnv::run(&ctx.net.ip, args).map_err(OpError::failed)
}

/// `Err` text contains one of these = the state is already what was asked for. Only for the daemon: a root API in direct mode
/// keeps the answer of the tool as it was.
fn tolerate(ctx: &Ctx, r: Result<(), OpError>, ok_texts: &[&str]) -> Result<(), OpError> {
    match r {
        Err(e) if ctx.enforce && ok_texts.iter().any(|t| e.msg.contains(t)) => Ok(()),
        other => other,
    }
}

pub fn bridge_create(ctx: &Ctx, name: &IfName, vlan_filtering: bool, up: bool) -> OpResult {
    if let Some(k) = kind(ctx, name.as_str()).filter(|_| ctx.enforce) {
        if k != LinkKind::Bridge {
            return Err(OpError::refused(format!(
                "{} exists and is not a bridge",
                name.as_str()
            )));
        }
    }
    tolerate(
        ctx,
        ip(
            ctx,
            &["link", "add", "name", name.as_str(), "type", "bridge"],
        ),
        &["File exists"],
    )?;
    if vlan_filtering {
        ip(
            ctx,
            &[
                "link",
                "set",
                "dev",
                name.as_str(),
                "type",
                "bridge",
                "vlan_filtering",
                "1",
            ],
        )?;
    }
    if up {
        ip(ctx, &["link", "set", "dev", name.as_str(), "up"])?;
    }
    Ok(serde_json::Value::Null)
}

pub fn link_delete(ctx: &Ctx, name: &IfName) -> OpResult {
    if ctx.enforce && kind(ctx, name.as_str()).is_none() {
        return Ok(serde_json::Value::Null); // gone already
    }
    exact(
        ctx,
        "delete",
        name,
        &[
            LinkKind::Bridge,
            LinkKind::Vlan,
            LinkKind::Vxlan,
            LinkKind::Tap,
        ],
    )?;
    tolerate(
        ctx,
        ip(ctx, &["link", "delete", name.as_str()]),
        &["Cannot find device"],
    )?;
    Ok(serde_json::Value::Null)
}

pub fn link_set_state(ctx: &Ctx, name: &IfName, up: bool) -> OpResult {
    exact(
        ctx,
        "set state",
        name,
        &[
            LinkKind::Bridge,
            LinkKind::Vlan,
            LinkKind::Vxlan,
            LinkKind::Tap,
        ],
    )?;
    ip(
        ctx,
        &[
            "link",
            "set",
            "dev",
            name.as_str(),
            if up { "up" } else { "down" },
        ],
    )?;
    Ok(serde_json::Value::Null)
}

pub fn bridge_port_add(ctx: &Ctx, bridge: &IfName, port: &IfName) -> OpResult {
    exact(ctx, "add port", bridge, &[LinkKind::Bridge])?;
    match kind(ctx, port.as_str()).filter(|_| ctx.enforce) {
        None if !ctx.enforce => {}
        None => {
            return Err(OpError::failed(format!(
                "add port: {} does not exist",
                port.as_str()
            )))
        }
        Some(LinkKind::Bridge) => return Err(OpError::refused("a bridge cannot be a port")),
        Some(_) => {}
    }
    if bridge == port {
        return Err(OpError::refused("a bridge cannot be its own port"));
    }
    ip(
        ctx,
        &[
            "link",
            "set",
            "dev",
            port.as_str(),
            "master",
            bridge.as_str(),
        ],
    )?;
    Ok(serde_json::Value::Null)
}

pub fn bridge_port_remove(ctx: &Ctx, port: &IfName) -> OpResult {
    if ctx.enforce && kind(ctx, port.as_str()).is_none() {
        return Err(OpError::failed(format!(
            "remove port: {} does not exist",
            port.as_str()
        )));
    }
    if ctx.enforce
        && !ctx
            .net
            .sys_class_net
            .join(port.as_str())
            .join("master")
            .exists()
    {
        return Err(OpError::refused(format!(
            "{} is not a bridge port",
            port.as_str()
        )));
    }
    ip(ctx, &["link", "set", "dev", port.as_str(), "nomaster"])?;
    Ok(serde_json::Value::Null)
}

pub fn bridge_vlan_filtering(ctx: &Ctx, bridge: &IfName, on: bool) -> OpResult {
    exact(ctx, "vlan filtering", bridge, &[LinkKind::Bridge])?;
    ip(
        ctx,
        &[
            "link",
            "set",
            "dev",
            bridge.as_str(),
            "type",
            "bridge",
            "vlan_filtering",
            if on { "1" } else { "0" },
        ],
    )?;
    Ok(serde_json::Value::Null)
}

pub fn vlan_create(
    ctx: &Ctx,
    parent: &IfName,
    id: u16,
    name: &IfName,
    protocol: VlanProtocol,
) -> OpResult {
    if ctx.enforce && kind(ctx, parent.as_str()).is_none() {
        return Err(OpError::failed(format!(
            "vlan: parent {} does not exist",
            parent.as_str()
        )));
    }
    if let Some(k) = kind(ctx, name.as_str()).filter(|_| ctx.enforce) {
        if k != LinkKind::Vlan {
            return Err(OpError::refused(format!(
                "{} exists and is not a VLAN link",
                name.as_str()
            )));
        }
    }
    if ctx.enforce
        && matches!(
            kind(ctx, parent.as_str()),
            Some(LinkKind::Vxlan | LinkKind::Tap)
        )
    {
        return Err(OpError::refused(
            "vlan: a VLAN link cannot ride on a VXLAN link or a tap",
        ));
    }
    let id = id.to_string();
    let mut args = vec![
        "link",
        "add",
        "link",
        parent.as_str(),
        "name",
        name.as_str(),
        "type",
        "vlan",
    ];
    if protocol == VlanProtocol::Dot1ad {
        args.extend(["protocol", "802.1ad"]);
    }
    args.extend(["id", &id]);
    tolerate(ctx, ip(ctx, &args), &["File exists"])?;
    ip(ctx, &["link", "set", "dev", name.as_str(), "up"])?;
    Ok(serde_json::Value::Null)
}

pub fn route_default_set(ctx: &Ctx, via: &IpAddr, dev: &IfName) -> OpResult {
    if kind(ctx, dev.as_str()).is_none() {
        return Err(OpError::failed(format!(
            "route: {} does not exist",
            dev.as_str()
        )));
    }
    let v = via.to_string();
    let fam = if via.is_ipv6() { "-6" } else { "-4" };
    ip(
        ctx,
        &[
            fam,
            "route",
            "replace",
            "default",
            "via",
            &v,
            "dev",
            dev.as_str(),
        ],
    )?;
    Ok(serde_json::Value::Null)
}

pub(super) fn table_allowed(ctx: &Ctx, t: &str) -> bool {
    !ctx.enforce || ctx.policy.nft_tables.iter().any(|g| glob_match(g, t))
}

pub fn nft(ctx: &Ctx, cmd: &NftCmd) -> OpResult {
    let t = cmd.table().as_str();
    if !table_allowed(ctx, t) {
        return Err(OpError::refused(format!(
            "nftables table {t} is not one the policy lets Horcrux change"
        )));
    }
    let argv = cmd.argv();
    let out = Command::new(&ctx.net.nft[0])
        .args(&ctx.net.nft[1..])
        .args(&argv)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| OpError::failed(format!("{}: {e}", ctx.net.nft[0])))?;
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if !out.status.success() {
        // the caller sees nft's own words, as it did when it ran nft itself ("exists" is how it tolerates a repeated add)
        return Err(OpError::failed(format!("nft {}: {stderr}", argv.join(" "))));
    }
    if matches!(cmd, NftCmd::ListChain { .. } | NftCmd::ListTable { .. }) {
        return Ok(serde_json::json!({"text": String::from_utf8_lossy(&out.stdout)}));
    }
    Ok(serde_json::Value::Null)
}

/// A whole ruleset (`nft -f -`, or `-c -f -` for a dry run). Every table it names must be on the policy's list.
pub fn nft_ruleset(ctx: &Ctx, script: &NftScript, check_only: bool) -> OpResult {
    for (_, t) in script.tables() {
        if !table_allowed(ctx, &t) {
            return Err(OpError::refused(format!(
                "nftables table {t} is not one the policy lets Horcrux change"
            )));
        }
    }
    nft_feed(ctx, script.as_str(), check_only)
}

/// Feed a script the caller has already checked (tables against the policy) to `nft -f -`.
pub(super) fn nft_feed(ctx: &Ctx, script: &str, check_only: bool) -> OpResult {
    use std::io::Write;
    let mut c = Command::new(&ctx.net.nft[0]);
    c.args(&ctx.net.nft[1..]);
    if check_only {
        c.arg("-c");
    }
    let mut child = c
        .args(["-f", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| OpError::failed(format!("{}: {e}", ctx.net.nft[0])))?;
    if let Some(mut si) = child.stdin.take() {
        // A tool that ends before it has read the script (it refused its arguments, or is not nft at all) closes the pipe: the write
        // then fails with EPIPE, a race with its exit. Its own exit status and message say what happened, not "Broken pipe".
        match si.write_all(script.as_bytes()) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => {}
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(OpError::failed(format!("writing the ruleset to nft: {e}")));
            }
        }
    }
    let out = child
        .wait_with_output()
        .map_err(|e| OpError::failed(e.to_string()))?;
    if !out.status.success() {
        let e = String::from_utf8_lossy(&out.stderr);
        return Err(OpError::failed(
            e.trim().chars().take(2000).collect::<String>(),
        ));
    }
    Ok(serde_json::Value::Null)
}

/// Load one kernel module of the policy's list.
pub fn module_load(ctx: &Ctx, name: &ModuleName) -> OpResult {
    if ctx.enforce && !ctx.policy.modules.iter().any(|m| m == name.as_str()) {
        return Err(OpError::refused(format!(
            "kernel module {} is not on the policy's list",
            name.as_str()
        )));
    }
    let out = Command::new(&ctx.net.modprobe[0])
        .args(&ctx.net.modprobe[1..])
        .args(["-q", "--", name.as_str()])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| OpError::failed(format!("{}: {e}", ctx.net.modprobe[0])))?;
    if !out.status.success() {
        return Err(OpError::failed(format!(
            "modprobe {}: {}",
            name.as_str(),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(serde_json::Value::Null)
}

pub fn address(
    ctx: &Ctx,
    dev: &IfName,
    addr: IpAddr,
    prefix: u8,
    add: bool,
    nodad: bool,
) -> OpResult {
    if prefix > if addr.is_ipv4() { 32 } else { 128 } || (nodad && (!add || addr.is_ipv4())) {
        return Err(OpError::refused("invalid address prefix or nodad"));
    }
    let cidr = format!("{addr}/{prefix}");
    let pair = format!("{} {cidr}", dev.as_str());
    if ctx.enforce
        && !ctx.policy.interface_addresses.contains(&pair)
        && !super::sdn::own_bridge(ctx, dev)
    {
        return Err(OpError::refused("interface address absent from policy"));
    }
    let mut args = vec![
        "addr",
        if add { "add" } else { "del" },
        &cidr,
        "dev",
        dev.as_str(),
    ];
    if nodad {
        args.push("nodad");
    }
    ip(ctx, &args)?;
    Ok(serde_json::Value::Null)
}

pub fn port_vlans(
    ctx: &Ctx,
    port: &IfName,
    first: u16,
    last: u16,
    add: bool,
    local: bool,
) -> OpResult {
    if !(1..=4094).contains(&first) || !(first..=4094).contains(&last) {
        return Err(OpError::refused("invalid VLAN range"));
    }
    if ctx.enforce {
        if local {
            exact(ctx, "self VLAN", port, &[LinkKind::Bridge])?;
        } else if !ctx
            .net
            .sys_class_net
            .join(port.as_str())
            .join("brport")
            .is_dir()
        {
            return Err(OpError::refused("not a bridge port"));
        }
    }
    let range = if first == last {
        first.to_string()
    } else {
        format!("{first}-{last}")
    };
    let mut args = vec![
        "vlan",
        if add { "add" } else { "del" },
        "dev",
        port.as_str(),
        "vid",
        &range,
    ];
    if local {
        args.push("self");
    }
    super::tap::TapEnv::run(&ctx.net.bridge, &args).map_err(OpError::failed)?;
    Ok(serde_json::Value::Null)
}

/// A bond of the host network page. The daemon does not create bonds (a bond takes over physical NICs, which no bridge or tap
/// operation touches): only a root API that runs the operations itself does, as it did before.
pub fn bond_create(
    ctx: &Ctx,
    name: &IfName,
    mode: crate::proto::BondMode,
    miimon: u32,
    hash: Option<crate::proto::HashPolicy>,
) -> OpResult {
    if ctx.enforce {
        return Err(OpError::refused(
            "bond creation is not available through the helper daemon",
        ));
    }
    if !(1..=60000).contains(&miimon) {
        return Err(OpError::refused("bond miimon is 1-60000 ms"));
    }
    let miimon = miimon.to_string();
    let mut args = vec![
        "link",
        "add",
        "name",
        name.as_str(),
        "type",
        "bond",
        "mode",
        mode.as_str(),
        "miimon",
        &miimon,
    ];
    if let Some(h) = hash {
        args.extend(["xmit_hash_policy", h.as_str()]);
    }
    ip(ctx, &args)?;
    Ok(serde_json::Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::tap::TapEnv;
    use crate::policy::Policy;
    use crate::proto::{NftCmd, NftFamily};

    /// A fake sysfs and stand-in `ip`/`nft` that log their argv.
    fn lab() -> (tempfile::TempDir, Ctx) {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        std::fs::create_dir(r.join("net")).unwrap();
        // shell builtins only (${0##*/}, ${0%/*}): a fork that is refused must not turn into an empty program name (run 70257)
        // nft gets the ruleset on stdin: the fake reads it to the end (builtin `read`), or it exits first and the helper's write
        // fails with EPIPE (a race that showed once the fake stopped forking basename/dirname)
        let script = "#!/bin/sh\nn=${0##*/}\nd=${0%/*}\necho \"$n $*\" >> \"$d/calls\"\n[ \"$n\" = nft ] && while IFS= read -r _; do :; done\nexit 0\n";
        for n in ["ip", "nft", "bridge", "tc", "modprobe"] {
            std::fs::write(r.join(n), script).unwrap();
            std::fs::set_permissions(
                r.join(n),
                std::os::unix::fs::PermissionsExt::from_mode(0o755),
            )
            .unwrap();
        }
        let mut ctx = Ctx::new(Policy::builtin());
        // run through `sh`: executing a script file written a moment ago races with other test threads' forks (ETXTBSY)
        let tool = |n: &str| vec!["sh".to_string(), r.join(n).to_string_lossy().to_string()];
        ctx.net = TapEnv {
            sys_class_net: r.join("net"),
            ip: tool("ip"),
            bridge: tool("bridge"),
            tc: tool("tc"),
            nft: tool("nft"),
            modprobe: tool("modprobe"),
            proc_sys: r.join("proc_sys"),
        };
        (d, ctx)
    }

    fn dev(d: &tempfile::TempDir, name: &str, how: &str) {
        let p = d.path().join("net").join(name);
        std::fs::create_dir_all(&p).unwrap();
        match how {
            "bridge" => std::fs::create_dir_all(p.join("bridge")).unwrap(),
            "tap" => std::fs::write(p.join("tun_flags"), "0x1002").unwrap(),
            "vlan" => std::fs::write(p.join("uevent"), "DEVTYPE=vlan\n").unwrap(),
            _ => std::fs::write(p.join("uevent"), "INTERFACE=x\n").unwrap(),
        }
    }

    fn calls(d: &tempfile::TempDir) -> String {
        std::fs::read_to_string(d.path().join("calls")).unwrap_or_default()
    }

    fn n(s: &str) -> IfName {
        IfName::new(s).unwrap()
    }

    /// A stand-in `nft` that never reads its stdin. The helper writes the ruleset to the pipe while the stand-in exits: sometimes
    /// the write wins, sometimes the pipe is already closed (EPIPE). The result must not depend on that (run 71084).
    #[test]
    fn a_tool_that_ends_without_reading_the_ruleset_gives_its_own_answer() {
        let (d, mut ctx) = lab();
        ctx.enforce = true;
        let ok = NftScript::new("table bridge hx_policy\ndelete table bridge hx_policy\n").unwrap();
        let nft = d.path().join("nft");
        for (script, want) in [
            ("exit 0\n", None),
            (
                "echo 'Error: syntax error, unexpected end' >&2\nexit 1\n",
                Some("syntax error, unexpected end"),
            ),
        ] {
            std::fs::write(&nft, script).unwrap();
            for i in 0..300 {
                let r = nft_ruleset(&ctx, &ok, i % 2 == 0);
                match want {
                    None => assert!(r.is_ok(), "run {i}: {:?}", r.err()),
                    Some(w) => {
                        let e = r.expect_err("nft failed").msg;
                        assert!(e.contains(w), "run {i}: {e}");
                    }
                }
            }
        }
    }

    #[test]
    fn rulesets_only_for_listed_tables_and_modules_only_from_the_list() {
        let (d, mut ctx) = lab();
        ctx.enforce = true;
        let ok = NftScript::new("table bridge hx_policy\ndelete table bridge hx_policy\ntable bridge hx_policy {\n chain a { type filter hook forward priority 0; policy drop; }\n}\n").unwrap();
        let r = nft_ruleset(&ctx, &ok, true);
        assert!(r.is_ok(), "{:?}", r.err());
        let r = nft_ruleset(&ctx, &ok, false);
        assert!(r.is_ok(), "{:?}", r.err());
        let c = calls(&d);
        assert!(c.contains("nft -c -f -") && c.contains("nft -f -"), "{c}");
        let foreign = NftScript::new("table inet fw4 {\n}\n").unwrap();
        assert_eq!(
            nft_ruleset(&ctx, &foreign, false).err().unwrap().code,
            crate::proto::Code::Refused
        );
        let mixed = NftScript::new("table bridge hx_policy\ntable inet fw4\n").unwrap();
        assert!(nft_ruleset(&ctx, &mixed, false).is_err());
        assert!(module_load(&ctx, &ModuleName::new("vhost_vsock").unwrap()).is_ok());
        assert!(calls(&d).contains("modprobe -q -- vhost_vsock"));
        let before = calls(&d);
        assert_eq!(
            module_load(&ctx, &ModuleName::new("nf_tables").unwrap())
                .err()
                .unwrap()
                .code,
            crate::proto::Code::Refused
        );
        assert_eq!(before, calls(&d), "a refused module is not loaded");
    }

    #[test]
    fn only_managed_links_are_changed_by_name() {
        let (d, ctx) = lab();
        dev(&d, "vmbr0", "bridge");
        dev(&d, "tap1", "tap");
        dev(&d, "vlan5", "vlan");
        dev(&d, "eth0", "nic");
        for good in ["vmbr0", "tap1", "vlan5"] {
            assert!(link_set_state(&ctx, &n(good), false).is_ok(), "{good}");
            assert!(link_delete(&ctx, &n(good)).is_ok(), "{good}");
        }
        assert_eq!(
            link_set_state(&ctx, &n("eth0"), false).err().unwrap().code,
            crate::proto::Code::Refused
        );
        assert_eq!(
            link_delete(&ctx, &n("eth0")).err().unwrap().code,
            crate::proto::Code::Refused
        );
        assert!(!calls(&d).contains("eth0"), "{}", calls(&d));
        // a link that is not there is "gone already" for delete
        assert!(link_delete(&ctx, &n("nothere")).is_ok());
    }

    #[test]
    fn ports_go_to_bridges_only() {
        let (d, ctx) = lab();
        dev(&d, "vmbr0", "bridge");
        dev(&d, "vmbr1", "bridge");
        dev(&d, "eth0", "nic");
        bridge_port_add(&ctx, &n("vmbr0"), &n("eth0"))
            .map_err(|e| e.msg)
            .unwrap();
        assert!(
            bridge_port_add(&ctx, &n("eth0"), &n("vmbr0")).is_err(),
            "eth0 is no bridge"
        );
        assert!(
            bridge_port_add(&ctx, &n("vmbr0"), &n("vmbr1")).is_err(),
            "a bridge is no port"
        );
        assert!(bridge_port_add(&ctx, &n("vmbr0"), &n("vmbr0")).is_err());
        assert!(bridge_port_add(&ctx, &n("vmbr0"), &n("nothere")).is_err());
        assert!(bridge_port_remove(&ctx, &n("eth0")).is_err(), "no master");
        std::fs::create_dir(d.path().join("net/eth0/master")).unwrap();
        assert!(bridge_port_remove(&ctx, &n("eth0")).is_ok());
        assert!(calls(&d).contains("ip link set dev eth0 nomaster"));
    }

    #[test]
    fn creating_over_a_physical_nic_is_refused() {
        let (d, ctx) = lab();
        dev(&d, "eth0", "nic");
        assert!(bridge_create(&ctx, &n("eth0"), false, true).is_err());
        assert!(vlan_create(&ctx, &n("eth0"), 5, &n("eth0"), VlanProtocol::Dot1q).is_err());
        assert!(bridge_create(&ctx, &n("vmbr9"), true, true).is_ok());
        let c = calls(&d);
        assert!(
            c.contains("ip link add name vmbr9 type bridge")
                && c.contains("vlan_filtering 1")
                && c.contains("link set dev vmbr9 up"),
            "{c}"
        );
    }

    #[test]
    fn nft_only_in_the_policys_tables() {
        let (d, ctx) = lab();
        let t = |name: &str| NftCmd::AddTable {
            family: NftFamily::Inet,
            table: crate::proto::NftTable::new(name).unwrap(),
        };
        assert!(nft(&ctx, &t("horcrux")).is_ok());
        assert!(nft(&ctx, &t("horcrux_sdn")).is_ok());
        for other in ["filter", "hx_netvm", "kube-proxy", "docker", "inet"] {
            assert_eq!(
                nft(&ctx, &t(other)).err().unwrap().code,
                crate::proto::Code::Refused,
                "{other}"
            );
        }
        assert_eq!(calls(&d).lines().count(), 2, "{}", calls(&d));
    }

    #[test]
    fn routes_need_an_existing_device() {
        let (d, ctx) = lab();
        dev(&d, "vmbr0", "bridge");
        let via: IpAddr = "192.0.2.1".parse().unwrap();
        assert!(route_default_set(&ctx, &via, &n("vmbr0")).is_ok());
        assert!(route_default_set(&ctx, &via, &n("nothere")).is_err());
        assert!(calls(&d).contains("-4 route replace default via 192.0.2.1 dev vmbr0"));
    }
}
