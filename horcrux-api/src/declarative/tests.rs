use super::*;
use crate::storage::{StoragePool, StorageType};

const SPEC: &str = r#"
version: 1
storage_pools:
  - {name: fast, type: directory, path: /srv/fast}
networks:
  zones:
    - {id: lab, type: simple}
  vnets:
    - {id: web, zone: lab}
  subnets:
    - {vnet: web, cidr: 10.20.0.0/24, gateway: 10.20.0.1, snat: true}
vms:
  - name: app1
    memory: 512
    cpus: 2
    disks: [{size_gb: 8, storage: fast}]
    hardware:
      nets: [{bridge: web}]
    power: running
"#;

fn pool(id: &str, name: &str) -> StoragePool {
    StoragePool {
        id: id.into(),
        name: name.into(),
        storage_type: StorageType::Directory,
        path: format!("/srv/{name}"),
        available: 5,
        total: 10,
        enabled: true,
        source: None,
        lvm: None,
    }
}

fn live_vm(name: &str, status: VmStatus) -> VmConfig {
    VmConfig {
        id: name.into(),
        name: name.into(),
        hypervisor: VmHypervisor::Qemu,
        memory: 512,
        cpus: 2,
        disk_size: 8,
        status,
        architecture: VmArchitecture::default(),
        disks: vec![],
        display: VmDisplay::default(),
        hardware: VmHardware::default(),
    }
}

fn actions(p: &Plan) -> Vec<String> {
    p.changes
        .iter()
        .map(|c| format!("{:?} {} {}", c.action, c.kind, c.name))
        .collect()
}

#[test]
fn parses_yaml_and_json_and_derives_subnet_ids() {
    let s = parse(SPEC).unwrap();
    assert_eq!(
        s.networks.as_ref().unwrap().subnets.as_ref().unwrap()[0].id,
        "web-10.20.0.0-24"
    );
    assert_eq!(s.vms.as_ref().unwrap()[0].vm_id(), "app1");
    let j = serde_json::to_string(&s).unwrap();
    assert_eq!(parse(&j).unwrap(), s);
}

#[test]
fn rejects_bad_specs_with_clear_messages() {
    for (text, want) in [
        ("version: 2", "not supported"),
        ("containers: []", "not supported yet"),
        (
            "storage_pools: [{name: a, type: floppy, path: /x}]",
            "unknown storage type",
        ),
        (
            "vms: [{name: a, memory: 1}, {name: a, memory: 1}]",
            "listed twice",
        ),
        ("vms: [{name: 'a b', memory: 1}]", "VM"),
        ("vms: [{name: a, memory: 0}]", "> 0"),
        ("networks: {zones: [{id: z, type: vlan}]}", "uplink"),
        (
            "networks: {subnets: [{vnet: a, cidr: 10.0.0.0/24}, {vnet: b, cidr: 10.0.0.0/25}]}",
            "overlap",
        ),
    ] {
        let e = parse(text).unwrap_err();
        assert!(e.contains(want), "{text}: {e}");
    }
}

#[test]
fn empty_node_plans_everything_in_dependency_order() {
    let s = parse(SPEC).unwrap();
    let p = plan(&s, &Live::default(), false);
    assert!(p.errors.is_empty(), "{:?}", p.errors);
    assert_eq!(
        actions(&p),
        [
            "Create storage_pool fast",
            "Create zone lab",
            "Create vnet web",
            "Create subnet web-10.20.0.0-24",
            "Create vm app1",
            "Start vm app1"
        ]
    );
}

#[test]
fn dangling_references_are_plan_errors() {
    let s = parse(
        "networks: {vnets: [{id: v, zone: nozone}]}\nvms: [{name: a, memory: 1, disks: [{size_gb: 1, storage: nopool}]}]",
    )
    .unwrap();
    let p = plan(&s, &Live::default(), false);
    assert_eq!(p.errors.len(), 2, "{:?}", p.errors);
    // a live pool satisfies the reference
    let live = Live {
        pools: vec![pool("p1", "nopool")],
        ..Default::default()
    };
    assert_eq!(plan(&s, &live, false).errors.len(), 1);
}

#[test]
fn export_then_plan_is_in_sync_and_survives_yaml() {
    let live = Live {
        pools: vec![pool("p1", "fast")],
        zones: vec![Zone {
            id: "lab".into(),
            zone_type: "simple".into(),
            description: String::new(),
            uplink: None,
            local_ip: None,
            peers: vec![],
            mtu: None,
            dst_port: None,
            outer_vlan: None,
        }],
        vms: vec![live_vm("app1", VmStatus::Running)],
        ..Default::default()
    };
    let spec = export(&live);
    let yaml = serde_yaml::to_string(&spec).unwrap();
    let back = parse(&yaml).unwrap();
    assert!(
        plan(&back, &live, true).in_sync(),
        "{:?}",
        plan(&back, &live, true)
    );
}

