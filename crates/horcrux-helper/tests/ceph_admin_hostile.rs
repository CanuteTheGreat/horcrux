//! A taken-over horcrux-api asks the Ceph administration operations for what the helper must refuse: every refusal leaves the log of the
//! fake tools empty (or free of the dangerous verb), and the allowed paths run the exact commands.
use horcrux_helper::ops::{execute, Ctx};
use horcrux_helper::policy::Policy;
use horcrux_helper::proto::{Code, Op, Request, VERSION};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

struct Lab {
    _d: tempfile::TempDir,
    root: PathBuf,
    ctx: Ctx,
}

const TOOLS: &[&str] = &[
    "ceph",
    "ceph-volume",
    "systemctl",
    "rc-service",
    "rc-update",
    "lvs",
    "pvs",
    "lvremove",
    "vgremove",
    "pvremove",
    "wipefs",
    "umount",
    "blkid",
    "zpool",
];

fn lab() -> Lab {
    let d = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(d.path()).unwrap();
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = root.join("log");
    for t in TOOLS {
        // a tool answers from `answers/<tool>` when that file exists, else prints nothing and succeeds
        let body = format!(
            "#!/bin/sh\necho \"{t} $*\" >> '{log}'\nf='{root}/answers/{t}'\nargs=\"$*\"\n\
             if [ -f \"$f.$(echo \"$args\" | tr -c 'a-zA-Z0-9\\n' _)\" ]; then cat \"$f.$(echo \"$args\" | tr -c 'a-zA-Z0-9\\n' _)\"; \
             elif [ -f \"$f\" ]; then cat \"$f\"; fi\n[ -f \"{root}/quiet/{t}\" ] && exit 2\n[ -f \"{root}/fail/{t}\" ] && {{ echo failed >&2; exit 1; }}\nexit 0\n",
            log = log.display(),
            root = root.display()
        );
        let p = bin.join(t);
        std::fs::write(&p, body).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::create_dir_all(root.join("answers")).unwrap();
    std::fs::create_dir_all(root.join("fail")).unwrap();
    std::fs::create_dir_all(root.join("quiet")).unwrap();
    std::fs::create_dir_all(root.join("sys")).unwrap();
    std::fs::write(root.join("mounts"), "").unwrap();
    std::fs::write(root.join("swaps"), "").unwrap();
    let mut ctx = Ctx::new(Policy::builtin());
    ctx.store.ceph_tool = vec![bin.join("ceph").display().to_string()];
    ctx.store.san_tool_dir = Some(bin.clone());
    ctx.store.root = root.clone();
    ctx.store.sys_rbd = root.join("sys");
    ctx.store.proc_mounts = root.join("mounts");
    ctx.store.proc_swaps = root.join("swaps");
    ctx.store.sys_block = root.join("sysblock");
    Lab { _d: d, root, ctx }
}

impl Lab {
    fn run(&self, v: Value) -> (Code, String, Value) {
        let r = execute(
            &self.ctx,
            Request {
                v: VERSION,
                id: 1,
                call: serde_json::from_value::<Op>(v).unwrap(),
            },
        );
        (r.code, r.message, r.data)
    }
    fn log(&self) -> String {
        std::fs::read_to_string(self.root.join("log")).unwrap_or_default()
    }
    fn answer(&self, tool: &str, text: &str) {
        std::fs::write(self.root.join("answers").join(tool), text).unwrap();
    }
    fn osd_dir(&self, osd: u16, block: Option<&str>) {
        let d = self.root.join(format!("var/lib/ceph/osd/ceph-{osd}"));
        std::fs::create_dir_all(&d).unwrap();
        if let Some(b) = block {
            std::os::unix::fs::symlink(b, d.join("block")).unwrap();
        }
    }
    fn systemd(&self) {
        std::fs::create_dir_all(self.root.join("run/systemd/system")).unwrap();
    }
}

fn acts() -> Vec<Value> {
    vec![
        json!({"op":"ceph_admin","act":{"act":"flag","flag":"noout","set":true}}),
        json!({"op":"ceph_admin","act":{"act":"osd_mark","osd":3,"mark":"out"}}),
        json!({"op":"ceph_admin","act":{"act":"osd_check","osd":3,"check":"ok-to-stop"}}),
        json!({"op":"ceph_admin","act":{"act":"osd_purge","osd":3}}),
        json!({"op":"ceph_admin","act":{"act":"tune","key":"osd_max_backfills","value":"1"}}),
        json!({"op":"ceph_admin","act":{"act":"pool_create","pool":"vmpool","pg_num":32,"size":3,"min_size":null,"crush_rule":null,"application":"rbd"}}),
        json!({"op":"ceph_admin","act":{"act":"pool_delete","pool":"vmpool"}}),
        json!({"op":"ceph_admin","act":{"act":"crush_rule","name":"r","root":"default","failure_domain":"host","device_class":null}}),
        json!({"op":"ceph_osd_local","act":{"act":"stop","osd":3}}),
        json!({"op":"ceph_osd_local","act":{"act":"start_all_openrc"}}),
        json!({"op":"ceph_osd_local","act":{"act":"create","device":"/dev/sdb"}}),
        json!({"op":"ceph_osd_local","act":{"act":"remove","osd":3}}),
    ]
}

#[test]
fn every_change_is_refused_while_ceph_admin_is_off() {
    let l = lab();
    assert!(!l.ctx.policy.ceph_admin);
    l.osd_dir(3, Some("/dev/ceph-aa/osd-block-bb"));
    for a in acts() {
        let (code, msg, _) = l.run(a.clone());
        assert_eq!(code, Code::Refused, "{a}: {msg}");
        assert!(msg.contains("ceph_admin"), "{msg}");
    }
    assert_eq!(l.log(), "", "no tool ran");
    assert!(
        !l.root.join("etc/local.d").exists(),
        "no boot script was written"
    );
    // reads and the presence check are not changes
    l.answer("ceph", "{}");
    assert_eq!(
        l.run(json!({"op":"ceph_admin_read","verb":"osd_tree"})).0,
        Code::Ok
    );
    let (code, _, data) = l.run(json!({"op":"ceph_osd_local","act":{"act":"present","osd":3}}));
    assert_eq!(code, Code::Ok);
    assert_eq!(data["present"], true);
}

#[test]
fn wire_values_that_are_not_in_the_enums_never_parse() {
    let bad = [
        json!({"op":"ceph_admin","act":{"act":"flag","flag":"noout; rm -rf /","set":true}}),
        json!({"op":"ceph_admin","act":{"act":"flag","flag":"--yes-i-really-mean-it","set":true}}),
        json!({"op":"ceph_admin","act":{"act":"tune","key":"osd_max_backfills -f","value":"1"}}),
        json!({"op":"ceph_admin","act":{"act":"tune","key":"mon_allow_pool_delete","value":"1"}}),
        json!({"op":"ceph_admin","act":{"act":"tune","key":"osd_max_backfills","value":"1e9"}}),
        json!({"op":"ceph_admin","act":{"act":"tune","key":"osd_max_backfills","value":"-1"}}),
        json!({"op":"ceph_admin","act":{"act":"tune","key":"osd_max_backfills","value":"1 2"}}),
        json!({"op":"ceph_admin","act":{"act":"tune","key":"osd_max_backfills","value":"1."}}),
        json!({"op":"ceph_admin","act":{"act":"osd_mark","osd":70000,"mark":"in"}}),
        json!({"op":"ceph_admin","act":{"act":"osd_mark","osd":-1,"mark":"in"}}),
        json!({"op":"ceph_admin","act":{"act":"osd_mark","osd":3,"mark":"down"}}),
        json!({"op":"ceph_admin","act":{"act":"pool_delete","pool":".mgr"}}),
        json!({"op":"ceph_admin","act":{"act":"pool_delete","pool":"a b"}}),
        json!({"op":"ceph_admin","act":{"act":"pool_delete","pool":"../x"}}),
        json!({"op":"ceph_admin","act":{"act":"pool_delete","pool":"-x"}}),
        json!({"op":"ceph_admin","act":{"act":"pool_delete","pool":"a".repeat(65)}}),
        json!({"op":"ceph_admin","act":{"act":"crush_rule","name":"r","root":"default","failure_domain":"galaxy","device_class":null}}),
        json!({"op":"ceph_admin","act":{"act":"crush_rule","name":"r","root":"x;y","failure_domain":"host","device_class":null}}),
        json!({"op":"ceph_admin","act":{"act":"pool_create","pool":"p","pg_num":32,"size":3,"min_size":null,"crush_rule":null,"application":"rbd; x"}}),
        json!({"op":"ceph_admin","act":{"act":"unknown"}}),
        json!({"op":"ceph_admin","act":{"act":"flag","flag":"noout","set":true,"extra":1}}),
        json!({"op":"ceph_admin_read","verb":"config_dump"}),
        json!({"op":"ceph_admin_read","verb":"osd tree"}),
        json!({"op":"ceph_osd_local","act":{"act":"remove","osd":3,"device":"/dev/sda"}}),
        json!({"op":"ceph_osd_local","act":{"act":"create","device":"sdb"}}),
        json!({"op":"ceph_osd_local","act":{"act":"create","device":"/dev/../etc/passwd"}}),
    ];
    for b in bad {
        assert!(serde_json::from_value::<Op>(b.clone()).is_err(), "{b}");
    }
    // bounds serde cannot say
    let frame = |pg: u32, size: u8, min: Option<u8>| {
        serde_json::from_value::<Op>(
            json!({"op":"ceph_admin","act":{"act":"pool_create","pool":"p","pg_num":pg,
            "size":size,"min_size":min,"crush_rule":null,"application":null}}),
        )
        .unwrap()
    };
    for (pg, size, min) in [
        (0, 3, None),
        (33, 3, None),
        (65536, 3, None),
        (32, 0, None),
        (32, 8, None),
        (32, 3, Some(4)),
        (32, 3, Some(0)),
    ] {
        let body =
            serde_json::to_vec(&json!({"v":VERSION,"id":1,"call":frame(pg,size,min)})).unwrap();
        assert!(
            horcrux_helper::proto::parse_frame_body(&body).is_err(),
            "{pg} {size} {min:?}"
        );
    }
    let body = serde_json::to_vec(&json!({"v":VERSION,"id":1,"call":frame(32,3,Some(2))})).unwrap();
    assert!(horcrux_helper::proto::parse_frame_body(&body).is_ok());
}

#[test]
fn pools_outside_the_policy_list_are_not_changed() {
    let mut l = lab();
    l.ctx.policy.ceph_admin = true;
    for a in [
        json!({"op":"ceph_admin","act":{"act":"pool_create","pool":"vmpool","pg_num":32,"size":3,"min_size":null,"crush_rule":null,"application":null}}),
        json!({"op":"ceph_admin","act":{"act":"pool_delete","pool":"vmpool"}}),
    ] {
        let (code, msg, _) = l.run(a);
        assert_eq!(code, Code::Refused, "{msg}");
        assert!(msg.contains("ceph_pools"), "{msg}");
    }
    l.ctx.policy.ceph_pools = vec!["other".into()];
    assert_eq!(
        l.run(json!({"op":"ceph_admin","act":{"act":"pool_delete","pool":"vmpool"}}))
            .0,
        Code::Refused
    );
    assert_eq!(l.log(), "");
}

#[test]
fn a_pool_with_a_mapped_image_is_not_deleted_and_an_existing_one_is_not_recreated() {
    let mut l = lab();
    l.ctx.policy.ceph_admin = true;
    l.ctx.policy.ceph_pools = vec!["vmpool".into()];
    let m = l.root.join("sys/0");
    std::fs::create_dir_all(&m).unwrap();
    std::fs::write(m.join("pool"), "vmpool\n").unwrap();
    let (code, msg, _) =
        l.run(json!({"op":"ceph_admin","act":{"act":"pool_delete","pool":"vmpool"}}));
    assert_eq!(code, Code::Refused, "{msg}");
    assert_eq!(l.log(), "");
    l.answer("ceph", "vmpool\nrbd\n");
    let (code, msg, _) = l.run(json!({"op":"ceph_admin","act":{"act":"pool_create","pool":"vmpool","pg_num":32,"size":3,"min_size":2,"crush_rule":null,"application":"rbd"}}));
    assert_eq!(code, Code::Refused, "{msg}");
    assert!(l.log().contains("osd pool ls"), "{}", l.log());
    assert!(!l.log().contains("create"), "{}", l.log());
}

#[test]
fn a_pool_is_created_with_the_fixed_steps_and_deleted_once_unmapped() {
    let mut l = lab();
    l.ctx.policy.ceph_admin = true;
    l.ctx.policy.ceph_pools = vec!["vmpool".into()];
    let (code, msg, _) = l.run(json!({"op":"ceph_admin","act":{"act":"pool_create","pool":"vmpool","pg_num":32,"size":3,"min_size":2,"crush_rule":"fast","application":"rbd"}}));
    assert_eq!(code, Code::Ok, "{msg}");
    let log = l.log();
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(
        lines,
        [
            "ceph osd pool ls --connect-timeout 8",
            "ceph osd pool create vmpool 32 --connect-timeout 8",
            "ceph osd pool set vmpool size 3 --connect-timeout 8",
            "ceph osd pool set vmpool crush_rule fast --connect-timeout 8",
            "ceph osd pool set vmpool min_size 2 --connect-timeout 8",
            "ceph osd pool application enable vmpool rbd --connect-timeout 8",
        ]
    );
    let (code, msg, _) =
        l.run(json!({"op":"ceph_admin","act":{"act":"pool_delete","pool":"vmpool"}}));
    assert_eq!(code, Code::Ok, "{msg}");
    assert!(l.log().ends_with(
        "ceph osd pool delete vmpool vmpool --yes-i-really-really-mean-it --connect-timeout 8\n"
    ));
}

#[test]
fn the_cluster_changes_run_the_fixed_commands() {
    let mut l = lab();
    l.ctx.policy.ceph_admin = true;
    for a in [
        json!({"op":"ceph_admin","act":{"act":"flag","flag":"nodeep-scrub","set":false}}),
        json!({"op":"ceph_admin","act":{"act":"osd_mark","osd":3,"mark":"in"}}),
        json!({"op":"ceph_admin","act":{"act":"osd_check","osd":3,"check":"safe-to-destroy"}}),
        json!({"op":"ceph_admin","act":{"act":"tune","key":"osd_recovery_sleep_hdd","value":"0.1"}}),
        json!({"op":"ceph_admin","act":{"act":"crush_rule","name":"fast","root":"default","failure_domain":"host","device_class":"nvme"}}),
    ] {
        let (code, msg, _) = l.run(a);
        assert_eq!(code, Code::Ok, "{msg}");
    }
    assert_eq!(
        l.log().lines().collect::<Vec<_>>(),
        [
            "ceph osd unset nodeep-scrub --connect-timeout 8",
            "ceph osd in 3 --connect-timeout 8",
            "ceph osd safe-to-destroy 3 --connect-timeout 8",
            "ceph config set osd osd_recovery_sleep_hdd 0.1 --connect-timeout 8",
            "ceph osd crush rule create-replicated fast default host nvme --connect-timeout 8",
        ]
    );
    // a failing tool is a failure with its text
    std::fs::write(l.root.join("fail/ceph"), "").unwrap();
    let (code, msg, _) =
        l.run(json!({"op":"ceph_admin","act":{"act":"osd_mark","osd":3,"mark":"out"}}));
    assert_eq!(code, Code::Failed);
    assert!(
        msg.contains("ceph osd out 3") && msg.contains("failed"),
        "{msg}"
    );
}

#[test]
fn an_osd_that_is_still_in_or_unknown_is_not_purged() {
    let mut l = lab();
    l.ctx.policy.ceph_admin = true;
    l.answer(
        "ceph",
        r#"{"osds":[{"osd":3,"up":0,"in":1},{"osd":4,"up":0,"in":0}]}"#,
    );
    let purge =
        |l: &Lab, osd: u16| l.run(json!({"op":"ceph_admin","act":{"act":"osd_purge","osd":osd}}));
    let (code, msg, _) = purge(&l, 3);
    assert_eq!(code, Code::Refused, "{msg}");
    let (code, msg, _) = purge(&l, 9);
    assert_eq!(code, Code::Refused, "{msg}");
    assert!(!l.log().contains("purge"), "{}", l.log());
    let (code, msg, _) = purge(&l, 4);
    assert_eq!(code, Code::Ok, "{msg}");
    assert!(l
        .log()
        .ends_with("ceph osd purge 4 --yes-i-really-mean-it --connect-timeout 8\n"));
}

#[test]
fn an_osd_of_another_node_is_neither_stopped_nor_removed() {
    let mut l = lab();
    l.ctx.policy.ceph_admin = true;
    for a in [
        json!({"op":"ceph_osd_local","act":{"act":"stop","osd":5}}),
        json!({"op":"ceph_osd_local","act":{"act":"remove","osd":5}}),
    ] {
        let (code, msg, _) = l.run(a);
        assert_eq!(code, Code::Refused, "{msg}");
        assert!(msg.contains("no data directory"), "{msg}");
    }
    assert_eq!(l.log(), "");
    let (_, _, data) = l.run(json!({"op":"ceph_osd_local","act":{"act":"present","osd":5}}));
    assert_eq!(data["present"], false);
}

#[test]
fn a_disk_is_wiped_only_for_a_purged_osd_with_a_ceph_volume_of_its_own() {
    let mut l = lab();
    l.ctx.policy.ceph_admin = true;
    let rm = json!({"op":"ceph_osd_local","act":{"act":"remove","osd":7}});
    // 1. the cluster still lists the OSD
    l.osd_dir(7, Some("/dev/ceph-aa/osd-block-bb"));
    l.answer("ceph", r#"{"osds":[{"osd":7,"up":0,"in":0}]}"#);
    let (code, msg, _) = l.run(rm.clone());
    assert_eq!(code, Code::Refused, "{msg}");
    assert!(msg.contains("purge it first"), "{msg}");
    // 2. gone from the cluster; the OSD's link names something else than a ceph-volume volume
    l.answer("ceph", r#"{"osds":[]}"#);
    for bad in [
        "/dev/sda",
        "/dev/ceph-aa/other",
        "/dev/mapper/vg-root",
        "/dev/ceph-aa/osd-block-bb/../../sda",
        "/dev/ceph-/../x/osd-block-y",
        "/etc/passwd",
    ] {
        std::fs::remove_file(l.root.join("var/lib/ceph/osd/ceph-7/block")).unwrap();
        std::os::unix::fs::symlink(bad, l.root.join("var/lib/ceph/osd/ceph-7/block")).unwrap();
        let (code, msg, _) = l.run(rm.clone());
        assert_eq!(code, Code::Refused, "{bad}: {msg}");
    }
    // 3. OpenRC node without the link: the disk cannot be found
    std::fs::remove_file(l.root.join("var/lib/ceph/osd/ceph-7/block")).unwrap();
    let (code, _, _) = l.run(rm.clone());
    assert_eq!(code, Code::Refused);
    // 4. the volume group holds another volume too
    std::os::unix::fs::symlink(
        "/dev/ceph-aa/osd-block-bb",
        l.root.join("var/lib/ceph/osd/ceph-7/block"),
    )
    .unwrap();
    l.answer("lvs", "  ceph-aa\n");
    l.answer(
        "lvs.__noheadings__o_lv_name_ceph_aa",
        "  osd-block-bb\n  precious\n",
    );
    l.answer("pvs", "  /dev/vdb\n");
    let (code, msg, _) = l.run(rm.clone());
    assert_eq!(code, Code::Refused, "{msg}");
    for dangerous in [
        "lvremove",
        "vgremove",
        "pvremove",
        "wipefs",
        "ceph-volume",
        "umount",
    ] {
        assert!(!l.log().contains(dangerous), "{dangerous}: {}", l.log());
    }
    assert!(l.root.join("var/lib/ceph/osd/ceph-7").is_dir());
    // 5. the volume group is the OSD's alone: the volume is taken apart, the disk wiped, the directory and init script gone
    l.answer("lvs.__noheadings__o_lv_name_ceph_aa", "  osd-block-bb\n");
    std::fs::create_dir_all(l.root.join("etc/init.d")).unwrap();
    std::fs::write(l.root.join("etc/init.d/ceph-osd.7"), "").unwrap();
    let (code, msg, _) = l.run(rm);
    assert_eq!(code, Code::Ok, "{msg}");
    let log = l.log();
    let tail: Vec<&str> = log
        .lines()
        .filter(|x| {
            ["lvremove", "vgremove", "pvremove", "wipefs", "rc-update"]
                .iter()
                .any(|p| x.starts_with(p))
        })
        .collect();
    assert_eq!(
        tail,
        [
            "lvremove -f /dev/ceph-aa/osd-block-bb",
            "vgremove -f ceph-aa",
            "pvremove -f /dev/vdb",
            "wipefs -a /dev/vdb",
            "rc-update del ceph-osd.7 default",
        ]
    );
    assert!(!l.root.join("var/lib/ceph/osd/ceph-7").exists());
    assert!(!l.root.join("etc/init.d/ceph-osd.7").exists());
}

#[test]
fn a_systemd_node_zaps_by_osd_id_and_cleans_up() {
    let mut l = lab();
    l.ctx.policy.ceph_admin = true;
    l.systemd();
    l.osd_dir(7, None);
    l.answer("ceph", r#"{"osds":[]}"#);
    l.answer("systemctl", "ceph-volume@lvm-7-abc.service enabled\nceph-volume@lvm-70-x.service enabled\nevil.service enabled\n");
    let (code, msg, _) = l.run(json!({"op":"ceph_osd_local","act":{"act":"remove","osd":7}}));
    assert_eq!(code, Code::Ok, "{msg}");
    let log = l.log();
    assert!(
        log.contains("ceph-volume lvm zap --osd-id 7 --destroy\n"),
        "{log}"
    );
    assert!(
        log.contains("systemctl disable ceph-osd@7.service\n"),
        "{log}"
    );
    assert!(
        log.contains("systemctl disable ceph-volume@lvm-7-abc.service\n"),
        "{log}"
    );
    assert!(!log.contains("lvm-70") && !log.contains("evil"), "{log}");
    assert!(
        log.contains("systemctl reset-failed ceph-osd@7.service\n"),
        "{log}"
    );
    assert!(!l.root.join("var/lib/ceph/osd/ceph-7").exists());
    // a link that names another volume is refused even here
    l.osd_dir(8, Some("/dev/sda"));
    let (code, _, _) = l.run(json!({"op":"ceph_osd_local","act":{"act":"remove","osd":8}}));
    assert_eq!(code, Code::Refused);
    assert!(!l.log().contains("--osd-id 8"), "{}", l.log());
    // a directory that is still a mount is not deleted
    l.osd_dir(9, None);
    std::fs::write(
        l.root.join("mounts"),
        format!(
            "tmpfs {} tmpfs rw 0 0\n",
            l.root.join("var/lib/ceph/osd/ceph-9").display()
        ),
    )
    .unwrap();
    let (code, msg, _) = l.run(json!({"op":"ceph_osd_local","act":{"act":"remove","osd":9}}));
    assert_eq!(code, Code::Failed, "{msg}");
    assert!(l.root.join("var/lib/ceph/osd/ceph-9").is_dir());
}

#[test]
fn a_disk_becomes_an_osd_only_when_listed_and_free() {
    let mut l = lab();
    l.ctx.policy.ceph_admin = true;
    let create = |dev: &str| json!({"op":"ceph_osd_local","act":{"act":"create","device":dev}});
    // not listed
    let (code, msg, _) = l.run(create("/dev/sdb"));
    assert_eq!(code, Code::Refused, "{msg}");
    assert!(msg.contains("ceph_osd_devices"), "{msg}");
    // a listed path that is no block device (a plain file here), a symlink out of the list
    let f = l.root.join("disk0");
    std::fs::write(&f, "").unwrap();
    l.ctx.policy.ceph_osd_devices = vec![format!("{}/disk*", l.root.display())];
    let (code, msg, _) = l.run(create(&f.display().to_string()));
    assert_eq!(code, Code::Refused, "{msg}");
    assert!(msg.contains("not a block device"), "{msg}");
    let link = l.root.join("disk1");
    std::os::unix::fs::symlink("/dev/sda", &link).unwrap();
    let (code, _, _) = l.run(create(&link.display().to_string()));
    assert_eq!(code, Code::Refused);
    // an empty list refuses everything
    l.ctx.policy.ceph_osd_devices = vec![];
    let (code, _, _) = l.run(create(&f.display().to_string()));
    assert_eq!(code, Code::Refused);
    assert_eq!(l.log(), "", "ceph-volume never ran");
}

#[test]
fn a_listed_blank_disk_gets_ceph_volume_and_openrc_services() {
    let mut l = lab();
    l.ctx.policy.ceph_admin = true;
    let f = l.root.join("disk0");
    std::fs::write(&f, "").unwrap();
    l.ctx.policy.ceph_osd_devices = vec![f.display().to_string()];
    l.ctx.store.allow_nonblock = true;
    std::fs::create_dir_all(l.root.join("sysblock/disk0")).unwrap();
    std::fs::create_dir_all(l.root.join("etc/init.d")).unwrap();
    // a signature refuses it, and ceph-volume stays unused
    l.answer("blkid", "TYPE=ext4\n");
    let create =
        json!({"op":"ceph_osd_local","act":{"act":"create","device":f.display().to_string()}});
    let (code, msg, _) = l.run(create.clone());
    assert_eq!(code, Code::Refused, "{msg}");
    assert!(!l.log().contains("ceph-volume"), "{}", l.log());
    // blank: blkid answers nothing and exits 2
    std::fs::remove_file(l.root.join("answers/blkid")).unwrap();
    std::fs::write(l.root.join("quiet/blkid"), "").unwrap();
    l.osd_dir(2, None);
    let (code, msg, _) = l.run(create);
    assert_eq!(code, Code::Ok, "{msg}");
    let log = l.log();
    assert!(
        log.contains(&format!(
            "ceph-volume lvm create --data {} --no-systemd\n",
            f.display()
        )),
        "{log}"
    );
    assert!(log.contains("rc-update add ceph-osd.2 default\n"), "{log}");
    assert!(log.contains("rc-service ceph-osd.2 start\n"), "{log}");
    let boot = l.root.join("etc/local.d/50-horcrux-ceph-osd.start");
    let text = std::fs::read_to_string(&boot).unwrap();
    assert!(
        text.starts_with("#!/bin/sh\n")
            && text.contains("ceph-volume lvm activate --all --no-systemd")
    );
    assert_eq!(boot.metadata().unwrap().permissions().mode() & 0o777, 0o755);
    assert!(Path::new(&l.root.join("etc/init.d/ceph-osd.2"))
        .symlink_metadata()
        .is_ok());
    // systemd nodes never get the OpenRC start
    l.systemd();
    let (code, _, _) = l.run(json!({"op":"ceph_osd_local","act":{"act":"start_all_openrc"}}));
    assert_eq!(code, Code::Refused);
}

#[test]
fn stopping_an_osd_uses_the_init_system_of_the_node() {
    let mut l = lab();
    l.ctx.policy.ceph_admin = true;
    l.osd_dir(4, None);
    let stop = json!({"op":"ceph_osd_local","act":{"act":"stop","osd":4}});
    assert_eq!(l.run(stop.clone()).0, Code::Ok);
    assert_eq!(l.log(), "rc-service ceph-osd.4 stop\n");
    l.systemd();
    assert_eq!(l.run(stop).0, Code::Ok);
    assert!(l.log().ends_with("systemctl stop ceph-osd@4.service\n"));
}

#[test]
fn the_switch_off_mode_has_no_policy_but_the_same_commands() {
    let mut l = lab();
    l.ctx.enforce = false;
    let (code, msg, _) = l.run(json!({"op":"ceph_admin","act":{"act":"pool_create","pool":"anypool","pg_num":8,"size":2,"min_size":null,"crush_rule":null,"application":null}}));
    assert_eq!(code, Code::Ok, "{msg}");
    assert_eq!(
        l.log().lines().collect::<Vec<_>>(),
        [
            "ceph osd pool create anypool 8 --connect-timeout 8",
            "ceph osd pool set anypool size 2 --connect-timeout 8",
        ]
    );
}

#[test]
fn reads_are_bounded_and_keep_what_the_console_reads() {
    let l = lab();
    let nodes: Vec<Value> = (0..400)
        .map(|i| json!({"id": i, "name": format!("osd.{i}"), "type": "osd", "status": "up", "reweight": 1.0, "crush_weight": 1.0,
            "device_class": "ssd", "pool_weights": {"a": "b".repeat(200)}}))
        .collect();
    l.answer("ceph", &json!({"nodes": nodes}).to_string());
    let (code, msg, data) = l.run(json!({"op":"ceph_admin_read","verb":"osd_tree"}));
    assert_eq!(code, Code::Ok, "{msg}");
    let text = data["text"].as_str().unwrap();
    assert!(text.len() < 48 * 1024 && !text.contains("pool_weights"));
    assert_eq!(l.log(), "ceph osd tree --connect-timeout 8 -f json\n");
    // an answer that cannot be shrunk is an error, not half a JSON text
    l.answer("ceph", &format!("{{\"x\":\"{}\"}}", "a".repeat(60_000)));
    let (code, _, _) = l.run(json!({"op":"ceph_admin_read","verb":"df"}));
    assert_eq!(code, Code::Failed);
}
