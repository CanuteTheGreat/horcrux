//! Container lab client. The service is a disposable fixture inside the lab.
use horcrux_helper::{
    client,
    proto::{AbsPath, FenceAgent, FenceVerb, IfName, MgmtRecordWire, Op, ServiceUnit, ServiceVerb},
};

/// `net DIR`: DHCP server, management link tool and rollback timer through the typed operations (fake tools in the lab).
/// `netdeny DIR`: the same asked wrongly; every call must be refused.
fn net_lab(deny: bool, dir: &str) {
    use horcrux_helper::proto::{Code, GuardConfirm, GuardVerb};
    let backend = client::backend();
    let dir = AbsPath::new(dir).unwrap();
    let net = |iface: &str, address: &str| -> Op {
        serde_json::from_value(serde_json::json!({
            "op": "dnsmasq_run", "dir": dir.as_str(),
            "net": {
                "id": "hxbr0", "iface": iface, "address": address, "prefix": 24,
                "range_start": "192.0.2.100", "range_end": "192.0.2.150", "gateway": "192.0.2.1",
                "lease_time": "12h", "dns_enabled": true, "domain": "lab.example",
            }
        }))
        .unwrap()
    };
    let record = || -> MgmtRecordWire {
        serde_json::from_value(serde_json::json!({
            "version": 1, "interfaces": ["eth0"], "bond": null, "vlan": null, "address_interface": "eth0",
            "mode": "static", "address": "192.0.2.10/24", "gateway": "192.0.2.1", "dns": ["192.0.2.1"], "stack": "dhcpcd",
        }))
        .unwrap()
    };
    if deny {
        // an interface and an address the root policy does not list, a directory outside the policy root, a record the bounds refuse
        for op in [net("lo", "192.0.2.1"), net("hxbr0", "192.0.2.77")] {
            assert_eq!(backend.call(op).unwrap_err().code, Code::Refused);
        }
        let outside = Op::DnsmasqStop {
            dir: AbsPath::new("/etc").unwrap(),
            id: IfName::new("hxbr0").unwrap(),
            purge: true,
        };
        assert_eq!(backend.call(outside).unwrap_err().code, Code::Refused);
        let mut r = record();
        r.interfaces = (0..40)
            .map(|i| IfName::new(&format!("nic{i}")).unwrap())
            .collect();
        let call = Op::MgmtApply {
            record: r,
            live: false,
            timeout_secs: 30,
        };
        assert_eq!(backend.call(call).unwrap_err().code, Code::Refused);
        println!("net refusals passed, remote={}", client::is_remote());
        return;
    }
    let up = backend.call(net("hxbr0", "192.0.2.1")).unwrap();
    assert!(up["pid"].as_u64().unwrap() > 1, "{up}");
    backend
        .call(Op::DnsmasqStop {
            dir: dir.clone(),
            id: IfName::new("hxbr0").unwrap(),
            purge: true,
        })
        .unwrap();
    let r = backend
        .call(Op::MgmtApply {
            record: record(),
            live: true,
            timeout_secs: 30,
        })
        .unwrap();
    assert_eq!(r["code"], 0, "{r}");
    let r = backend
        .call(Op::NetguardTryApply {
            record: record(),
            confirm: GuardConfirm::Manual,
            rollback_secs: 60,
            timeout_secs: 30,
        })
        .unwrap();
    assert_eq!(r["code"], 0, "{r}");
    let r = backend
        .call(Op::NetguardAnswer {
            verb: GuardVerb::Confirm,
        })
        .unwrap();
    assert_eq!(r["code"], 0, "{r}");
    println!("net operations passed, remote={}", client::is_remote());
}

fn main() {
    if let Some(m @ ("net" | "netdeny")) = std::env::args().nth(1).as_deref() {
        return net_lab(m == "netdeny", &std::env::args().nth(2).expect("directory"));
    }
    let backend = client::backend();
    let fence = |agent, target: &str, verb| {
        backend.call(Op::FenceAction {
            agent,
            target: target.into(),
            verb,
            dry_run: false,
        })
    };
    if std::env::args().nth(1).as_deref() == Some("fence_refused") {
        // `fence_refused AGENT NODE`: the lab broke a credential file; an unlisted node is refused too
        let args: Vec<String> = std::env::args().skip(2).collect();
        let agent = match args[0].as_str() {
            "ipmi" => FenceAgent::Ipmi,
            "snmp" => FenceAgent::Snmp,
            _ => FenceAgent::Libvirt,
        };
        for (agent, target) in [(agent, args[1].as_str()), (FenceAgent::Libvirt, "outside")] {
            let err = fence(agent, target, FenceVerb::Off).unwrap_err();
            assert_eq!(err.code, horcrux_helper::proto::Code::Refused);
        }
        return;
    }
    let call = Op::ServiceControl {
        unit: ServiceUnit::Corosync,
        verb: ServiceVerb::Restart,
    };
    if std::env::args().nth(1).as_deref() == Some("deny") {
        let err = backend.call(call).unwrap_err();
        assert_eq!(err.code, horcrux_helper::proto::Code::Refused);
        return;
    }
    let result = backend.call(call).unwrap();
    assert_eq!(result["ok"], true, "{result}");
    let result = backend
        .call(Op::FenceAction {
            agent: FenceAgent::Libvirt,
            target: "lab".into(),
            verb: FenceVerb::Off,
            dry_run: true,
        })
        .unwrap();
    assert_eq!(result["dry_run"], true);
    // real fences against the lab's fake agents
    fence(FenceAgent::Libvirt, "lab", FenceVerb::Off).unwrap();
    fence(FenceAgent::Ipmi, "bmc", FenceVerb::Reboot).unwrap();
    fence(FenceAgent::Snmp, "pdu", FenceVerb::Off).unwrap();
    println!(
        "restart, dry run and fences passed, remote={}",
        client::is_remote()
    );
}
