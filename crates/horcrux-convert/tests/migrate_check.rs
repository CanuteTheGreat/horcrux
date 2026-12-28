//! `horcrux role migrate check` on synthetic installed hosts: read-only, plain words, honest about what will not work.

use horcrux_convert::migrate::check::{self, render_text};
use horcrux_convert::migrate::inventory::*;
use horcrux_convert::plan::Verdict;
use horcrux_convert::probe::Probe;
use horcrux_convert::role::RoleConfig;
use std::fs;
use std::path::Path;

// ---------- synthetic hosts ----------

fn w(root: &Path, p: &str, c: &str) {
    let f = root.join(p.trim_start_matches('/'));
    fs::create_dir_all(f.parent().unwrap()).unwrap();
    fs::write(f, c).unwrap();
}

fn link(root: &Path, p: &str, target: &str) {
    let f = root.join(p.trim_start_matches('/'));
    fs::create_dir_all(f.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(target, f).unwrap();
}

fn pci(root: &Path, addr: &str, class: &str, ven: &str, dev: &str, group: Option<u32>) {
    let b = format!("/sys/bus/pci/devices/{addr}");
    w(root, &format!("{b}/class"), &format!("{class}\n"));
    w(root, &format!("{b}/vendor"), &format!("{ven}\n"));
    w(root, &format!("{b}/device"), &format!("{dev}\n"));
    if let Some(g) = group {
        link(
            root,
            &format!("{b}/iommu_group"),
            &format!("../../../kernel/iommu_groups/{g}"),
        );
        w(
            root,
            &format!("/sys/kernel/iommu_groups/{g}/devices/{addr}"),
            "",
        );
    }
}

/// A healthy machine: VT-x, IOMMU with remapping, TPM2, UEFI, ZFS root, horcrux-be, one NIC and one USB controller in own groups.
fn good_host(root: &Path) {
    w(root, "/etc/hostname", "synthetic\n");
    w(
        root,
        "/proc/cpuinfo",
        "processor : 0\nflags : fpu vmx sse\n",
    );
    w(root, "/sys/class/iommu/dmar0/x", "");
    w(
        root,
        "/dmesg.txt",
        "DMAR-IR: Enabled IRQ remapping in x2apic mode\n",
    );
    w(root, "/sys/class/tpm/tpm0/tpm_version_major", "2\n");
    fs::create_dir_all(root.join("sys/firmware/efi")).unwrap();
    w(
        root,
        "/sys/firmware/efi/efivars/SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c",
        "\x06\0\0\0\x01",
    );
    w(root, "/proc/mounts", "rpool/ROOT/default / zfs rw 0 0\n");
    w(root, "/usr/bin/horcrux-be", "#!/bin/sh\n");
    w(root, "/boot/keep", "");
    w(root, "/proc/meminfo", "MemTotal:       16777216 kB\n");
    w(root, "/etc/horcrux/zfs-encrypted", "");
    pci(
        root,
        "0000:00:1f.6",
        "0x020000",
        "0x8086",
        "0x15bb",
        Some(5),
    );
    pci(
        root,
        "0000:00:14.0",
        "0x0c0330",
        "0x8086",
        "0xa36d",
        Some(6),
    );
    pci(
        root,
        "0000:00:02.0",
        "0x030000",
        "0x8086",
        "0x3e92",
        Some(1),
    );
}

fn vm(id: &str, name: &str) -> Guest {
    Guest {
        id: id.into(),
        name: name.into(),
        kind: GuestKind::Vm,
        runtime: "qemu".into(),
        running: true,
        nics: vec![GuestNic {
            bridge: "vmbr0".into(),
            macvtap: false,
            mac: Some("52:54:00:00:00:01".into()),
            vlan: None,
        }],
        hostpci: vec![],
        usb: vec![],
        disks: vec![GuestDisk {
            path: "/var/lib/horcrux/vms/a.qcow2".into(),
            size_bytes: 10 << 30,
            pool: None,
        }],
        snapshots: 2,
        host_ports: vec![],
        ha: false,
        memory_mb: 2048,
    }
}

fn host_with_bridge(root: &Path) {
    good_host(root);
    // vmbr0 enslaves eno1, which is the NIC at 0000:00:1f.6
    link(
        root,
        "/sys/class/net/eno1/device",
        "../../../bus/pci/devices/0000:00:1f.6",
    );
}

fn cfg() -> RoleConfig {
    let mut c = RoleConfig::occlumency("cli");
    c.accept_network_loss = true;
    c
}

fn base_inv() -> Inventory {
    Inventory {
        guests: vec![vm("100", "web"), vm("101", "db")],
        bridges: vec![Bridge {
            name: "vmbr0".into(),
            ports: vec!["eno1".into()],
            host_ip: true,
        }],
        pools: vec![Pool {
            id: "local".into(),
            kind: "zfs".into(),
            path: "/rpool/vms".into(),
        }],
        backup_jobs: 2,
        firewall_rules: 7,
        ..Inventory::default()
    }
}

#[test]
fn plain_installed_host_can_do_it_and_says_what_changes() {
    let d = tempfile::tempdir().unwrap();
    host_with_bridge(d.path());
    let p = Probe::new(d.path());
    let r = check::run(&p, &base_inv(), &cfg());
    let text = render_text(&r);
    assert_ne!(r.verdict, Verdict::NoGo, "{text}");
    assert_eq!(r.guests.len(), 2);
    assert!(r
        .guests
        .iter()
        .all(|g| g.becomes == "domain" && g.default_label == "untrusted"));
    assert!(text.contains("UNTRUSTED"), "{text}");
    assert!(
        text.contains("bridge vmbr0 carries this host's own address"),
        "{text}"
    );
    assert!(text.contains("Nothing has been changed."));
    // running guests are down from stop until the host is back: stated as an estimate
    assert!(
        r.guests.iter().all(|g| g.down_secs_est == 0),
        "adopting stops no guest"
    );
    assert!(r.downtime.iter().any(|d| d.starts_with("none")));
    assert!(r.space.need_bytes > 4 << 30);
}

#[test]
fn check_changes_nothing() {
    let d = tempfile::tempdir().unwrap();
    host_with_bridge(d.path());
    let snap = |p: &Path| {
        let mut v = vec![];
        let mut st = vec![p.to_path_buf()];
        while let Some(x) = st.pop() {
            if x.is_dir() {
                for e in fs::read_dir(&x).unwrap() {
                    st.push(e.unwrap().path());
                }
            }
            v.push((x.clone(), fs::read(&x).ok()));
        }
        v.sort();
        v
    };
    let before = snap(d.path());
    let _ = check::run(&Probe::new(d.path()), &base_inv(), &cfg());
    assert_eq!(before, snap(d.path()));
}

#[test]
fn passthrough_macvtap_container_storage_and_cluster_are_each_named() {
    let d = tempfile::tempdir().unwrap();
    host_with_bridge(d.path());
    let mut inv = base_inv();
    inv.guests[0].hostpci = vec!["0000:00:02.0".into()];
    inv.guests[1].usb = vec!["046d:c52b".into()];
    let mut mv = vm("102", "tv");
    mv.nics[0].macvtap = true;
    mv.nics[0].bridge = "eno1".into();
    inv.guests.push(mv);
    inv.guests.push(Guest {
        kind: GuestKind::Container,
        runtime: "docker".into(),
        id: "c1".into(),
        name: "grafana".into(),
        host_ports: vec![3000],
        nics: vec![],
        disks: vec![],
        ..vm("c1", "grafana")
    });
    inv.pools.push(Pool {
        id: "nas".into(),
        kind: "nfs".into(),
        path: "10.0.0.5:/x".into(),
    });
    inv.cluster = Some(Cluster {
        nodes: 3,
        node_name: "n1".into(),
        quorum_margin: Some(1),
        peer_roles: vec![],
    });
    let r = check::run(&Probe::new(d.path()), &inv, &cfg());
    let areas: Vec<&str> = r.will_not_work.iter().map(|i| i.area.as_str()).collect();
    for a in ["gpu", "usb", "bridge", "container", "storage", "cluster"] {
        assert!(areas.contains(&a), "missing {a}: {areas:?}");
    }
    // in a cluster the container stays a workload on a server node and does not block
    let c = r.guests.iter().find(|g| g.id == "c1").unwrap();
    assert_eq!(c.becomes, "server-workload");
    assert!(
        r.will_not_work.iter().all(|i| !i.blocks),
        "{}",
        render_text(&r)
    );
    assert_eq!(r.verdict, Verdict::GoWithWarnings);
}

#[test]
fn lost_quorum_or_no_zfs_is_not_possible_and_says_why_but_foreign_containers_are_not_a_dead_end() {
    let d = tempfile::tempdir().unwrap();
    host_with_bridge(d.path());
    let mut inv = base_inv();
    inv.guests.push(Guest {
        kind: GuestKind::Container,
        runtime: "podman".into(),
        id: "c1".into(),
        name: "x".into(),
        nics: vec![],
        ..vm("c1", "x")
    });
    let r = check::run(&Probe::new(d.path()), &inv, &cfg());
    // a lone node with a container the owner started: listed with a clear sentence, NOT a refusal
    assert_ne!(r.verdict, Verdict::NoGo, "{}", render_text(&r));
    let it = r
        .will_not_work
        .iter()
        .find(|i| i.area == "container")
        .expect("the container is listed");
    assert!(!it.blocks);
    assert!(it.what.contains("stays exactly as it is"), "{}", it.what);
    assert!(it.fix.contains("keeps running"), "{}", it.fix);
    let c = r.guests.iter().find(|g| g.id == "c1").unwrap();
    assert_eq!(c.becomes, "server-workload");

    let mut inv = base_inv();
    inv.cluster = Some(Cluster {
        nodes: 3,
        node_name: "n1".into(),
        quorum_margin: Some(0),
        peer_roles: vec![],
    });
    let r = check::run(&Probe::new(d.path()), &inv, &cfg());
    assert_eq!(r.verdict, Verdict::NoGo);
    assert!(render_text(&r).contains("without quorum"));

    inv.cluster.as_mut().unwrap().quorum_margin = None;
    let r = check::run(&Probe::new(d.path()), &inv, &cfg());
    assert_eq!(r.verdict, Verdict::NoGo);
    assert!(render_text(&r).contains("quorum margin is not known"));

    let d2 = tempfile::tempdir().unwrap();
    host_with_bridge(d2.path());
    fs::write(d2.path().join("proc/mounts"), "/dev/sda2 / ext4 rw 0 0\n").unwrap();
    let r = check::run(&Probe::new(d2.path()), &base_inv(), &cfg());
    assert_eq!(r.verdict, Verdict::NoGo);
    assert!(render_text(&r).contains("no safe way back"));
}

#[test]
fn report_json_is_versioned_and_roundtrips() {
    let d = tempfile::tempdir().unwrap();
    host_with_bridge(d.path());
    let r = check::run(&Probe::new(d.path()), &base_inv(), &cfg());
    let j = serde_json::to_string(&r).unwrap();
    let back: check::MigrateReport = serde_json::from_str(&j).unwrap();
    assert_eq!(back, r);
    assert_eq!(back.schema_version, 2);
}