#[test]
fn unmanaged_sections_and_unlisted_resources_are_left_alone() {
    let live = Live {
        pools: vec![pool("p1", "old")],
        vms: vec![live_vm("legacy", VmStatus::Stopped)],
        ..Default::default()
    };
    // only vms managed, no prune: nothing happens to the pool or "legacy"
    let s = parse("vms: [{name: new, memory: 64}]").unwrap();
    assert_eq!(actions(&plan(&s, &live, false)), ["Create vm new"]);
    // prune deletes unlisted VMs, but the absent storage_pools section is untouched
    assert_eq!(
        actions(&plan(&s, &live, true)),
        ["Create vm new", "Delete vm legacy"]
    );
    // a present, empty section means "none should exist"
    let s = parse("storage_pools: []").unwrap();
    assert_eq!(actions(&plan(&s, &live, true)), ["Delete storage_pool old"]);
    assert!(plan(&s, &live, false).in_sync());
}

#[test]
fn prune_never_deletes_a_running_vm() {
    let live = Live {
        vms: vec![live_vm("busy", VmStatus::Running)],
        ..Default::default()
    };
    let p = plan(&parse("vms: []").unwrap(), &live, true);
    assert_eq!(actions(&p), ["Blocked vm busy"]);
}

#[test]
fn deletes_run_dependents_first() {
    let live = Live {
        pools: vec![pool("p1", "a")],
        vms: vec![live_vm("x", VmStatus::Stopped)],
        ..Default::default()
    };
    let p = plan(&parse("storage_pools: []\nvms: []").unwrap(), &live, true);
    assert_eq!(actions(&p), ["Delete vm x", "Delete storage_pool a"]);
}

#[test]
fn drift_on_existing_vm_is_reported_and_power_is_reconciled() {
    let live = Live {
        vms: vec![live_vm("app1", VmStatus::Stopped)],
        ..Default::default()
    };
    let s = parse("vms: [{name: app1, memory: 1024, cpus: 2, power: running}]").unwrap();
    let p = plan(&s, &live, false);
    assert_eq!(actions(&p), ["Blocked vm app1", "Start vm app1"]);
    assert!(p.changes[0].details[0].starts_with("memory: 512 -> 1024"));
    // same config, only a different power state
    let s = parse("vms: [{name: app1, memory: 512, cpus: 2, power: stopped}]").unwrap();
    assert!(plan(&s, &live, false).in_sync());
}

#[test]
fn generated_macs_are_not_drift() {
    let mut vm = live_vm("app1", VmStatus::Stopped);
    vm.hardware.nets = vec![VmNic {
        model: Default::default(),
        bridge: "br0".into(),
        attach: Default::default(),
        mac: Some("52:54:00:aa:bb:cc".into()),
        vlan: None,
        rate_mbps: None,
        macvtap_multicast: Default::default(),
        pci_slot: None,
        pci_bus: None,
    }];
    let live = Live {
        vms: vec![vm],
        ..Default::default()
    };
    let s = parse("vms: [{name: app1, memory: 512, cpus: 2, hardware: {nets: [{bridge: br0}]}}]")
        .unwrap();
    assert!(plan(&s, &live, false).in_sync());
    let s = parse("vms: [{name: app1, memory: 512, cpus: 2, hardware: {nets: [{bridge: br1}]}}]")
        .unwrap();
    assert_eq!(actions(&plan(&s, &live, false)), ["Blocked vm app1"]);
}

#[test]
fn nic_pci_slot_is_declarative_validated_and_drift_checked() {
    let mut vm = live_vm("app1", VmStatus::Stopped);
    vm.hardware.nets = vec![VmNic {
        model: Default::default(),
        bridge: "br0".into(),
        attach: Default::default(),
        mac: Some("52:54:00:aa:bb:cc".into()),
        vlan: None,
        rate_mbps: None,
        macvtap_multicast: Default::default(),
        pci_slot: Some(0x12),
        pci_bus: None,
    }];
    let live = Live {
        vms: vec![vm],
        ..Default::default()
    };
    let spec = |slot: &str| {
        parse(&format!(
            "vms: [{{name: app1, memory: 512, cpus: 2, hardware: {{nets: [{{bridge: br0{slot}}}]}}}}]"
        ))
    };
    // matches (number, hex number or string), or left out = whatever QEMU picks: no drift
    for ok in [
        ", pci_slot: 18",
        ", pci_slot: 0x12",
        ", pci_slot: \"00:12.0\"",
        "",
    ] {
        assert!(plan(&spec(ok).unwrap(), &live, false).in_sync(), "{ok}");
    }
    // a different slot is drift: the NIC is a start-time property, so it is planned as a change
    let p = plan(&spec(", pci_slot: 0x13").unwrap(), &live, false);
    assert!(!p.in_sync());
    assert!(
        p.changes[0].details.iter().any(|d| d.starts_with("nets:")),
        "{:?}",
        p.changes[0].details
    );
    // bad slots are refused when the spec is parsed
    assert!(spec(", pci_slot: 0x1f").is_err());
    assert!(spec(", pci_slot: 0x02").is_err());
    assert!(spec(", pci_slot: nonsense").is_err());
    let two = parse(
        "vms: [{name: a, memory: 1, cpus: 1, hardware: {nets: [{bridge: b, pci_slot: 0x12}, {bridge: b, pci_slot: 0x12}]}}]",
    );
    assert!(two.unwrap_err().contains("two cards"));
    // a slot behind the bridge pci.1 is its own position, and bridge drift counts
    let far = "vms: [{name: a, memory: 512, cpus: 2, hardware: {nets: [{bridge: b, pci_slot: 0x12}, {bridge: b, pci_slot: 1, pci_bus: 1}]}}]";
    assert!(parse(far).is_ok());
    assert!(parse(&far.replace("pci_bus: 1", "pci_bus: 5")).is_err());
    assert!(parse(&far.replace(", pci_bus: 1", "")).is_err()); // slot 1 on the legacy bus
    let mut vm = live_vm("a", VmStatus::Stopped);
    vm.hardware.nets = vec![
        VmNic {
            model: Default::default(),
            bridge: "b".into(),
            attach: Default::default(),
            mac: None,
            vlan: None,
            rate_mbps: None,
            macvtap_multicast: Default::default(),
            pci_slot: Some(0x12),
            pci_bus: None,
        },
        VmNic {
            model: Default::default(),
            bridge: "b".into(),
            attach: Default::default(),
            mac: None,
            vlan: None,
            rate_mbps: None,
            macvtap_multicast: Default::default(),
            pci_slot: Some(1),
            pci_bus: Some(1),
        },
    ];
    let live = Live {
        vms: vec![vm],
        ..Default::default()
    };
    assert!(plan(&parse(far).unwrap(), &live, false).in_sync());
    let moved = far.replace("pci_slot: 1, pci_bus: 1", "pci_slot: 2, pci_bus: 1");
    assert!(!plan(&parse(&moved).unwrap(), &live, false).in_sync());
}

