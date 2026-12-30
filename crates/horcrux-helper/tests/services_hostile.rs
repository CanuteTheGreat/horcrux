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
    assert!(!log.exists());
    assert_eq!(
        run(json!({"op":"service_control","unit":"corosync","verb":"restart"})).code,
        Code::Ok
    );
    assert!(matches!(
        std::fs::read_to_string(log).unwrap().trim(),
        "corosync restart" | "restart corosync"
    ));
}
