//! Zone bridges and the net VM's ports. Names are a contract with the domains and policy lanes (../occlumency-shared/netvm.md).

use std::process::Command;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ZoneError {
    #[error("invalid zone id {0:?}: must match ^[a-z][a-z0-9-]{{0,10}}$ and not be \"none\"")]
    Invalid(String),
    #[error("command failed: {0}")]
    Command(String),
}

/// `^[a-z][a-z0-9-]{0,10}$`, and `none` is the domains lane's word for "no NIC", never a zone.
pub fn valid_zone(z: &str) -> bool {
    let b = z.as_bytes();
    !b.is_empty()
        && b.len() <= 11
        && z != "none"
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

pub fn zone_bridge(zone: &str) -> Result<String, ZoneError> {
    if !valid_zone(zone) {
        return Err(ZoneError::Invalid(zone.into()));
    }
    Ok(format!("hxz-{zone}"))
}

/// The net VM's tap on a zone's bridge.
pub fn netvm_port(zone: &str) -> Result<String, ZoneError> {
    if !valid_zone(zone) {
        return Err(ZoneError::Invalid(zone.into()));
    }
    Ok(format!("hxn-{zone}"))
}

/// MAC of the net VM's port for the zone at 1-based position `index` in the configured zone list.
pub fn netvm_mac(index: usize) -> String {
    format!("52:54:00:48:58:{:02x}", index.min(255))
}

/// Runs `ip` and `bridge`; a trait so the unit tests see the exact commands without touching the machine.
pub trait Runner {
    fn run(&self, prog: &str, args: &[&str]) -> Result<String, String>;
}

pub struct System;
impl Runner for System {
    fn run(&self, prog: &str, args: &[&str]) -> Result<String, String> {
        let o = Command::new(prog)
            .args(args)
            .output()
            .map_err(|e| format!("{prog}: {e}"))?;
        if o.status.success() {
            Ok(String::from_utf8_lossy(&o.stdout).into_owned())
        } else {
            Err(format!(
                "{prog} {}: {}",
                args.join(" "),
                String::from_utf8_lossy(&o.stderr).trim()
            ))
        }
    }
}

/// Create the zone's bridge: no address, no IPv6 at all on it (no link-local, so nothing on the host answers on it), STP off, up. Idempotent.
pub fn ensure_bridge(r: &dyn Runner, zone: &str) -> Result<(), ZoneError> {
    let br = zone_bridge(zone)?;
    let exists = r.run("ip", &["-o", "link", "show", "dev", &br]).is_ok();
    if !exists {
        r.run(
            "ip",
            &[
                "link",
                "add",
                "name",
                &br,
                "type",
                "bridge",
                "stp_state",
                "0",
                // no `vlan_filtering` argument: it is off by default, and naming it makes `ip` fail with "Operation not supported" on a
                // kernel built without CONFIG_BRIDGE_VLAN_FILTERING (found by the nested test); the nft table drops tagged frames anyway
            ],
        )
        .map_err(ZoneError::Command)?;
    }
    // before it is up, so no router solicitation or link-local address is ever sent from the host
    let _ = std::fs::write(format!("/proc/sys/net/ipv6/conf/{br}/disable_ipv6"), "1");
    r.run("ip", &["link", "set", "dev", &br, "up"])
        .map_err(ZoneError::Command)?;
    Ok(())
}

pub fn remove_bridge(r: &dyn Runner, zone: &str) -> Result<(), ZoneError> {
    let br = zone_bridge(zone)?;
    if r.run("ip", &["-o", "link", "show", "dev", &br]).is_ok() {
        r.run("ip", &["link", "del", "dev", &br])
            .map_err(ZoneError::Command)?;
    }
    Ok(())
}

/// A tap for the net VM on a zone bridge, owned by the VM's unprivileged account (the kernel only sets a tap's owner at creation).
pub fn add_netvm_port(r: &dyn Runner, zone: &str, uid: u32, gid: u32) -> Result<(), ZoneError> {
    let br = zone_bridge(zone)?;
    let tap = netvm_port(zone)?;
    let _ = r.run("ip", &["link", "del", "dev", &tap]); // a crashed run's leftover: always start from a fresh port
    r.run(
        "ip",
        &[
            "tuntap",
            "add",
            "dev",
            &tap,
            "mode",
            "tap",
            "user",
            &uid.to_string(),
            "group",
            &gid.to_string(),
            "vnet_hdr",
        ],
    )
    .map_err(ZoneError::Command)?;
    let _ = std::fs::write(format!("/proc/sys/net/ipv6/conf/{tap}/disable_ipv6"), "1");
    r.run("ip", &["link", "set", "dev", &tap, "master", &br])
        .map_err(ZoneError::Command)?;
    r.run("ip", &["link", "set", "dev", &tap, "up"])
        .map_err(ZoneError::Command)?;
    // the net VM is the uplink port: learning on, not isolated. Domain ports are isolated (below), so two domains of a zone do not see each other.
    r.run(
        "bridge",
        &[
            "link", "set", "dev", &tap, "isolated", "off", "learning", "on", "flood", "on",
        ],
    )
    .map_err(ZoneError::Command)?;
    Ok(())
}

/// Remove only the net VM's port. Domain taps are never touched by this crate except for the `isolated` flag.
pub fn del_netvm_port(r: &dyn Runner, zone: &str) -> Result<(), ZoneError> {
    let tap = netvm_port(zone)?;
    let _ = r.run("ip", &["link", "del", "dev", &tap]);
    Ok(())
}

/// Ports of a bridge (names), from `/sys/class/net/<br>/brif`.
pub fn bridge_ports(br: &str) -> Vec<String> {
    std::fs::read_dir(format!("/sys/class/net/{br}/brif"))
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// Set `isolated on` on every port of the zone bridge that is not the net VM's. Returns the ports changed.
pub fn isolate_domain_ports(r: &dyn Runner, zone: &str) -> Result<Vec<String>, ZoneError> {
    let br = zone_bridge(zone)?;
    let mut changed = Vec::new();
    for p in bridge_ports(&br) {
        if p.starts_with("hxn-") {
            continue;
        }
        let state = r
            .run("bridge", &["-d", "link", "show", "dev", &p])
            .unwrap_or_default();
        if state.contains(" isolated on") {
            continue;
        }
        r.run("bridge", &["link", "set", "dev", &p, "isolated", "on"])
            .map_err(ZoneError::Command)?;
        changed.push(p);
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn zone_ids_follow_the_domains_lane_rule() {
        for ok in ["work", "a", "net-1", "abcdefghijk", "p2"] {
            assert!(valid_zone(ok), "{ok}");
        }
        for bad in [
            "",
            "none",
            "Work",
            "1ab",
            "abcdefghijkl",
            "a_b",
            "a b",
            "a/b",
            "-a",
            "a.b",
            "wörk",
            "a\n",
        ] {
            assert!(!valid_zone(bad), "{bad:?}");
        }
    }

    #[test]
    fn names_fit_ifnamsiz_for_the_longest_zone() {
        let z = "abcdefghijk";
        assert_eq!(zone_bridge(z).unwrap(), "hxz-abcdefghijk");
        assert!(zone_bridge(z).unwrap().len() <= 15);
        assert!(netvm_port(z).unwrap().len() <= 15);
        assert_eq!(zone_bridge("none"), Err(ZoneError::Invalid("none".into())));
    }

    #[test]
    fn macs_use_the_fixed_oui_and_the_zone_position() {
        assert_eq!(netvm_mac(1), "52:54:00:48:58:01");
        assert_eq!(netvm_mac(255), "52:54:00:48:58:ff");
        assert_eq!(netvm_mac(1000), "52:54:00:48:58:ff");
    }

    struct Rec(RefCell<Vec<String>>, bool);
    impl Runner for Rec {
        fn run(&self, p: &str, a: &[&str]) -> Result<String, String> {
            let line = format!("{p} {}", a.join(" "));
            let existing = line.contains("link show");
            self.0.borrow_mut().push(line);
            if existing && !self.1 {
                Err("absent".into())
            } else {
                Ok(String::new())
            }
        }
    }

    #[test]
    fn the_bridge_has_no_address_and_is_created_once() {
        let r = Rec(RefCell::new(vec![]), false);
        ensure_bridge(&r, "work").unwrap();
        let log = r.0.borrow().join("\n");
        assert!(log.contains("link add name hxz-work type bridge stp_state 0"));
        assert!(
            !log.contains(" addr "),
            "the host side gets no address: {log}"
        );
        let r2 = Rec(RefCell::new(vec![]), true);
        ensure_bridge(&r2, "work").unwrap();
        assert!(!r2.0.borrow().join("\n").contains("link add"));
    }

    #[test]
    fn the_netvm_port_is_owned_by_the_vm_account_and_is_not_isolated() {
        let r = Rec(RefCell::new(vec![]), false);
        add_netvm_port(&r, "work", 300007, 300007).unwrap();
        let log = r.0.borrow().join("\n");
        assert!(log.contains("tuntap add dev hxn-work mode tap user 300007 group 300007 vnet_hdr"));
        assert!(log.contains("link set dev hxn-work master hxz-work"));
        assert!(log.contains("isolated off"));
    }

    #[test]
    fn a_bad_zone_never_reaches_a_command() {
        let r = Rec(RefCell::new(vec![]), false);
        assert!(ensure_bridge(&r, "x; reboot").is_err());
        assert!(add_netvm_port(&r, "../x", 1, 1).is_err());
        assert!(r.0.borrow().is_empty());
    }
}