#[test]
fn immutable_network_and_pool_changes_are_blocked_not_silently_dropped() {
    let s = parse(SPEC).unwrap();
    let mut live = Live::default();
    live.pools.push(pool("p1", "fast")); // path /srv/fast: same
    live.vnets.push(VNet {
        id: "web".into(),
        zone: "lab".into(),
        alias: None,
        tag: Some(5),
        vlan_aware: false,
        host_isolated: false,
    });
    let p = plan(&s, &live, false);
    assert!(
        actions(&p).contains(&"Blocked vnet web".to_string()),
        "{:?}",
        actions(&p)
    );
    assert!(!actions(&p).iter().any(|a| a.contains("storage_pool")));
}

#[test]
fn console_settings_are_planned_validated_and_exported() {
    use horcrux_common::console::{ConsoleProfile, ConsoleSettings};
    let live = Live::default();
    // absent section: unmanaged
    assert!(plan(&Spec::default(), &live, false).in_sync());
    // same as live: in sync
    let mut s = Spec {
        console: Some(ConsoleSettings::default()),
        ..Default::default()
    };
    assert!(plan(&s, &live, false).in_sync());
    // a change is one update with key-level details
    let mut want = ConsoleSettings {
        default_profile: ConsoleProfile::Gaming,
        ..Default::default()
    };
    want.desktop.max_fps = 60;
    s.console = Some(want.clone());
    let p = plan(&s, &live, false);
    assert_eq!(p.changes.len(), 1);
    assert_eq!(p.changes[0].kind, "console");
    assert_eq!(p.changes[0].action, Action::Update);
    let d = p.changes[0].details.join("\n");
    assert!(
        d.contains("default_profile: \"desktop\" -> \"gaming\""),
        "{d}"
    );
    assert!(d.contains("desktop.max_fps: 30 -> 60"), "{d}");
    // invalid values are plan errors, not changes
    want.codecs = vec!["mpeg2".into()];
    s.console = Some(want);
    assert!(plan(&s, &live, false).errors[0].contains("mpeg2"));
    // export carries the live settings and round-trips through YAML
    let e = export(&live);
    let y = serde_yaml::to_string(&e).unwrap();
    assert!(y.contains("console:"), "{y}");
    let back: Spec = serde_yaml::from_str(&y).unwrap();
    assert!(plan(&back, &live, false).in_sync());
}

#[test]
fn remote_play_settings_are_planned_validated_and_exported() {
    use horcrux_common::remote_play::RemotePlaySettings;
    let live = Live::default();
    let mut s = Spec {
        remote_play: Some(RemotePlaySettings::default()),
        ..Default::default()
    };
    assert!(plan(&s, &live, false).in_sync());
    let want = RemotePlaySettings {
        wol_ports: vec![9],
        ..Default::default()
    };
    s.remote_play = Some(want.clone());
    let p = plan(&s, &live, false);
    assert_eq!(p.changes.len(), 1);
    assert_eq!(p.changes[0].kind, "remote_play");
    assert!(
        p.changes[0]
            .details
            .join("\n")
            .contains("wol_ports: [9,7] -> [9]"),
        "{:?}",
        p.changes[0].details
    );
    s.remote_play = Some(RemotePlaySettings {
        wol_ports: vec![],
        ..Default::default()
    });
    assert!(plan(&s, &live, false).errors[0].contains("wol_ports"));
    let y = serde_yaml::to_string(&export(&live)).unwrap();
    assert!(y.contains("remote_play:"), "{y}");
    let back: Spec = serde_yaml::from_str(&y).unwrap();
    assert!(plan(&back, &live, false).in_sync());
}

