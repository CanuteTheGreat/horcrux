//! `service_control` boot verbs (`boot_enable`, `boot_disable`, `boot_enabled`) are held to the same policy list as start and stop;
//! `service_control_local` (any init service by name) is served only to a root API that runs the operations itself.
use horcrux_helper::ops::{execute, Ctx};
use horcrux_helper::policy::Policy;
use horcrux_helper::proto::{Code, Op, Request, ServiceUnit, VERSION};
use serde_json::json;
use std::os::unix::fs::PermissionsExt;

fn fakes(dir: &std::path::Path) -> std::path::PathBuf {
    let log = dir.join("log");
    for name in ["systemctl", "rc-service", "rc-update", "corosync-cfgtool"] {
        let file = dir.join(name);
        std::fs::write(
            &file,
            format!(
                "#!/bin/sh\necho \"{name} $@\" >> '{}'\necho ok\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    log
}

fn run(ctx: &Ctx, value: serde_json::Value) -> horcrux_helper::proto::Reply {
    execute(
        ctx,
        Request {
            v: VERSION,
            id: 1,
            call: serde_json::from_value(value).unwrap(),
        },
    )
}

#[test]
fn boot_verbs_need_the_unit_on_the_policy_list() {
    let dir = tempfile::tempdir().unwrap();
    let log = fakes(dir.path());
    let mut ctx = Ctx::new(Policy::builtin());
    ctx.store.san_tool_dir = Some(dir.path().to_owned());
    for verb in ["boot_enable", "boot_disable", "boot_enabled"] {
        // an empty policy list refuses every unit
        assert_eq!(
            run(
                &ctx,
                json!({"op":"service_control","unit":"corosync","verb":verb})
            )
            .code,
            Code::Refused,
            "{verb}"
        );
    }
    ctx.policy.services.push(ServiceUnit::Corosync);
    for verb in ["boot_enable", "boot_disable", "boot_enabled"] {
        assert_eq!(
            run(
                &ctx,
                json!({"op":"service_control","unit":"pacemaker","verb":verb})
            )
            .code,
            Code::Refused,
            "{verb}"
        );
    }
    assert!(!log.exists(), "a refused boot verb started a tool");
    for (verb, want) in [
        ("boot_enable", ["enable corosync", "add corosync default"]),
        ("boot_disable", ["disable corosync", "del corosync"]),
        ("boot_enabled", ["is-enabled corosync", "show"]),
    ] {
        assert_eq!(
            run(
                &ctx,
                json!({"op":"service_control","unit":"corosync","verb":verb})
            )
            .code,
            Code::Ok,
            "{verb}"
        );
        let calls = std::fs::read_to_string(&log).unwrap();
        assert!(
            want.iter().any(|w| calls.trim_end().ends_with(w)),
            "{verb}: {calls}"
        );
        std::fs::remove_file(&log).unwrap();
    }
}

#[test]
fn a_service_by_name_is_only_for_a_root_api_that_runs_the_operations_itself() {
    let dir = tempfile::tempdir().unwrap();
    let log = fakes(dir.path());
    let mut ctx = Ctx::new(Policy::builtin());
    ctx.store.san_tool_dir = Some(dir.path().to_owned());
    // the daemon: refused whatever the policy lists
    ctx.policy.services.push(ServiceUnit::Corosync);
    for name in ["display-manager", "corosync", "sshd"] {
        assert_eq!(
            run(
                &ctx,
                json!({"op":"service_control_local","name":name,"verb":"stop"})
            )
            .code,
            Code::Refused,
            "{name}"
        );
    }
    assert!(!log.exists(), "the daemon served a service by name");
    // names that could become options or paths never parse
    for name in [
        "",
        "-x",
        "--now",
        "a b",
        "a/b",
        "a;b",
        "$(x)",
        &"a".repeat(101),
    ] {
        assert!(
            serde_json::from_value::<Op>(
                json!({"op":"service_control_local","name":name,"verb":"stop"})
            )
            .is_err(),
            "{name:?}"
        );
    }
    for verb in ["--force", "mask", "enable", "is-enabled"] {
        assert!(serde_json::from_value::<Op>(
            json!({"op":"service_control_local","name":"sshd","verb":verb})
        )
        .is_err());
    }
    // the root API's own mode: any valid name, no policy
    ctx.enforce = false;
    ctx.policy.services.clear();
    assert_eq!(
        run(
            &ctx,
            json!({"op":"service_control_local","name":"display-manager","verb":"restart"})
        )
        .code,
        Code::Ok
    );
    assert_eq!(
        run(
            &ctx,
            json!({"op":"service_control_local","name":"backup.timer","verb":"boot_disable"})
        )
        .code,
        Code::Ok
    );
    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(
        calls.contains("restart display-manager") || calls.contains("display-manager restart"),
        "{calls}"
    );
    assert!(
        calls.contains("disable backup.timer") || calls.contains("del backup.timer"),
        "{calls}"
    );
}
