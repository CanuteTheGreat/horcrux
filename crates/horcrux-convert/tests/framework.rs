//! Framework tests: synthetic-host preflight goldens (design 11.7 (7)) and the rollback contract against a test double
//! (11.7 (2): kill after each stage marker, resume or rollback must end consistent). The double only records; it mutates nothing.

use horcrux_convert::engine::{Adapter, Engine, EngineError, StageCtx};
use horcrux_convert::plan::{self, Change, Verdict};
use horcrux_convert::preflight::{self, Check, Options, Status};
use horcrux_convert::probe::Probe;
use horcrux_convert::state::{self, Phase, StageStatus};
use std::cell::RefCell;
use std::fs;
use std::path::Path;
use std::rc::Rc;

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

fn status_of(cs: &[Check], id: &str) -> Status {
    cs.iter()
        .find(|c| c.id == id)
        .unwrap_or_else(|| {
            panic!(
                "no check {id}: {:?}",
                cs.iter().map(|c| &c.id).collect::<Vec<_>>()
            )
        })
        .status
}

fn opts() -> Options {
    Options {
        min_ram_mib: 4096,
        ..Options::default()
    }
}

#[test]
fn healthy_host_is_go() {
    let d = tempfile::tempdir().unwrap();
    good_host(d.path());
    let cs = preflight::run_all(&Probe::new(d.path()), &opts());
    let bad: Vec<_> = cs
        .iter()
        .filter(|c| c.status != Status::Ok)
        .map(|c| (&c.id, &c.evidence))
        .collect();
    assert!(bad.is_empty(), "{bad:?}");
    assert_eq!(plan::verdict_of(&cs), Verdict::Go);
    assert_eq!(status_of(&cs, "device.0000:00:1f.6"), Status::Ok);
    assert_eq!(status_of(&cs, "device.0000:00:14.0"), Status::Ok);
}

#[test]
fn no_iommu_is_no_go() {
    let d = tempfile::tempdir().unwrap();
    good_host(d.path());
    fs::remove_dir_all(d.path().join("sys/class/iommu")).unwrap();
    fs::remove_dir_all(d.path().join("sys/kernel/iommu_groups")).unwrap();
    w(d.path(), "/dmesg.txt", "");
    let cs = preflight::run_all(&Probe::new(d.path()), &opts());
    assert_eq!(status_of(&cs, "iommu.enabled"), Status::Block);
    assert_eq!(status_of(&cs, "iommu.irq_remap"), Status::Block);
    assert_eq!(plan::verdict_of(&cs), Verdict::NoGo);
}

#[test]
fn shared_iommu_group_blocks_that_device_only() {
    let d = tempfile::tempdir().unwrap();
    good_host(d.path());
    // laptop pattern: Wi-Fi (claimed) shares group 7 with the host's NVMe controller
    pci(
        d.path(),
        "0000:02:00.0",
        "0x028000",
        "0x8086",
        "0x2725",
        Some(7),
    );
    pci(
        d.path(),
        "0000:03:00.0",
        "0x010802",
        "0x144d",
        "0xa808",
        Some(7),
    );
    let cs = preflight::run_all(&Probe::new(d.path()), &opts());
    assert_eq!(status_of(&cs, "device.0000:02:00.0"), Status::Block);
    assert!(cs
        .iter()
        .find(|c| c.id == "device.0000:02:00.0")
        .unwrap()
        .evidence
        .contains("0000:03:00.0"));
    assert_eq!(status_of(&cs, "device.0000:00:1f.6"), Status::Ok);
    // a bridge in the group is not a blocker
    pci(
        d.path(),
        "0000:00:1c.0",
        "0x060400",
        "0x8086",
        "0x1c10",
        Some(5),
    );
    let cs = preflight::run_all(&Probe::new(d.path()), &opts());
    assert_eq!(status_of(&cs, "device.0000:00:1f.6"), Status::Ok);
    // the same group is fine once the other member is claimed too (two NICs in one group)
    pci(
        d.path(),
        "0000:04:00.0",
        "0x020000",
        "0x10ec",
        "0x8168",
        Some(5),
    );
    let cs = preflight::run_all(&Probe::new(d.path()), &opts());
    assert_eq!(status_of(&cs, "device.0000:00:1f.6"), Status::Ok);
}