#[test]
fn log_settings_are_planned_validated_and_exported() {
    use horcrux_common::system_logs::LogSettings;
    let live = Live::default();
    let mut s = Spec {
        logs: Some(LogSettings::default()),
        ..Default::default()
    };
    assert!(plan(&s, &live, false).in_sync());
    s.logs = Some(LogSettings {
        max_lines: 1000,
        follow_idle_secs: 120,
        ..Default::default()
    });
    let p = plan(&s, &live, false);
    assert_eq!(p.changes.len(), 1);
    assert_eq!(p.changes[0].kind, "logs");
    let d = p.changes[0].details.join("\n");
    assert!(d.contains("max_lines: 5000 -> 1000"), "{d}");
    assert!(d.contains("follow_idle_secs: 600 -> 120"), "{d}");
    s.logs = Some(LogSettings {
        max_lines: 5,
        ..Default::default()
    });
    assert!(plan(&s, &live, false).errors[0].contains("max_lines"));
    let y = serde_yaml::to_string(&export(&live)).unwrap();
    assert!(y.contains("logs:"), "{y}");
    let back: Spec = serde_yaml::from_str(&y).unwrap();
    assert!(plan(&back, &live, false).in_sync());
}

fn gp_actions(p: &Plan) -> Vec<String> {
    actions(p)
        .into_iter()
        .filter(|a| a.contains("guest_power"))
        .collect()
}

#[test]
fn guest_power_is_planned_exported_and_pruned() {
    use crate::api::guest_state::{GuestOverride, StopAction};
    let s = parse(
        "guest_power:\n  node: {host_shutdown_action: shutdown, save_timeout_secs: 90}\n  vms:\n    app1: {host_shutdown_action: none}\nvms: [{name: app1, memory: 512}]",
    )
    .unwrap();
    let gp = s.guest_power.as_ref().unwrap();
    assert_eq!(gp.node.stop_action, StopAction::Shutdown);
    assert_eq!(gp.node.save_timeout_secs, 90);
    let live = Live {
        vms: vec![live_vm("app1", VmStatus::Stopped)],
        ..Default::default()
    };
    let p = plan(&s, &live, false);
    let a = actions(&p);
    assert!(
        a.contains(&format!("Update guest_power {NODE_POWER}")),
        "{a:?}"
    );
    assert!(a.contains(&"Update guest_power app1".to_string()), "{a:?}");
    // an override on a VM the spec no longer lists is only removed with prune
    let mut live2 = live.clone();
    live2.power_node = gp.node.clone();
    live2.power_vms.insert(
        "app1".into(),
        GuestOverride {
            stop_action: Some(StopAction::None),
            ..Default::default()
        },
    );
    assert!(gp_actions(&plan(&s, &live2, true)).is_empty());
    let s2 = parse("guest_power: {node: {}}\nvms: [{name: app1, memory: 512}]").unwrap();
    let mut live3 = live2.clone();
    live3.power_node = Default::default();
    assert!(gp_actions(&plan(&s2, &live3, false)).is_empty());
    assert!(actions(&plan(&s2, &live3, true)).contains(&"Delete guest_power app1".to_string()));
    // export then plan is a no-op and survives YAML
    let exp = export(&live2);
    let back = parse(&serde_yaml::to_string(&exp).unwrap()).unwrap();
    assert!(plan(&back, &live2, true).in_sync());
}

#[test]
fn guest_power_rejects_unknown_vms_and_bad_values() {
    let s = parse("guest_power: {vms: {ghost: {host_shutdown_action: save}}}").unwrap();
    assert_eq!(plan(&s, &Live::default(), false).errors.len(), 1);
    assert!(parse("guest_power: {node: {max_parallel: 0}}").is_err());
    assert!(parse("guest_power: {vms: {a: {save_dir: relative}}}").is_err());
}

#[test]
fn security_settings_are_planned_validated_and_exported() {
    use horcrux_common::security::SecuritySettings;
    let live = Live::default();
    let mut s = Spec {
        security: Some(SecuritySettings::default()),
        ..Default::default()
    };
    assert!(plan(&s, &live, false).in_sync());
    let mut want = SecuritySettings::default();
    want.vuln_scan.scanner = "trivy".into();
    want.hardening.exclude = vec!["kernel-ptrace-scope".into()];
    s.security = Some(want);
    let p = plan(&s, &live, false);
    assert_eq!(p.changes.len(), 1, "{:?}", p.changes);
    assert_eq!(p.changes[0].kind, "security");
    let d = p.changes[0].details.join("\n");
    assert!(
        d.contains("vuln_scan.scanner: \"grype\" -> \"trivy\""),
        "{d}"
    );
    assert!(d.contains("hardening.exclude"), "{d}");
    let mut ev = SecuritySettings::default();
    ev.detection.brute_force.block = true;
    ev.detection.brute_force.failures = 3;
    ev.detection.rules[0].threshold = 7;
    s.security = Some(ev);
    let d = plan(&s, &live, false).changes[0].details.join("\n");
    assert!(
        d.contains("detection.brute_force.block: false -> true"),
        "{d}"
    );
    assert!(d.contains("detection.brute_force.failures: 5 -> 3"), "{d}");
    assert!(d.contains("detection.rules"), "{d}");
    let mut bad_ev = SecuritySettings::default();
    bad_ev.detection.brute_force.allowlist = vec!["nope".into()];
    s.security = Some(bad_ev);
    assert_eq!(plan(&s, &live, false).errors.len(), 1);
    let mut bad = SecuritySettings::default();
    bad.vuln_scan.max_concurrent = 0;
    s.security = Some(bad);
    assert_eq!(plan(&s, &live, false).errors.len(), 1);
    let y: Spec =
        serde_yaml::from_str("version: 1\nsecurity: {vuln_scan: {schedule_hours: 0}}\n").unwrap();
    assert_eq!(y.security.unwrap().vuln_scan.schedule_hours, 0);
    assert!(export(&live).security.is_some());
}

