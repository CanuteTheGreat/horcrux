//! The two nftables tables of this lane. Priority -300 (before the policy lane's `hx_policy` at -200). We never touch a table that is not ours.
//!
//! * `bridge hx_netvm`: what a frame FROM the net VM's port may be. The net VM is the router of every zone, so it legitimately sends IPv4, IPv6
//!   and ARP with its own MAC; anything else (VLAN tags, STP/LLDP/other ethertypes, a MAC that is not the port's own) is a hostile or broken
//!   net VM and is dropped before it reaches a domain. Frames addressed to the host (bridge input hook) are dropped for every port.
//! * `inet hx_netvm_host`: the host answers nothing on a zone bridge, even if an address were added by mistake.
//!
//! What this does NOT do: it cannot make a hostile net VM harmless to a domain's own network stack (it is the domain's router, on path by design);
//! it keeps it away from the host and bounds what a frame can claim to be. Domain-to-domain rules are the policy lane's.

use crate::zones::{netvm_mac, netvm_port, zone_bridge, ZoneError};

pub const TABLE_BRIDGE: &str = "hx_netvm";
pub const TABLE_HOST: &str = "hx_netvm_host";

/// The complete ruleset for the given zone list (position = MAC index). Deterministic text: tests compare it, `nft -c -f` checks it in CI.
pub fn ruleset(zones: &[String]) -> Result<String, ZoneError> {
    build(zones, None)
}

fn build(all_zones: &[String], admin: Option<&str>) -> Result<String, ZoneError> {
    // MAC / frame rules cover every port; the "host answers nothing" rules cover every zone except the admin zone, which has its own short list
    let zones = all_zones;
    let host_zones: Vec<&String> = zones.iter().filter(|z| Some(z.as_str()) != admin).collect();
    let mut s = String::new();
    s.push_str(&format!(
        "table bridge {TABLE_BRIDGE}\ndelete table bridge {TABLE_BRIDGE}\n"
    ));
    s.push_str(&format!(
        "table inet {TABLE_HOST}\ndelete table inet {TABLE_HOST}\n"
    ));
    s.push_str(&format!("table bridge {TABLE_BRIDGE} {{\n"));
    for n in [
        "drop_spoofed_mac",
        "drop_ethertype",
        "drop_vlan",
        "drop_to_host",
    ] {
        s.push_str(&format!("\tcounter {n} {{ }}\n"));
    }
    s.push_str(
        "\tchain from_netvm {\n\t\ttype filter hook prerouting priority -300; policy accept;\n",
    );
    for (i, z) in zones.iter().enumerate() {
        let port = netvm_port(z)?;
        let mac = netvm_mac(i + 1);
        s.push_str(&format!(
            "\t\tiifname \"{port}\" ether saddr != {mac} counter name \"drop_spoofed_mac\" drop\n"
        ));
        s.push_str(&format!(
            "\t\tiifname \"{port}\" ether type vlan counter name \"drop_vlan\" drop\n"
        ));
        s.push_str(&format!("\t\tiifname \"{port}\" ether type != {{ arp, ip, ip6 }} counter name \"drop_ethertype\" drop\n"));
    }
    s.push_str("\t}\n");
    s.push_str("\tchain to_host {\n\t\ttype filter hook input priority -300; policy accept;\n");
    for z in &host_zones {
        let br = zone_bridge(z)?;
        s.push_str(&format!(
            "\t\tmeta ibrname \"{br}\" counter name \"drop_to_host\" drop\n"
        ));
    }
    s.push_str("\t}\n}\n");
    s.push_str(&format!("table inet {TABLE_HOST} {{\n"));
    for (hook, name) in [
        ("input", "host_in"),
        ("forward", "host_fwd"),
        ("output", "host_out"),
    ] {
        s.push_str(&format!(
            "\tchain {name} {{\n\t\ttype filter hook {hook} priority -300; policy accept;\n"
        ));
        if hook == "input" {
            if let Some(a) = admin {
                // the way in: ping, ssh and the API from the net VM's admin address only; every other packet on this bridge is dropped
                let br = zone_bridge(a)?;
                s.push_str(&format!("\t\tiifname \"{br}\" ct state established,related accept\n\t\tiifname \"{br}\" icmp type echo-request accept\n\t\tiifname \"{br}\" tcp dport {{ 22, 8006 }} accept\n\t\tiifname \"{br}\" drop\n"));
            }
        }
        for z in &host_zones {
            let br = zone_bridge(z)?;
            let key = if hook == "output" {
                "oifname"
            } else {
                "iifname"
            };
            s.push_str(&format!("\t\t{key} \"{br}\" drop\n"));
            if hook == "forward" {
                s.push_str(&format!("\t\toifname \"{br}\" drop\n"));
            }
        }
        s.push_str("\t}\n");
    }
    s.push_str("}\n");
    Ok(s)
}