#[test]
fn device_without_group_and_host_owned_exception() {
    let d = tempfile::tempdir().unwrap();
    good_host(d.path());
    pci(
        d.path(),
        "0000:05:00.0",
        "0x020000",
        "0x10ec",
        "0x8125",
        None,
    );
    let cs = preflight::run_all(&Probe::new(d.path()), &opts());
    assert_eq!(status_of(&cs, "device.0000:05:00.0"), Status::Block);
    let mut o = opts();
    o.host_owned.push("0000:05:00.0".into());
    let cs = preflight::run_all(&Probe::new(d.path()), &o);
    assert!(cs.iter().all(|c| c.id != "device.0000:05:00.0"));
}

#[test]
fn non_zfs_root_blocks() {
    let d = tempfile::tempdir().unwrap();
    good_host(d.path());
    w(d.path(), "/proc/mounts", "/dev/sda2 / xfs rw 0 0\n");
    let cs = preflight::run_all(&Probe::new(d.path()), &opts());
    assert_eq!(status_of(&cs, "disk.zfs_root"), Status::Block);
    assert_eq!(plan::verdict_of(&cs), Verdict::NoGo);
}

#[test]
fn self_cut_is_marked_and_blocks_without_console() {
    let d = tempfile::tempdir().unwrap();
    good_host(d.path());
    w(d.path(), "/proc/net/route", "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\nenp0s31f6\t00000000\t0100A8C0\t0003\t0\t0\t100\t00000000\n");
    link(
        d.path(),
        "/sys/class/net/enp0s31f6/device",
        "../../../bus/pci/devices/0000:00:1f.6",
    );
    let mut o = opts();
    let cs = preflight::run_all(&Probe::new(d.path()), &o);
    assert_eq!(status_of(&cs, "net.self_cut"), Status::Warn);
    assert!(cs
        .iter()
        .find(|c| c.id == "net.self_cut")
        .unwrap()
        .evidence
        .contains("SELF-CUT RISK"));
    o.session_over_network = true;
    assert_eq!(
        status_of(
            &preflight::run_all(&Probe::new(d.path()), &o),
            "net.self_cut"
        ),
        Status::Block
    );
    o.oob_console = true;
    assert_eq!(
        status_of(
            &preflight::run_all(&Probe::new(d.path()), &o),
            "net.self_cut"
        ),
        Status::Warn
    );
}

#[test]
fn kernel_fragment_comparison() {
    let frag = "CONFIG_VFIO=y\nCONFIG_VFIO_PCI=m\n# CONFIG_KEXEC is not set\nCONFIG_INIT_ON_ALLOC_DEFAULT_ON=y\n";
    assert!(preflight::config_gaps("CONFIG_VFIO=y\nCONFIG_VFIO_PCI=y\n# CONFIG_KEXEC is not set\nCONFIG_INIT_ON_ALLOC_DEFAULT_ON=y\n", frag).is_empty());
    let gaps = preflight::config_gaps("CONFIG_VFIO=m\nCONFIG_KEXEC=y\n", frag);
    assert_eq!(
        gaps,
        vec![
            "CONFIG_VFIO=y",
            "CONFIG_VFIO_PCI=m",
            "CONFIG_KEXEC=n",
            "CONFIG_INIT_ON_ALLOC_DEFAULT_ON=y"
        ]
    );
    let d = tempfile::tempdir().unwrap();
    good_host(d.path());
    w(d.path(), "/config", "CONFIG_VFIO=m\n");
    let mut o = opts();
    o.fragment = Some(frag.into());
    assert_eq!(
        status_of(
            &preflight::run_all(&Probe::new(d.path()), &o),
            "kernel.config"
        ),
        Status::Warn
    );
}