#[cfg(feature = "san")]
#[test]
fn san_section_plans_creates_updates_and_prunes() {
    use horcrux_storage::san::SanSpec;
    let t = |id: &str, portal: &str| -> horcrux_storage::san::IscsiTargetSpec {
        serde_json::from_value(serde_json::json!({
            "id": id, "iqn": format!("iqn.2003-01.org.x:{id}"), "portals": [portal]
        }))
        .unwrap()
    };
    let live = Live {
        san: SanSpec {
            targets: vec![t("a", "10.0.0.1:3260"), t("old", "10.0.0.9:3260")],
            ..Default::default()
        },
        ..Default::default()
    };
    // export -> plan is in sync
    let e = export(&live);
    assert!(e.san.is_some());
    assert!(plan(&e, &live, true).changes.is_empty());
    // a new target, a changed one, a missing one (pruned), new settings
    let mut want = e.san.clone().unwrap();
    want.targets = vec![t("a", "10.0.0.2"), t("b", "10.0.1.1")];
    want.settings.polling_interval_secs = 10;
    want.nvme_targets = vec![serde_json::from_value(serde_json::json!({
        "id": "nv", "subnqn": "nqn.2014-08.org.x:nv", "addresses": ["10.0.2.1"]
    }))
    .unwrap()];
    let s = Spec {
        san: Some(want),
        ..Default::default()
    };
    let p = plan(&s, &live, true);
    assert!(p.errors.is_empty(), "{:?}", p.errors);
    let got: Vec<(String, String, Action)> = p
        .changes
        .iter()
        .map(|c| (c.kind.clone(), c.name.clone(), c.action))
        .collect();
    assert!(got.contains(&("san_settings".into(), "cluster".into(), Action::Update)));
    assert!(got.contains(&("san_target".into(), "a".into(), Action::Update)));
    assert!(got.contains(&("san_target".into(), "b".into(), Action::Create)));
    assert!(got.contains(&("san_target".into(), "old".into(), Action::Delete)));
    assert!(got.contains(&("san_nvme_target".into(), "nv".into(), Action::Create)));
    // invalid sections are plan errors, not applies
    let mut bad = SanSpec::default();
    bad.settings.config_path = "/etc/multipath.conf".into();
    let p = plan(
        &Spec {
            san: Some(bad),
            ..Default::default()
        },
        &live,
        false,
    );
    assert_eq!(p.errors.len(), 1, "{:?}", p.errors);
}

// ------------------------------------------------------------ backup jobs

#[cfg(feature = "backup")]
mod backup_jobs {
    use super::*;
    use serde_json::json;

    const JOBS: &str = r#"
backup_jobs:
  - id: nightly
    schedule: "30 2 * * *"
    targets: ["100", "101"]
    storage: bulk-dump
    retention: {keep_last: 3}
"#;

    /// What the node reports for a job: the spec's fields plus run history.
    fn live_job(id: &str, extra: serde_json::Value) -> BackupJobSpec {
        let mut v = serde_json::json!({
            "id": id, "schedule": "30 2 * * *", "targets": ["100", "101"],
            "storage": "bulk-dump", "retention": {"keep_last": 3},
            "last_run": 1_700_000_000, "last_status": "ok", "next_run": 1_700_086_400,
        });
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().cloned().unwrap_or_default());
        serde_json::from_value(v).unwrap()
    }

    fn live_with(jobs: Vec<BackupJobSpec>) -> Live {
        Live {
            backup_jobs: jobs,
            ..Live::default()
        }
    }

    #[test]
    fn backup_jobs_use_the_api_schema_and_are_checked() {
        let s = parse(JOBS).unwrap();
        let j = &s.backup_jobs.as_ref().unwrap()[0];
        assert_eq!(backup_job_id(j), "nightly");
        for (text, want) in [
            ("backup_jobs: [{schedule: daily, targets: ['1']}]", "needs an id"),
            (
                "backup_jobs: [{id: a, schedule: daily, targets: ['1']}, {id: a, schedule: daily, targets: ['1']}]",
                "listed twice",
            ),
            ("backup_jobs: [{id: a, schedule: ' ', targets: ['1']}]", "schedule is required"),
        ] {
            let e = parse(text).unwrap_err();
            assert!(e.contains(want), "{text}: {e}");
        }
    }

    #[test]
    fn plan_creates_updates_and_prunes_jobs_by_id() {
        let spec = parse(JOBS).unwrap();
        // absent: created
        let p = plan(&spec, &live_with(vec![]), false);
        assert_eq!(actions(&p), vec!["Create backup_job nightly"], "{p:?}");
        // identical apart from the server's run history: nothing to do
        let p = plan(
            &spec,
            &live_with(vec![live_job("nightly", json!({}))]),
            true,
        );
        assert!(p.in_sync(), "{p:?}");
        // a differing field is an update that names it
        let p = plan(
            &spec,
            &live_with(vec![live_job("nightly", json!({"schedule": "0 4 * * *"}))]),
            false,
        );
        assert_eq!(actions(&p), vec!["Update backup_job nightly"]);
        assert!(p.changes[0].details[0].starts_with("schedule:"), "{p:?}");
        // a job the spec lacks: kept, unless pruned
        let live = live_with(vec![
            live_job("nightly", json!({})),
            live_job("old", json!({})),
        ]);
        assert!(plan(&spec, &live, false).in_sync());
        assert_eq!(
            actions(&plan(&spec, &live, true)),
            vec!["Delete backup_job old"]
        );
        // an absent section is unmanaged
        let none = parse("version: 1").unwrap();
        assert!(plan(&none, &live, true).in_sync());
    }

    #[test]
    fn export_lists_jobs_without_run_history_and_round_trips() {
        let live = live_with(vec![live_job("nightly", json!({}))]);
        let e = export(&live);
        let yaml = serde_yaml::to_string(&e).unwrap();
        assert!(
            yaml.contains("backup_jobs:") && yaml.contains("id: nightly"),
            "{yaml}"
        );
        for k in ["last_run", "last_status", "next_run"] {
            assert!(!yaml.contains(k), "{k} leaked into the export: {yaml}");
        }
        let back = parse(&yaml).unwrap();
        assert!(plan(&back, &live, true).in_sync());
    }

    #[test]
    fn rollback_is_applying_an_earlier_export_with_prune() {
        // before: one job; after: edited + a second one; the earlier export
        // restores the first and removes the second
        let before = live_with(vec![live_job("nightly", json!({}))]);
        let saved = parse(&serde_yaml::to_string(&export(&before)).unwrap()).unwrap();
        let after = live_with(vec![
            live_job("nightly", json!({"enabled": false})),
            live_job("extra", json!({})),
        ]);
        let p = plan(&saved, &after, true);
        assert_eq!(
            actions(&p),
            vec!["Update backup_job nightly", "Delete backup_job extra"],
            "{p:?}"
        );
    }
}

