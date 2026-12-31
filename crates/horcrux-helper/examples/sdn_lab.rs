//! Container lab client for the SDN zone operations. The kernel is the real one (a dummy uplink, bridges, VLAN and VXLAN links made in
//! the container's own network namespace); `ip` and `bridge` are wrappers that log and run the real tool.
//!
//! * `sdn_lab deny`: policy without `sdn_bridges` (a node upgraded from an older version): plain bridges still work, everything that
//!   needs the zone list is refused and leaves no link, address or sysctl behind.
//! * `sdn_lab flow`: the whole life of a QinQ zone and a VXLAN zone, as horcrux-api asks for it; with the switch on the list is
//!   `sdn_bridges = ["vn*"]`, with the switch off there is no policy at all.
//! * `sdn_lab refuse`: with the list, what is still refused (a bridge the list does not name, a link that is not a VXLAN link).
use horcrux_helper::{
    client,
    proto::{Code, IfName, Op, VlanProtocol},
};

fn n(s: &str) -> IfName {
    IfName::new(s).unwrap()
}

fn vxlan(name: &str, vni: u32, bridge: &str) -> Op {
    Op::VxlanLink {
        name: n(name),
        vni,
        port: 4789,
        local: Some("192.0.2.1".parse().unwrap()),
        bridge: n(bridge),
    }
}

fn main() {
    let b = client::backend();
    let mode = std::env::args().nth(1).unwrap_or_default();
    let ok = |op: Op| b.call(op).unwrap_or_else(|e| panic!("{e}"));
    let code = |op: Op| b.call(op).unwrap_err().code;
    let bridge = |name: &str| Op::BridgeCreate {
        name: n(name),
        vlan_filtering: false,
        up: false,
    };
    let addr = |dev: &str, add: bool| Op::InterfaceAddress {
        dev: n(dev),
        addr: "10.77.0.1".parse().unwrap(),
        prefix: 24,
        add,
        nodad: false,
    };
    match mode.as_str() {
        "deny" => {
            ok(bridge("vn1"));
            assert_eq!(code(Op::LinkIpv6Off { dev: n("vn1") }), Code::Refused);
            assert_eq!(code(vxlan("vx7", 7, "vn1")), Code::Refused);
            assert_eq!(code(addr("vn1", true)), Code::Refused);
            assert_eq!(code(Op::IpForwardOn {}), Code::Refused);
            ok(Op::LinkDelete { name: n("vn1") });
            println!("sdn refused, remote={}", client::is_remote());
        }
        "flow" => {
            // a QinQ zone: the service device on the uplink, the customer VLAN on it, enslaved to the vnet's bridge
            ok(bridge("vn1"));
            ok(Op::LinkIpv6Off { dev: n("vn1") });
            ok(Op::VlanCreate {
                parent: n("hxd0"),
                id: 200,
                name: n("qs200"),
                protocol: VlanProtocol::Dot1ad,
            });
            ok(Op::VlanCreate {
                parent: n("qs200"),
                id: 10,
                name: n("vn1v10"),
                protocol: VlanProtocol::Dot1q,
            });
            ok(Op::LinkMtu {
                name: n("vn1v10"),
                mtu: 1400,
            });
            ok(Op::BridgePortAdd {
                bridge: n("vn1"),
                port: n("vn1v10"),
            });
            ok(addr("vn1", true));
            ok(Op::LinkSetState {
                name: n("vn1"),
                up: true,
            });
            // a VXLAN zone with its head-end list
            ok(bridge("vn2"));
            ok(vxlan("vx7", 7, "vn2"));
            ok(Op::FdbFlood {
                dev: n("vx7"),
                dst: "192.0.2.9".parse().unwrap(),
                add: true,
            });
            ok(Op::FdbFlood {
                dev: n("vx7"),
                dst: "192.0.2.10".parse().unwrap(),
                add: true,
            });
            ok(Op::FdbFlood {
                dev: n("vx7"),
                dst: "192.0.2.9".parse().unwrap(),
                add: false,
            });
            ok(Op::IpForwardOn {});
            println!("sdn flow done, remote={}", client::is_remote());
        }
        "teardown" => {
            ok(addr("vn1", false));
            for l in ["vn1v10", "qs200", "vx7", "vn1", "vn2"] {
                ok(Op::LinkDelete { name: n(l) });
            }
            println!("sdn torn down, remote={}", client::is_remote());
        }
        "refuse" => {
            ok(bridge("other"));
            assert_eq!(code(vxlan("vx8", 8, "other")), Code::Refused);
            assert_eq!(code(addr("other", true)), Code::Refused);
            assert_eq!(code(Op::LinkIpv6Off { dev: n("other") }), Code::Refused);
            assert_eq!(
                code(Op::FdbFlood {
                    dev: n("hxd0"),
                    dst: "192.0.2.9".parse().unwrap(),
                    add: true
                }),
                Code::Refused
            );
            assert_eq!(code(vxlan("vx9", 8, "vn1")), Code::Refused);
            ok(Op::LinkDelete { name: n("other") });
            println!("sdn refusals hold, remote={}", client::is_remote());
        }
        _ => panic!("sdn_lab deny|flow|teardown|refuse"),
    }
}