#[test]
fn host_listeners_and_cluster_are_warnings() {
    let d = tempfile::tempdir().unwrap();
    good_host(d.path());
    w(d.path(), "/proc/net/tcp", "  sl  local_address rem_address   st\n   0: 00000000:1F90 00000000:0000 0A 0\n   1: 0100007F:0035 00000000:0000 0A 0\n");
    w(d.path(), "/etc/horcrux/cluster.json", "{}");
    let cs = preflight::run_all(&Probe::new(d.path()), &opts());
    let hp = cs.iter().find(|c| c.id == "conflicts.host_ports").unwrap();
    assert_eq!(hp.status, Status::Warn);
    assert!(hp.evidence.contains("8080") && !hp.evidence.contains("53"));
    assert_eq!(status_of(&cs, "cluster.membership"), Status::Warn);
    assert_eq!(plan::verdict_of(&cs), Verdict::GoWithWarnings);
}

#[test]
fn report_text_and_hash() {
    let d = tempfile::tempdir().unwrap();
    good_host(d.path());
    let cs = preflight::run_all(&Probe::new(d.path()), &opts());
    let h1 = plan::inputs_hash(&cs);
    assert_eq!(h1, plan::inputs_hash(&cs));
    let mut cs2 = cs.clone();
    cs2[0].evidence.push('x');
    assert_ne!(h1, plan::inputs_hash(&cs2));
}

// ---------- the rollback contract ----------

#[derive(Default)]
struct World {
    /// stages currently applied on the "host" (a log the double mutates instead of a machine)
    applied: Vec<String>,
    /// stage name at which the next call panics (simulated crash after the running marker)
    crash_at: Option<String>,
    fail_at: Option<String>,
    rollbacks: Vec<String>,
    reboots: u32,
}

struct Double {
    w: Rc<RefCell<World>>,
    checks: Vec<Check>,
}

impl Double {
    fn go(&self, name: &str) -> Result<(), String> {
        let mut w = self.w.borrow_mut();
        if w.crash_at.as_deref() == Some(name) {
            w.crash_at = None;
            drop(w);
            panic!("simulated crash in {name}");
        }
        if w.fail_at.as_deref() == Some(name) {
            return Err(format!("injected failure in {name}"));
        }
        if !w.applied.iter().any(|a| a == name) {
            w.applied.push(name.into());
        }
        Ok(())
    }
}

impl Adapter for Double {
    fn product(&self) -> &str {
        "horcrux"
    }
    fn from(&self) -> &str {
        "server"
    }
    fn to(&self) -> &str {
        "double"
    }
    fn preflight(&self, _p: &Probe) -> Vec<Check> {
        self.checks.clone()
    }
    fn plan(&self, _c: &[Check]) -> Vec<Change> {
        vec![Change::new("file", "/etc/x", "written")]
    }
    fn snapshot(&mut self, ctx: &mut StageCtx) -> Result<(), String> {
        self.go("snapshot")?;
        ctx.state.be_names = vec!["pre-convert-1".into()];
        Ok(())
    }
    fn stage(&mut self, _c: &mut StageCtx) -> Result<(), String> {
        self.go("stage")
    }
    fn apply_stages(&self) -> Vec<String> {
        vec!["a1".into(), "a2".into(), "a3".into()]
    }
    fn apply(&mut self, s: &str, _c: &mut StageCtx) -> Result<(), String> {
        self.go(s)
    }
    fn reboot_after(&self) -> Option<String> {
        Some("a2".into())
    }
    fn verify(&mut self, _c: &mut StageCtx) -> Result<(), String> {
        self.go("verify")
    }
    fn rollback(&mut self, s: &str, _c: &mut StageCtx) -> Result<(), String> {
        let mut w = self.w.borrow_mut();
        w.rollbacks.push(s.into());
        w.applied.retain(|a| a != s);
        Ok(())
    }
}

fn engine(dir: &Path) -> (Engine<Double>, Rc<RefCell<World>>) {
    let w = Rc::new(RefCell::new(World::default()));
    let checks = vec![Check::new("x.ok", Status::Ok, "fine", "")];
    (
        Engine::new(
            dir,
            Double {
                w: w.clone(),
                checks,
            },
            Probe::new(dir),
        ),
        w,
    )
}

const ALL: [&str; 6] = ["snapshot", "stage", "a1", "a2", "a3", "verify"];