#[test]
fn kernel_line_is_planned_and_exported() {
    use crate::api::system_admin::kernel_line::KernelLine;
    let live = Live::default();
    assert!(plan(&parse("system: {}").unwrap(), &live, false).in_sync());
    assert!(plan(
        &parse("system: {kernel_line: default}").unwrap(),
        &live,
        false
    )
    .in_sync());
    let p = plan(
        &parse("system: {kernel_line: newest}").unwrap(),
        &live,
        false,
    );
    assert_eq!(actions(&p), ["Update system kernel_line"]);
    assert!(p.changes[0].details[0].contains("default -> newest"));
    assert!(parse("system: {kernel_line: lts}").is_err());
    let live2 = Live {
        kernel_line: KernelLine::Newest,
        ..Default::default()
    };
    let back = parse(&serde_yaml::to_string(&export(&live2)).unwrap()).unwrap();
    assert_eq!(back.system.unwrap().kernel_line, Some(KernelLine::Newest));
}

#[test]
fn ceph_release_is_installed_upgraded_never_downgraded() {
    let live = Live {
        ceph_available: vec![21, 20],
        ..Default::default()
    };
    let p = plan(&parse("ceph: {release: umbrella}").unwrap(), &live, false);
    assert_eq!(actions(&p), ["Create ceph release"]);
    assert!(p.changes[0].details[0].contains("Umbrella (21)"));
    // not carried for this architecture / not a release
    assert_eq!(
        plan(&parse("ceph: {release: squid}").unwrap(), &live, false)
            .errors
            .len(),
        1
    );
    assert_eq!(
        plan(&parse("ceph: {release: newest}").unwrap(), &live, false)
            .errors
            .len(),
        1
    );
    let on20 = Live {
        ceph_major: Some(20),
        ceph_pinned: Some(20),
        ..live.clone()
    };
    assert!(plan(&parse("ceph: {release: '20'}").unwrap(), &on20, false).in_sync());
    let p = plan(&parse("ceph: {release: '21'}").unwrap(), &on20, false);
    assert_eq!(actions(&p), ["Update ceph release"]);
    assert!(p.changes[0].details[0].contains("upgrade Ceph Tentacle (20) -> Umbrella (21)"));
    let on21 = Live {
        ceph_major: Some(21),
        ceph_pinned: None,
        ..live.clone()
    };
    assert!(
        plan(&parse("ceph: {release: tentacle}").unwrap(), &on21, false).errors[0]
            .contains("downgraded")
    );
    assert!(
        plan(&parse("ceph: {release: umbrella}").unwrap(), &on21, false).changes[0].details[0]
            .contains("pin")
    );
    // export: the installed release by name, round trip in sync
    let back = parse(&serde_yaml::to_string(&export(&on20)).unwrap()).unwrap();
    assert_eq!(back.ceph.as_ref().unwrap().release, "tentacle");
    assert!(plan(&back, &on20, false).in_sync());
    assert!(export(&Live::default()).ceph.is_none());
}

