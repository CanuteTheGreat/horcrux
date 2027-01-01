use horcrux_helper::ops::{execute, Ctx};
use horcrux_helper::policy::{Policy, PolicyFile};
use horcrux_helper::proto::{Code, Op, Request, ServiceUnit, VERSION};
use serde_json::json;
use std::os::unix::fs::PermissionsExt;

#[test]
fn service_policy_precedes_every_tool() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    for name in [
        "mount",
        "umount",
        "losetup",
        "lsblk",
        "gpasswd",
        "virsh",
        "snmpget",
        "snmpset",
        "systemctl",
        "rc-service",
        "reboot",
        "journalctl",
        "dmesg",
        "ipmitool",
        "corosync-quorumtool",
    ] {
        let file = dir.path().join(name);
        std::fs::write(
            &file,
            format!("#!/bin/sh\necho \"$@\" >> '{}'\n", log.display()),
        )
        .unwrap();
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut ctx = Ctx::new(Policy::builtin());
    ctx.policy.scan_roots = vec![dir.path().join("images")];
    ctx.store.root = dir.path().to_owned();
    let root = dir.path().join("etc/horcrux/helper");
    std::fs::create_dir_all(&root).unwrap();
    let inventory = root.join("fence.toml");
    std::fs::write(&inventory, "[lab]\nagent='libvirt'\naddress='lab-vm'\n").unwrap();
    std::fs::set_permissions(&inventory, std::fs::Permissions::from_mode(0o600)).unwrap();
    ctx.store.san_tool_dir = Some(dir.path().to_owned());
    assert!(ctx.policy.services.is_empty());
    assert!(!ctx.policy.allow_reboot);
    ctx.policy.services.push(ServiceUnit::Corosync);
    assert!(toml::from_str::<PolicyFile>("api_user='root'\nservices=['corosync']").is_ok());
    for name in ["sshd", "horcrux-helperd", "--now", "corosync.service"] {
        assert!(
            toml::from_str::<PolicyFile>(&format!("api_user='root'\nservices = ['{name}']"))
                .is_err()
        );
        assert!(serde_json::from_value::<Op>(
            json!({"op":"service_control","unit":name,"verb":"stop"})
        )
        .is_err());
    }
    for verb in ["--force", "--now", "enable"] {
        assert!(serde_json::from_value::<Op>(
            json!({"op":"service_control","unit":"corosync","verb":verb})
        )
        .is_err());
    }
    let run = |value| {
        execute(
            &ctx,
            Request {
                v: VERSION,
                id: 1,
                call: serde_json::from_value(value).unwrap(),
            },
        )
    };
    assert_eq!(
        run(json!({"op":"service_control","unit":"pacemaker","verb":"restart"})).code,
        Code::Refused
    );
    assert_eq!(
        run(json!({"op":"host_power","action":"reboot"})).code,
        Code::Refused
    );
    for value in [
        json!({"op":"kernel_log", "lines":1, "verb":"clear"}),
        json!({"op":"ipmi_query", "verb":"power"}),
        json!({"op":"cluster_query", "verb":"reload"}),
    ] {
        assert!(serde_json::from_value::<Op>(value).is_err());
    }
    for lines in [0, 20001] {
        assert_eq!(
            run(json!({"op":"kernel_log", "lines":lines})).code,
            Code::Refused
        );
    }
    for group in ["root", "wheel", "sudo", "docker", "horcrux-", "horcrux-a/b"] {
        assert_eq!(
            run(json!({"op":"sys_group_member","group":group,"user":"alice","add":true})).code,
            Code::Refused
        );
    }
    for (agent, target) in [("libvirt", "outside"), ("ipmi", "lab"), ("snmp", "../lab")] {
        assert_eq!(run(json!({"op":"fence_action","agent":agent,"target":target,"verb":"off","dry_run":false})).code, Code::Refused);
    }
    assert_eq!(run(json!({"op":"fence_action","agent":"libvirt","target":"lab","verb":"off","dry_run":true})).code, Code::Ok);
    for (image, ro) in [
        ("/etc/shadow", true),
        ("/tmp/other.raw", true),
        ("/tmp/other.raw", false),
    ] {
        assert_eq!(
            run(json!({"op":"scan_mount","image":image,"ro":ro})).code,
            Code::Refused
        );
    }
    assert_eq!(run(json!({"op":"scan_unmount"})).code, Code::Refused);
    assert_eq!(run(json!({"op":"interface_address","dev":"eth0","addr":"192.0.2.1","prefix":24,"add":false,"nodad":false})).code, Code::Refused);
    assert_eq!(
        run(
            json!({"op":"port_vlans","port":"eth0","first":0,"last":4095,"add":true,"local":false})
        )
        .code,
        Code::Refused
    );
    assert!(!log.exists());
    assert_eq!(
        run(json!({"op":"service_control","unit":"corosync","verb":"restart"})).code,
        Code::Ok
    );
    assert!(matches!(
        std::fs::read_to_string(&log).unwrap().trim(),
        "corosync restart" | "restart corosync"
    ));
    std::fs::remove_file(&log).unwrap();
    let images = dir.path().join("images");
    std::fs::create_dir(&images).unwrap();
    std::fs::create_dir(dir.path().join("run")).unwrap();
    let image = images.join("lab.raw");
    std::fs::write(&image, [0u8; 4096]).unwrap();
    let request = |ro| json!({"op":"scan_mount","image":image,"ro":ro});
    assert_eq!(run(request(false)).code, Code::Refused);
    let link = images.join("alias.raw");
    std::os::unix::fs::symlink(&image, &link).unwrap();
    assert_eq!(
        run(json!({"op":"scan_mount","image":link,"ro":true})).code,
        Code::Refused
    );
    assert!(!log.exists());
    for (name, response) in [
        ("losetup", "/dev/loop42"),
        ("lsblk", "/dev/loop4p1 ext4\n/dev/loop42p1 ext4"),
    ] {
        std::fs::write(
            dir.path().join(name),
            format!(
                "#!/bin/sh\necho \"$@\" >> '{}'\necho '{}'\n",
                log.display(),
                response
            ),
        )
        .unwrap();
    }
    assert_eq!(run(request(true)).code, Code::Ok);
    // a second scan has its own mount directory; an unmount of two has to name one
    assert_eq!(run(request(true)).code, Code::Ok);
    assert_eq!(run(json!({"op":"scan_unmount"})).code, Code::Refused);
    assert_eq!(
        run(json!({"op":"scan_unmount","mountpoint":dir.path().join("run/horcrux-scan-1")})).code,
        Code::Ok
    );
    assert_eq!(run(json!({"op":"scan_unmount"})).code, Code::Ok);
    assert_eq!(
        run(json!({"op":"sys_group_member","group":"horcrux-audit","user":"alice","add":true}))
            .code,
        Code::Ok
    );
    let calls = std::fs::read_to_string(log).unwrap();
    assert!(calls.contains("--read-only --partscan -- "));
    assert!(calls.contains("-i -t ext4 -o ro,nosuid,nodev,noexec,noload /dev/loop42p1 "));
    assert!(calls.contains("--detach /dev/loop42"));
    assert!(calls.contains("-a alice horcrux-audit"));
}