#[test]
fn happy_path_stops_at_awaiting_reboot_then_resumes_to_done() {
    let d = tempfile::tempdir().unwrap();
    let (mut e, w) = engine(d.path());
    let r = e.plan().unwrap();
    assert_eq!(r.verdict, Verdict::Go);
    assert!(plan::render_text(&r).contains("VERDICT: GO"));
    // planned state exists, rollback is not available (nothing ran)
    assert!(matches!(
        e.rollback(&r.id),
        Err(EngineError::NotAvailable(Phase::Planned))
    ));
    let st = e.apply(&r.id).unwrap();
    assert_eq!(st.phase, Phase::AwaitingReboot);
    assert!(st.reboot_needed);
    assert_eq!(w.borrow().applied, ["snapshot", "stage", "a1", "a2"]);
    assert_eq!(w.borrow().reboots, 0, "the engine never reboots");
    // state persisted
    let on_disk = state::load(d.path(), &r.id).unwrap();
    assert_eq!(on_disk.phase, Phase::AwaitingReboot);
    assert_eq!(on_disk.be_names, ["pre-convert-1"]);
    let st = e.resume(&r.id).unwrap();
    assert_eq!(st.phase, Phase::Done);
    assert_eq!(w.borrow().applied, ALL);
    assert!(st.stages.iter().all(|s| s.status == StageStatus::Done));
    // rollback is gone after done; the old BE is kept seven days
    assert!(matches!(
        e.rollback(&r.id),
        Err(EngineError::NotAvailable(Phase::Done))
    ));
    assert!(!state::be_deletable(&st, st.updated + 6 * 24 * 3600));
    assert!(state::be_deletable(&st, st.updated + 7 * 24 * 3600));
}

#[test]
fn no_go_and_stale_plans_are_refused() {
    let d = tempfile::tempdir().unwrap();
    let (mut e, w) = engine(d.path());
    e.adapter.checks = vec![Check::new("iommu.enabled", Status::Block, "none", "enable")];
    let r = e.plan().unwrap();
    assert_eq!(r.verdict, Verdict::NoGo);
    assert!(matches!(e.apply(&r.id), Err(EngineError::NoGo(_))));
    assert!(w.borrow().applied.is_empty());
    e.adapter.checks = vec![Check::new("x.ok", Status::Ok, "fine", "")];
    let r = e.plan().unwrap();
    e.adapter.checks = vec![Check::new("x.ok", Status::Ok, "changed", "")];
    assert!(matches!(e.apply(&r.id), Err(EngineError::Stale { .. })));
    assert!(w.borrow().applied.is_empty());
}

#[test]
fn only_one_active_conversion() {
    let d = tempfile::tempdir().unwrap();
    let (mut e, _w) = engine(d.path());
    let r1 = e.plan().unwrap();
    e.apply(&r1.id).unwrap(); // awaiting-reboot, active
    let r2 = e.plan().unwrap();
    assert!(matches!(e.apply(&r2.id), Err(EngineError::Busy(_))));
}

#[test]
fn failure_at_each_stage_leaves_rollback_available_and_restores_the_original() {
    for fail in ALL {
        let d = tempfile::tempdir().unwrap();
        let (mut e, w) = engine(d.path());
        let r = e.plan().unwrap();
        w.borrow_mut().fail_at = Some(fail.into());
        let mut res = e.apply(&r.id);
        if res.is_ok() {
            // failure is after the reboot stop: resume to hit it
            res = e.resume(&r.id);
        }
        assert!(
            matches!(res, Err(EngineError::Stage { .. })),
            "{fail}: {res:?}"
        );
        let st = state::load(d.path(), &r.id).unwrap();
        assert_eq!(st.phase, Phase::Failed, "{fail}");
        assert!(st.phase.rollback_available());
        let st = e.rollback(&r.id).unwrap();
        assert_eq!(st.phase, Phase::RolledBack, "{fail}");
        assert!(
            w.borrow().applied.is_empty(),
            "{fail}: {:?}",
            w.borrow().applied
        );
    }
}