#[test]
fn a_vm_can_name_a_pentest_template() {
    let s = parse(
        "version: 1\nvms:\n  - name: lab-kali\n    template: kali\n    network: lan\n  - name: small\n    template: kali\n    memory: 2048\n    cpus: 1\n    power: stopped\n",
    )
    .unwrap();
    let vms = s.vms.unwrap();
    let kali = crate::api::security::pentest::find_template("kali").unwrap();
    // memory/cpus absent: the template's
    assert_eq!(vms[0].memory, kali.hardware.memory_mb);
    assert_eq!(vms[0].cpus, kali.hardware.cpus);
    assert_eq!(vms[0].network.as_deref(), Some("lan"));
    // explicit values win, also cpus: 1
    assert_eq!((vms[1].memory, vms[1].cpus), (2048, 1));
    // a plain VM still defaults to one cpu
    let p = parse("version: 1\nvms:\n  - name: plain\n    memory: 512\n").unwrap();
    assert_eq!(p.vms.unwrap()[0].cpus, 1);
    // unknown template and a network without a template are refused
    assert!(parse("version: 1\nvms:\n  - name: a\n    template: nope\n")
        .unwrap_err()
        .contains("unknown pentest template"));
    assert!(
        parse("version: 1\nvms:\n  - name: a\n    memory: 512\n    network: lan\n")
            .unwrap_err()
            .contains("only used with template")
    );
}
fn web_listener_settings_are_planned_validated_and_exported() {
    use crate::web_settings::WebSettings;
    let live = Live::default();
    // the live default is the standard ports
    assert_eq!(live.web.port, 443);
    assert_eq!(live.web.http_redirect_port, Some(80));
    // absent section: unmanaged; same as live: in sync
    assert!(plan(&Spec::default(), &live, false).in_sync());
    let mut s = Spec {
        web: Some(WebSettings::default()),
        ..Default::default()
    };
    assert!(plan(&s, &live, false).in_sync());
    // an extra 8006 listener is one update with key-level details
    let mut want = WebSettings {
        extra_https_ports: vec![8006],
        ..Default::default()
    };
    s.web = Some(want.clone());
    let p = plan(&s, &live, false);
    assert_eq!(p.changes.len(), 1);
    assert_eq!(p.changes[0].kind, "web");
    assert_eq!(p.changes[0].action, Action::Update);
    let d = p.changes[0].details.join("\n");
    assert!(d.contains("extra_https_ports: [] -> [8006]"), "{d}");
    // a colliding port is a plan error, not a change
    want.extra_https_ports = vec![443];
    s.web = Some(want);
    assert!(plan(&s, &live, false).errors[0].contains("used twice"));
    // export carries the live listeners and round-trips through YAML
    let y = serde_yaml::to_string(&export(&live)).unwrap();
    assert!(y.contains("web:"), "{y}");
    let back: Spec = serde_yaml::from_str(&y).unwrap();
    assert!(plan(&back, &live, false).in_sync());
}

// ------------------------------------------------------------ maintenance

fn maint_live() -> Live {
    let mut live = Live {
        cluster_maintenance: Some(ClusterMaintenanceSpec::default()),
        ..Default::default()
    };
    live.node_maintenance.insert(
        "na".into(),
        NodeMaintenanceSpec {
            enabled: false,
            return_policy: None,
        },
    );
    live.node_maintenance.insert(
        "nb".into(),
        NodeMaintenanceSpec {
            enabled: true,
            return_policy: Some(ReturnPolicy::None),
        },
    );
    live.nodes_unreachable.insert("nc".into());
    live
}

#[test]
fn cluster_and_node_maintenance_are_planned_and_exported() {
    let spec = parse(
        r#"
version: 1
cluster:
  maintenance:
    return_policy: rebalance
nodes:
  na:
    maintenance: {enabled: true, return_policy: origin}
  nb:
    maintenance: {enabled: true, return_policy: origin}
"#,
    )
    .unwrap();
    let p = plan(&spec, &maint_live(), false);
    assert!(p.errors.is_empty(), "{:?}", p.errors);
    let got: Vec<(String, String, Vec<String>)> = p
        .changes
        .iter()
        .map(|c| (c.kind.clone(), c.name.clone(), c.details.clone()))
        .collect();
    assert_eq!(got[0].0, "cluster", "cluster settings first");
    assert_eq!(
        got[0].2,
        vec!["return_policy: origin -> rebalance".to_string()]
    );
    let na = got.iter().find(|c| c.1 == "na").unwrap();
    assert_eq!(na.0, "node_maintenance");
    assert_eq!(na.2, vec!["enabled: false -> true".to_string()]);
    let nb = got.iter().find(|c| c.1 == "nb").unwrap();
    assert!(nb.2[0].contains("return_policy"), "{:?}", nb.2);
    assert_eq!(
        p.changes.last().unwrap().kind,
        "node_maintenance",
        "maintenance last"
    );

    // export -> plan is a no-op, through YAML
    let live = maint_live();
    let exported = export(&live);
    let text = serde_yaml::to_string(&exported).unwrap();
    assert!(text.contains("return_policy: origin"), "{text}");
    let again = parse(&text).unwrap();
    assert!(
        plan(&again, &live, false).in_sync(),
        "{:?}",
        plan(&again, &live, false)
    );
}

#[test]
fn node_maintenance_errors_name_the_problem() {
    let spec = parse(
        r#"
version: 1
nodes:
  nc: {maintenance: {enabled: true}}
  zz: {maintenance: {enabled: true}}
"#,
    )
    .unwrap();
    let p = plan(&spec, &maint_live(), false);
    assert_eq!(p.errors.len(), 2, "{:?}", p.errors);
    assert!(p.errors.iter().any(|e| e.contains("nc does not answer")));
    assert!(p
        .errors
        .iter()
        .any(|e| e.contains("no member with that name")));
    // a server without clustering refuses the sections
    let p = plan(&spec, &Live::default(), false);
    assert!(
        p.errors.iter().all(|e| e.contains("USE=cluster")),
        "{:?}",
        p.errors
    );
    assert!(parse("version: 1\ncluster: {maintenance: {return_policy: back}}").is_err());
}