/// Same text, public name used by the supervisor and tests.
pub fn generate(zones: &[String]) -> Result<String, ZoneError> {
    build(zones, None)
}

/// Same, with `admin` (one of `zones`) as the zone the host itself is reachable on (config `admin_zone`).
pub fn generate_with_admin(zones: &[String], admin: Option<&str>) -> Result<String, ZoneError> {
    build(zones, admin)
}

/// Remove both tables (supervisor shutdown / role off). Nothing else is touched.
pub fn teardown_text() -> String {
    format!("table bridge {TABLE_BRIDGE}\ndelete table bridge {TABLE_BRIDGE}\ntable inet {TABLE_HOST}\ndelete table inet {TABLE_HOST}\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn z(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// The text is parsed and checked by the real `nft -c` (no rules are loaded). Skipped when `nft` is missing or may not talk to the kernel
    /// (no CAP_NET_ADMIN); set HX_REQUIRE_NFT=1 in CI to make a skip a failure. A text-only test once let `chain fwd` through: `fwd` is an nft keyword.
    #[test]
    fn the_ruleset_is_accepted_by_the_real_nft() {
        use std::io::Write;
        let t = generate(&z(&["work", "untrusted"])).unwrap();
        let mut c = match std::process::Command::new("nft")
            .args(["-c", "-f", "-"])
            .stdin(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(_) => {
                assert!(
                    std::env::var("HX_REQUIRE_NFT").is_err(),
                    "nft is required here"
                );
                eprintln!("skipped: no nft binary");
                return;
            }
        };
        c.stdin.take().unwrap().write_all(t.as_bytes()).unwrap();
        let o = c.wait_with_output().unwrap();
        let err = String::from_utf8_lossy(&o.stderr).to_string();
        if !o.status.success()
            && (err.contains("Operation not permitted") || err.contains("Permission denied"))
            && std::env::var("HX_REQUIRE_NFT").is_err()
        {
            eprintln!("skipped: nft may not talk to the kernel here: {err}");
            return;
        }
        assert!(o.status.success(), "nft -c refused the ruleset: {err}\n{t}");
    }

    #[test]
    fn each_zone_port_gets_its_own_mac_and_the_three_frame_rules() {
        let t = generate(&z(&["work", "untrusted"])).unwrap();
        assert!(t.contains("iifname \"hxn-work\" ether saddr != 52:54:00:48:58:01"));
        assert!(t.contains("iifname \"hxn-untrusted\" ether saddr != 52:54:00:48:58:02"));
        assert!(t.contains("ether type vlan"));
        assert!(t.contains("ether type != { arp, ip, ip6 }"));
        assert!(t.contains("meta ibrname \"hxz-work\""));
    }

    #[test]
    fn only_our_tables_are_named() {
        let t = generate(&z(&["work"])).unwrap();
        for l in t
            .lines()
            .filter(|l| l.starts_with("table ") || l.starts_with("delete table"))
        {
            assert!(l.contains("hx_netvm"), "{l}");
        }
        assert!(!t.contains("hx_policy"));
        assert!(!t.contains("flush ruleset"));
        assert!(teardown_text().lines().all(|l| l.contains("hx_netvm")));
    }

    #[test]
    fn priority_is_before_policy() {
        let t = generate(&z(&["a"])).unwrap();
        // bridge: from_netvm + to_host; inet: input + forward + output
        assert_eq!(t.matches("priority -300").count(), 5);
        assert!(!t.contains("priority -2"));
    }

    #[test]
    fn the_admin_zone_lets_in_only_ssh_api_and_ping_and_other_zones_stay_closed() {
        let t = generate_with_admin(&z(&["admin", "work"]), Some("admin")).unwrap();
        assert!(t.contains("iifname \"hxz-admin\" tcp dport { 22, 8006 } accept"));
        assert!(t.contains("iifname \"hxz-admin\" drop"));
        assert!(!t.contains("meta ibrname \"hxz-admin\""));
        assert!(t.contains("meta ibrname \"hxz-work\""));
        assert!(t.contains("iifname \"hxz-work\" drop"));
        // the port of the admin zone is still frame-checked like every other net VM port
        assert!(t.contains("iifname \"hxn-admin\" ether saddr != 52:54:00:48:58:01"));
        assert_eq!(
            generate(&z(&["work"])).unwrap(),
            generate_with_admin(&z(&["work"]), None).unwrap()
        );
    }

    #[test]
    fn a_bad_zone_makes_no_ruleset() {
        assert!(generate(&z(&["a\" drop; flush ruleset; \""])).is_err());
    }

    #[test]
    fn the_ruleset_entry_point_is_the_same_text() {
        assert_eq!(
            ruleset(&z(&["work"])).unwrap(),
            generate(&z(&["work"])).unwrap()
        );
    }
}