#[test]
fn crash_after_each_stage_marker_resumes_or_rolls_back() {
    for crash in ALL {
        for then_rollback in [false, true] {
            let d = tempfile::tempdir().unwrap();
            let (mut e, w) = engine(d.path());
            let r = e.plan().unwrap();
            w.borrow_mut().crash_at = Some(crash.into());
            let id = r.id.clone();
            let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let first = e.apply(&id);
                if first
                    .as_ref()
                    .is_ok_and(|s| s.phase == Phase::AwaitingReboot)
                {
                    let _ = e.resume(&id);
                }
            }));
            assert!(out.is_err(), "{crash} should have crashed");
            // a fresh process: new engine, same state dir, same world
            let w2 = w.clone();
            let mut e2 = Engine::new(
                d.path(),
                Double {
                    w: w2.clone(),
                    checks: vec![Check::new("x.ok", Status::Ok, "fine", "")],
                },
                Probe::new(d.path()),
            );
            let st = state::load(d.path(), &id).unwrap();
            let running = st.stages.iter().find(|s| s.name == crash).unwrap();
            assert_eq!(
                running.status,
                StageStatus::Running,
                "{crash}: marker written before the stage ran"
            );
            if then_rollback {
                let st = e2.rollback(&id).unwrap();
                assert_eq!(st.phase, Phase::RolledBack);
                assert!(
                    w2.borrow().applied.is_empty(),
                    "{crash}: {:?}",
                    w2.borrow().applied
                );
            } else {
                let mut st = e2.resume(&id).unwrap();
                if st.phase == Phase::AwaitingReboot {
                    st = e2.resume(&id).unwrap();
                }
                assert_eq!(st.phase, Phase::Done, "{crash}");
                assert_eq!(w2.borrow().applied, ALL);
            }
        }
    }
}

#[test]
fn failed_rollback_stage_is_retryable() {
    struct Flaky(Double, u32);
    impl Adapter for Flaky {
        fn product(&self) -> &str {
            self.0.product()
        }
        fn from(&self) -> &str {
            self.0.from()
        }
        fn to(&self) -> &str {
            self.0.to()
        }
        fn preflight(&self, p: &Probe) -> Vec<Check> {
            self.0.preflight(p)
        }
        fn plan(&self, c: &[Check]) -> Vec<Change> {
            self.0.plan(c)
        }
        fn snapshot(&mut self, c: &mut StageCtx) -> Result<(), String> {
            self.0.snapshot(c)
        }
        fn stage(&mut self, c: &mut StageCtx) -> Result<(), String> {
            self.0.stage(c)
        }
        fn apply_stages(&self) -> Vec<String> {
            self.0.apply_stages()
        }
        fn reboot_after(&self) -> Option<String> {
            self.0.reboot_after()
        }
        fn apply(&mut self, s: &str, c: &mut StageCtx) -> Result<(), String> {
            self.0.apply(s, c)
        }
        fn verify(&mut self, c: &mut StageCtx) -> Result<(), String> {
            self.0.verify(c)
        }
        fn rollback(&mut self, s: &str, c: &mut StageCtx) -> Result<(), String> {
            if s == "a1" && self.1 == 0 {
                self.1 += 1;
                return Err("busy".into());
            }
            self.0.rollback(s, c)
        }
    }
    let d = tempfile::tempdir().unwrap();
    let w = Rc::new(RefCell::new(World::default()));
    let dbl = Double {
        w: w.clone(),
        checks: vec![Check::new("x.ok", Status::Ok, "fine", "")],
    };
    let mut e = Engine::new(d.path(), Flaky(dbl, 0), Probe::new(d.path()));
    let r = e.plan().unwrap();
    e.apply(&r.id).unwrap();
    assert!(matches!(
        e.rollback(&r.id),
        Err(EngineError::RollbackFailed { .. })
    ));
    assert_eq!(
        state::load(d.path(), &r.id).unwrap().phase,
        Phase::RollingBack
    );
    let st = e.rollback(&r.id).unwrap();
    assert_eq!(st.phase, Phase::RolledBack);
    assert!(w.borrow().applied.is_empty());
}

// ---------- role: fresh-install adapter on a synthetic root ----------

