//! Taps of a VM: created for the VM's account, enslaved to an existing bridge, rate-limited, removed.
//! The tap's name is derived here from the VM id and NIC index; the request never carries one.
use super::{Ctx, OpError, OpResult};
use crate::proto::{IfName, VmId};
use std::path::PathBuf;
use std::process::Command;

/// Where the network tools and sysfs are; production uses [`TapEnv::system`], unit tests of horcrux-vm use stand-ins.
#[derive(Debug, Clone)]
pub struct TapEnv {
    pub sys_class_net: PathBuf,
    /// argv prefixes that run `ip`, `bridge`, `tc`
    pub ip: Vec<String>,
    pub bridge: Vec<String>,
    pub tc: Vec<String>,
    /// argv prefix that runs `nft`
    pub nft: Vec<String>,
    /// argv prefix that runs `modprobe`
    pub modprobe: Vec<String>,
    /// `/proc/sys` (the SDN bridges' `disable_ipv6`, `net/ipv4/ip_forward`)
    pub proc_sys: PathBuf,
}

impl TapEnv {
    pub fn system() -> TapEnv {
        TapEnv {
            sys_class_net: "/sys/class/net".into(),
            ip: vec!["ip".into()],
            bridge: vec!["bridge".into()],
            tc: vec!["tc".into()],
            nft: vec!["nft".into()],
            modprobe: vec!["modprobe".into()],
            proc_sys: "/proc/sys".into(),
        }
    }

    pub(super) fn run(tool: &[String], args: &[&str]) -> Result<(), String> {
        let out = Command::new(&tool[0])
            .args(&tool[1..])
            .args(args)
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| format!("{}: {e}", tool[0]))?;
        if out.status.success() {
            Ok(())
        } else {
            let mut argv: Vec<&str> = tool[1..].iter().map(String::as_str).collect();
            argv.extend_from_slice(args);
            Err(format!(
                "{} {}: {}",
                tool[0],
                argv.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            ))
        }
    }

    pub fn exists(&self, ifname: &str) -> bool {
        self.sys_class_net.join(ifname).exists()
    }

    /// Whether the host has a Linux bridge called `name`, and whether it filters VLANs.
    pub fn bridge_vlan_aware(&self, name: &str) -> Option<bool> {
        if !horcrux_common::valid_ifname(name) {
            return None;
        }
        let dir = self.sys_class_net.join(name);
        if !dir.join("bridge").is_dir() {
            return None;
        }
        Some(
            std::fs::read_to_string(dir.join("bridge/vlan_filtering"))
                .map(|s| s.trim() == "1")
                .unwrap_or(false),
        )
    }

    /// Cap `tap` at `mbps` both ways (token bucket out, policer in).
    pub fn limit_rate(&self, tap: &str, mbps: u32) -> Result<(), String> {
        let rate = format!("{mbps}mbit");
        let burst = format!("{}", (u64::from(mbps) * 125_000 / 100).max(32_768));
        Self::run(
            &self.tc,
            &[
                "qdisc", "replace", "dev", tap, "root", "tbf", "rate", &rate, "burst", &burst,
                "latency", "50ms",
            ],
        )?;
        Self::run(
            &self.tc,
            &["qdisc", "replace", "dev", tap, "handle", "ffff:", "ingress"],
        )?;
        Self::run(
            &self.tc,
            &[
                "filter", "replace", "dev", tap, "parent", "ffff:", "protocol", "all", "prio", "1",
                "u32", "match", "u32", "0", "0", "police", "rate", &rate, "burst", &burst, "drop",
                "flowid", ":1",
            ],
        )
    }

    /// The whole of "create the tap of one NIC". `owner` = (uid, gid) of the VM's account when it is isolated.
    pub fn create_tap(
        &self,
        tap: &str,
        bridge: &str,
        vlan: Option<u16>,
        rate_mbps: Option<u32>,
        queues: Option<u8>,
        owner: Option<(u32, u32)>,
    ) -> Result<(), String> {
        let vlan_aware = self
            .bridge_vlan_aware(bridge)
            .ok_or_else(|| format!("bridge {bridge} does not exist on this host"))?;
        if vlan.is_some() && !vlan_aware {
            return Err(format!(
                "VLAN tag set but bridge {bridge} is not VLAN-aware (vlan_filtering is off)"
            ));
        }
        // A tap left by a QEMU that died on its own: start from a clean one.
        if self.exists(tap) {
            let _ = Self::run(&self.ip, &["link", "del", tap]);
        }
        let (u, g);
        let mut add: Vec<&str> = vec!["tuntap", "add", "dev", tap, "mode", "tap"];
        if let Some((uid, gid)) = owner {
            u = uid.to_string();
            g = gid.to_string();
            add.extend(["user", &u, "group", &g]);
        }
        if queues.is_some() {
            // a multiqueue tap: QEMU opens it once per queue pair (`queues=N`)
            add.push("multi_queue");
        }
        Self::run(&self.ip, &add)?;
        Self::run(&self.ip, &["link", "set", tap, "master", bridge])?;
        if let Some(vid) = vlan {
            let vid = vid.to_string();
            let _ = Self::run(&self.bridge, &["vlan", "del", "dev", tap, "vid", "1"]);
            Self::run(
                &self.bridge,
                &["vlan", "add", "dev", tap, "vid", &vid, "pvid", "untagged"],
            )?;
        }
        Self::run(&self.ip, &["link", "set", tap, "up"])?;
        if let Some(m) = rate_mbps {
            self.limit_rate(tap, m)?;
        }
        Ok(())
    }

    pub fn remove_tap(&self, tap: &str) -> Result<(), String> {
        if self.exists(tap) {
            Self::run(&self.ip, &["link", "del", tap])?;
        }
        Ok(())
    }
}

pub fn create(
    ctx: &Ctx,
    vm: &VmId,
    index: u8,
    bridge: &IfName,
    vlan: Option<u16>,
    rate: Option<u32>,
    queues: Option<u8>,
) -> OpResult {
    let tap = horcrux_common::vm_tap_name(vm.as_str(), index as usize);
    // Isolated VM: the tap belongs to its account (the kernel only lets that be set at creation).
    let owner = if horcrux_isolate::enabled() && !isolation_off() {
        horcrux_isolate::account_for(vm.as_str())
            .ok()
            .map(|a| (a.uid, a.gid))
    } else {
        None
    };
    ctx.net
        .create_tap(&tap, bridge.as_str(), vlan, rate, queues, owner)
        .map_err(OpError::failed)?;
    Ok(serde_json::json!({"tap": tap}))
}

fn isolation_off() -> bool {
    matches!(
        std::env::var("HORCRUX_VM_ISOLATION").as_deref(),
        Ok("off") | Ok("0") | Ok("false") | Ok("no")
    )
}

pub fn remove_all(ctx: &Ctx, vm: &VmId) -> OpResult {
    let mut removed = Vec::new();
    for i in 0..horcrux_common::MAX_VM_NICS {
        let tap = horcrux_common::vm_tap_name(vm.as_str(), i);
        if ctx.net.exists(&tap) {
            ctx.net.remove_tap(&tap).map_err(OpError::failed)?;
            removed.push(tap);
        }
    }
    Ok(serde_json::json!({"removed": removed}))
}