#[test]
fn management_network_is_exported_planned_for_next_boot_and_validated() {
    let rec: crate::api::mgmt_net::MgmtRecord = serde_json::from_str(
        r#"{"interfaces":["eth0","eth1"],"vlan":42,"address_interface":"bond0.42","mode":"dhcp","stack":"dhcpcd",
            "bond":{"name":"bond0","mode":"802.3ad","miimon":100,"xmit_hash_policy":"layer3+4","lacp_rate":"fast"}}"#,
    )
    .unwrap();
    let live = Live {
        management_network: Some(rec.clone()),
        ..Default::default()
    };
    let y = serde_yaml::to_string(&export(&live)).unwrap();
    assert!(y.contains("management_network:"), "{y}");
    assert!(y.contains("802.3ad"), "{y}");
    let back: Spec = serde_yaml::from_str(&y).unwrap();
    assert!(plan(&back, &live, false).in_sync());
    // stack / address_interface are the node's bookkeeping, not desired state
    let mut same = rec.clone();
    same.stack = None;
    same.address_interface = String::new();
    let s = Spec {
        management_network: Some(same),
        ..Default::default()
    };
    assert!(plan(&s, &live, false).in_sync());
    let mut want = rec.clone();
    want.vlan = Some(7);
    let s = Spec {
        management_network: Some(want),
        ..Default::default()
    };
    let p = plan(&s, &live, false);
    assert_eq!(p.changes.len(), 1);
    assert_eq!(p.changes[0].kind, "management_network");
    let d = p.changes[0].details.join("\n");
    assert!(
        d.contains("vlan: 42 -> 7") && d.contains("next boot"),
        "{d}"
    );
    let mut bad = rec.clone();
    bad.vlan = Some(5000);
    let s = Spec {
        management_network: Some(bad),
        ..Default::default()
    };
    assert!(plan(&s, &live, false).errors[0].contains("management_network"));
    // a node without a record cannot take one from a spec
    let s = Spec {
        management_network: Some(rec),
        ..Default::default()
    };
    assert!(plan(&s, &Live::default(), false).errors[0].contains("no recorded management link"));
}

#[test]
fn notification_matchers_are_planned_validated_pruned_and_exported() {
    use horcrux_common::notify::{MatchNode, Matcher, Severity};
    let live_m = Matcher {
        id: "x1".into(),
        name: "old".into(),
        targets: vec!["hook".into()],
        all_channels: false,
        ..Matcher::default_matcher()
    };
    let live = Live {
        matchers: vec![live_m.clone()],
        channel_names: vec!["hook".into(), "mail".into()],
        ..Default::default()
    };
    // unchanged (ids are not part of the spec) -> no change
    let mut same = live_m.clone();
    same.id = String::new();
    let s = Spec {
        notification_matchers: Some(vec![same.clone()]),
        ..Default::default()
    };
    assert!(plan(&s, &live, false).changes.is_empty());
    // a new matcher and a changed one
    let mut changed = same.clone();
    changed.invert = true;
    let fresh = Matcher {
        name: "warnings".into(),
        children: vec![MatchNode::Severity {
            invert: false,
            levels: vec![],
            min: Some(Severity::Warning),
        }],
        targets: vec!["mail".into()],
        all_channels: false,
        ..Matcher::default_matcher()
    };
    let s = Spec {
        notification_matchers: Some(vec![changed, fresh.clone()]),
        ..Default::default()
    };
    let p = plan(&s, &live, false);
    assert!(p.errors.is_empty(), "{:?}", p.errors);
    let got: Vec<_> = p
        .changes
        .iter()
        .map(|c| (c.kind.as_str(), c.name.as_str(), c.action))
        .collect();
    assert!(
        got.contains(&("notification_matcher", "old", Action::Update)),
        "{got:?}"
    );
    assert!(
        got.contains(&("notification_matcher", "warnings", Action::Create)),
        "{got:?}"
    );
    // prune removes matchers the spec lacks
    let s = Spec {
        notification_matchers: Some(vec![fresh.clone()]),
        ..Default::default()
    };
    let p = plan(&s, &live, true);
    assert!(p
        .changes
        .iter()
        .any(|c| c.name == "old" && c.action == Action::Delete));
    assert!(!plan(&s, &live, false)
        .changes
        .iter()
        .any(|c| c.action == Action::Delete));
    // a target that is not a channel, and a bad regex, are plan errors
    let mut bad = fresh.clone();
    bad.targets = vec!["nope".into()];
    bad.children = vec![MatchNode::Field {
        invert: false,
        field: "title".into(),
        regex: "(".into(),
    }];
    let s = Spec {
        notification_matchers: Some(vec![bad]),
        ..Default::default()
    };
    let e = plan(&s, &live, false).errors.join(";");
    assert!(
        e.contains("not a notification channel") && e.contains("invalid regex"),
        "{e}"
    );
    // export carries them, without ids, and round-trips through YAML
    let ex = export(&live);
    let y = serde_yaml::to_string(&ex).unwrap();
    assert!(y.contains("notification_matchers:"), "{y}");
    let back: Spec = serde_yaml::from_str(&y).unwrap();
    assert_eq!(back.notification_matchers.unwrap()[0].id, "");
}