mod occlumency_role {
    use super::*;
    use horcrux_convert::occlumency::{FreshInstall, Recorder};
    use horcrux_convert::role::{self, RoleConfig};

    fn host(d: &Path) {
        good_host(d);
        w(
            d,
            "/usr/lib/dracut/modules.d/90horcrux-vfio/module-setup.sh",
            "#!/bin/sh\n",
        );
        w(
            d,
            "/proc/cmdline",
            "BOOT_IMAGE=/vmlinuz root=ZFS=rpool/ROOT/horcrux ro\n",
        );
        w(d, "/config", role::KCONFIG_FRAGMENT);
    }

    fn cfg() -> RoleConfig {
        let mut c = RoleConfig::occlumency("cli");
        c.accept_network_loss = true;
        c
    }

    #[test]
    fn preflight_is_go_on_a_fresh_synthetic_host_and_lists_the_claims() {
        let d = tempfile::tempdir().unwrap();
        host(d.path());
        let rec = Recorder::default();
        let e = Engine::new(
            d.path().join("state"),
            FreshInstall::new(d.path(), cfg(), rec, false),
            Probe::new(d.path()),
        );
        let r = e.plan().unwrap();
        assert_ne!(r.verdict, Verdict::NoGo, "{:?}", r.blockers);
        let claims: Vec<_> = r
            .changes
            .iter()
            .filter(|c| c.kind == "claim")
            .map(|c| c.target.as_str())
            .collect();
        assert_eq!(claims, ["0000:00:14.0", "0000:00:1f.6"]);
        assert!(r.changes.iter().any(|c| c.kind == "network"));
        assert!(role::status(&Probe::new(d.path())).state == "server");
    }

    #[test]
    fn host_with_guests_is_not_a_fresh_install() {
        let d = tempfile::tempdir().unwrap();
        host(d.path());
        w(d.path(), "/var/lib/horcrux/vms/web1.json", "{}");
        let r = Engine::new(
            d.path().join("state"),
            FreshInstall::new(d.path(), cfg(), Recorder::default(), false),
            Probe::new(d.path()),
        )
        .plan()
        .unwrap();
        assert_eq!(r.verdict, Verdict::NoGo);
        assert!(r
            .blockers
            .iter()
            .any(|b| b.starts_with("role.fresh_install")));
    }

    #[test]
    fn network_is_not_claimed_without_the_owners_acceptance() {
        let d = tempfile::tempdir().unwrap();
        host(d.path());
        let mut c = cfg();
        c.accept_network_loss = false;
        let cl = role::plan_claims(&Probe::new(d.path()), &c);
        assert_eq!(
            cl.device
                .iter()
                .map(|x| x.addr.as_str())
                .collect::<Vec<_>>(),
            ["0000:00:14.0"]
        );
    }

    #[test]
    fn emerge_names_plain_atoms_never_a_set_file() {
        // the set @horcrux-occlumency is a file of the repository that nothing installs on a host: portage said "There are no sets to satisfy" (whole-path lane, 2026-12-30)
        let d = tempfile::tempdir().unwrap();
        host(d.path());
        let rec = Recorder::default();
        let log = rec.0.clone();
        let mut e = Engine::new(
            d.path().join("state"),
            FreshInstall::new(d.path(), cfg(), rec, true),
            Probe::new(d.path()),
        );
        let r = e.plan().unwrap();
        assert!(
            r.changes
                .iter()
                .any(|c| c.kind == "package" && c.target.contains("sys-apps/horcrux-occlumency")),
            "{:?}",
            r.changes
        );
        e.apply(&r.id).unwrap();
        let cmds = log.lock().unwrap().clone();
        let em = cmds
            .iter()
            .find(|c| c.starts_with("emerge "))
            .unwrap_or_else(|| panic!("no emerge: {cmds:?}"));
        assert!(
            em.starts_with("emerge --usepkgonly --noreplace --quiet sys-apps/horcrux-occlumency"),
            "{em}"
        );
        assert!(!em.contains('@'), "a set name in {em}");
        assert!(em.contains("sys-kernel/horcrux-occlumency-kconfig"), "{em}");
    }

    #[test]
    fn apply_writes_files_stops_at_reboot_and_rollback_restores() {
        let d = tempfile::tempdir().unwrap();
        host(d.path());
        let rec = Recorder::default();
        let log = rec.0.clone();
        let mut e = Engine::new(
            d.path().join("state"),
            FreshInstall::new(d.path(), cfg(), rec, false),
            Probe::new(d.path()),
        );
        let r = e.plan().unwrap();
        let st = e.apply(&r.id).unwrap();
        assert_eq!(st.phase, Phase::AwaitingReboot);
        assert!(d
            .path()
            .join("etc/horcrux/occlumency/devices.list")
            .exists());
        assert_eq!(
            fs::read_to_string(d.path().join("etc/horcrux/occlumency/devices.list")).unwrap(),
            "0000:00:14.0\n0000:00:1f.6\n"
        );
        assert!(
            fs::read_to_string(d.path().join("etc/horcrux/cmdline.d/90-occlumency.cmdline"))
                .unwrap()
                .contains("iommu.strict=1")
        );
        assert!(
            fs::read_to_string(d.path().join("etc/dracut.conf.d/90-horcrux-vfio.conf"))
                .unwrap()
                .contains("horcrux-vfio")
        );
        // vfio-pci is a module on the dist kernel: the initramfs must carry it, else the early claim cannot bind
        let conf =
            fs::read_to_string(d.path().join("etc/dracut.conf.d/90-horcrux-vfio.conf")).unwrap();
        assert!(
            conf.lines().any(|l| l.starts_with("add_drivers+=")
                && l.contains(" vfio_pci ")
                && l.contains(" vfio_iommu_type1 ")),
            "{conf}"
        );
        assert_eq!(st.claims.len(), 2);
        assert_eq!(st.be_names.len(), 1);
        let cmds = log.lock().unwrap().clone();
        assert!(
            cmds[0].starts_with("horcrux-be snapshot pre-role-"),
            "{cmds:?}"
        );
        assert!(cmds[1].starts_with("horcrux-be pin "));
        assert!(cmds.iter().any(|c| c == "dracut --regenerate-all --force"));
        assert!(!cmds.iter().any(|c| c.contains("reboot")), "never reboots");
        // before the reboot nothing is bound yet
        assert_eq!(role::status(&Probe::new(d.path())).state, "awaiting-reboot");
        // rollback: files gone, initramfs regenerated again, snapshot kept
        let n_before = cmds.len();
        let st = e.rollback(&r.id).unwrap();
        assert_eq!(st.phase, Phase::RolledBack);
        for f in [
            "etc/horcrux/occlumency/devices.toml",
            "etc/horcrux/occlumency/devices.list",
            "etc/horcrux/cmdline.d/90-occlumency.cmdline",
            "etc/dracut.conf.d/90-horcrux-vfio.conf",
            "etc/horcrux/role.toml",
        ] {
            assert!(!d.path().join(f).exists(), "{f} still there");
        }
        let cmds = log.lock().unwrap().clone();
        assert!(cmds[n_before..]
            .iter()
            .any(|c| c == "dracut --regenerate-all --force"));
        assert!(
            !cmds.iter().any(|c| c.contains("destroy")),
            "the old boot environment is never deleted"
        );
        assert_eq!(role::status(&Probe::new(d.path())).state, "server");
    }

    #[test]
    fn status_becomes_active_when_the_devices_are_on_vfio_and_verify_passes() {
        let d = tempfile::tempdir().unwrap();
        host(d.path());
        let mut e = Engine::new(
            d.path().join("state"),
            FreshInstall::new(d.path(), cfg(), Recorder::default(), false),
            Probe::new(d.path()),
        );
        let r = e.plan().unwrap();
        e.apply(&r.id).unwrap();
        // verify before the reboot must fail (not bound yet) and leave rollback available
        assert!(matches!(e.resume(&r.id), Err(EngineError::Stage { .. })));
        assert!(state::load(&d.path().join("state"), &r.id)
            .unwrap()
            .phase
            .rollback_available());
        // "reboot": the claimed devices are now bound to vfio-pci
        for a in ["0000:00:14.0", "0000:00:1f.6"] {
            link(
                d.path(),
                &format!("/sys/bus/pci/devices/{a}/driver"),
                "../../../bus/pci/drivers/vfio-pci",
            );
        }
        let st = e.resume(&r.id).unwrap();
        assert_eq!(st.phase, Phase::Done);
        let s = role::status(&Probe::new(d.path()));
        assert_eq!(s.state, "active");
        assert!(s.claims.iter().all(|c| c.claimed));
        assert_eq!(s.isolation, "isolation: KVM, host kernel in TCB");
    }

    #[test]
    fn missing_role_package_stops_the_stage_step() {
        let d = tempfile::tempdir().unwrap();
        host(d.path());
        fs::remove_dir_all(d.path().join("usr/lib/dracut")).unwrap();
        let mut e = Engine::new(
            d.path().join("state"),
            FreshInstall::new(d.path(), cfg(), Recorder::default(), false),
            Probe::new(d.path()),
        );
        let r = e.plan().unwrap();
        let err = e.apply(&r.id).unwrap_err();
        assert!(err.to_string().contains("install the role first"), "{err}");
        assert!(!d
            .path()
            .join("etc/horcrux/occlumency/devices.list")
            .exists());
    }

    #[test]
    fn sshd_is_disabled_and_reenabled_by_rollback_on_openrc_and_systemd() {
        for systemd in [false, true] {
            let d = tempfile::tempdir().unwrap();
            host(d.path());
            if systemd {
                fs::create_dir_all(d.path().join("run/systemd/system")).unwrap();
            }
            let rec = Recorder::default();
            let log = rec.0.clone();
            let mut e = Engine::new(
                d.path().join("state"),
                FreshInstall::new(d.path(), cfg(), rec, false),
                Probe::new(d.path()),
            );
            let r = e.plan().unwrap();
            e.apply(&r.id).unwrap();
            // the recorder answers Ok to `is-enabled`, so systemd sees sshd as enabled; OpenRC's listing is empty -> not enabled
            let cmds = log.lock().unwrap().clone();
            if systemd {
                assert!(
                    cmds.iter().any(|c| c == "systemctl disable sshd.service"),
                    "{cmds:?}"
                );
                e.rollback(&r.id).unwrap();
                assert!(log
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|c| c == "systemctl enable sshd.service"));
            } else {
                assert!(!cmds.iter().any(|c| c.starts_with("rc-update del")));
            }
        }
    }
}

#[test]
fn blocked_request_is_visible_in_status() {
    use horcrux_convert::role;
    let d = tempfile::tempdir().unwrap();
    w(
        d.path(),
        "/etc/horcrux/role.toml",
        "role = \"occlumency\"\nsource = \"installer\"\n",
    );
    let p = Probe::new(d.path());
    assert_eq!(role::status(&p).state, "pending-apply");
    role::mark_blocked(&p, &["iommu.enabled: none".into()]).unwrap();
    let s = role::status(&p);
    assert_eq!(s.state, "blocked");
    assert!(s.notes[0].contains("iommu.enabled"));
}

#[test]
fn self_cut_resolves_a_virtio_nic_to_its_pci_function() {
    let d = tempfile::tempdir().unwrap();
    good_host(d.path());
    fs::create_dir_all(d.path().join("sys/devices/pci0000:00/0000:00:1f.6/virtio1")).unwrap();
    link(
        d.path(),
        "/sys/class/net/eth0/device",
        "../../../devices/pci0000:00/0000:00:1f.6/virtio1",
    );
    w(d.path(), "/proc/net/route", "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\neth0\t00000000\t0100A8C0\t0003\t0\t0\t100\t00000000\n");
    let p = Probe::new(d.path());
    assert_eq!(
        p.default_route_iface(),
        Some(("eth0".into(), Some("0000:00:1f.6".into())))
    );
    let mut o = opts();
    o.claim = vec![preflight::DeviceClass::Net];
    assert_eq!(
        status_of(&preflight::run_all(&p, &o), "net.self_cut"),
        Status::Warn
    );
}
