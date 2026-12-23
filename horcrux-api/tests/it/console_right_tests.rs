//! The console right alone gives the console of that guest and nothing more.
//!
//! Pure (no server): every route the server registers is mapped through the
//! same `requirement()` the middleware uses, for a principal whose only grant
//! is VM.Console (or one of its sub-rights) on one guest of each type.
//! Whatever such a principal may reach must be listed in the allow-lists
//! below (this guest's console, input, clipboard, files, usb, microphone
//! channels - nothing that configures, powers, clones, snapshots, migrates,
//! backs up or deletes the guest, and nothing about another guest or the node).
use horcrux_api::auth::privileges::{builtin_roles, requirement, Requirement};
use horcrux_common::auth::Privilege;
use std::collections::BTreeSet;

fn registered_routes() -> Vec<(String, String)> {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = vec![];
    let mut dirs: Vec<std::path::PathBuf> = ["app", "api"].iter().map(|d| src.join(d)).collect();
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            if e.path().is_dir() {
                dirs.push(e.path());
            } else {
                files.push(e.path());
            }
        }
    }
    let route = regex::Regex::new(r#"\.route\(\s*"([^"]+)",\s*((?:[^()]|\([^()]*\))*)\)"#).unwrap();
    let method = regex::Regex::new(r"\b(get|post|put|delete|patch)\(").unwrap();
    let mut out = vec![];
    for f in files {
        let text = std::fs::read_to_string(&f).unwrap();
        for cap in route.captures_iter(&text) {
            for m in method.captures_iter(&cap[2]) {
                out.push((m[1].to_uppercase(), cap[1].to_string()));
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

fn concrete(pattern: &str, id: &str) -> String {
    pattern
        .split('/')
        .map(|s| if s.starts_with(':') { id } else { s })
        .collect::<Vec<_>>()
        .join("/")
}

const CONSOLE_RIGHTS: [Privilege; 6] = [
    Privilege::VmConsole,
    Privilege::VmConsoleInput,
    Privilege::VmConsoleClipboard,
    Privilege::VmConsoleAudioMic,
    Privilege::VmConsoleFiles,
    Privilege::VmConsoleUsb,
];

/// Routes (by pattern) a console-only grant on one guest may reach, with the
/// reason. Anything else reachable is a finding.
const ALLOWED: &[&str] = &[
    // VM consoles (noVNC, SPICE, serial) and the guest agent exec channel
    "/api/vms/:id/console",
    "/api/vms/:id/vnc",
    "/api/vms/:id/spice",
    "/api/vms/:id/serial",
    "/api/vms/:id/terminal",
    "/api/vms/:id/exec",
    "/api/vms/:id/guest-exec",
    // container consoles / exec
    "/api/containers/:id/console-ticket",
    "/api/containers/:id/exec-ticket",
    "/api/containers/:id/exec",
    "/api/containers/:id/console",
    "/api/containers/:id/terminal",
    // Horcrux Console (hxc) of this guest
    "/api/console/:vm_id/hxc",
    "/api/console/:vm_id/hxc/status",
    "/api/console/:vm_id/hxc/ticket",
    "/api/console/:vm_id/hxc/local-ticket",
    "/api/console/:vm_id/hxc/sessions",
    "/api/console/:vm_id/hxc/sessions/:session_id",
    // ticket-minting routes of the classic console API
    "/api/console/:vm_id/vnc",
    "/api/console/:vm_id/spice",
    "/api/console/:vm_id/serial",
    "/api/console/:vm_id/spice-file",
    "/api/console/:vm_id/novnc",
    "/api/console/:vm_id/websocket",
    "/api/console/:vm_id/paste-audit",
];

fn reachable(priv_: Privilege, kind: &str, id: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for (method, pattern) in registered_routes() {
        let path = concrete(&pattern, id);
        let hit = match requirement(&method, &path) {
            Requirement::Privilege { privilege, path: p } => {
                privilege == priv_ && p == format!("/{kind}/{id}")
            }
            // the guest-scoped grant may satisfy a "something below" read
            Requirement::AnyBelow { privilege, prefix } => {
                privilege == priv_ && format!("/{kind}/{id}").starts_with(&prefix)
            }
            Requirement::SelfOr {
                privilege, path: p, ..
            } => privilege == priv_ && p == format!("/{kind}/{id}"),
            Requirement::Public | Requirement::Authenticated => false,
        };
        if hit {
            out.insert(format!("{method} {pattern}"));
        }
    }
    out
}

fn check(kind: &str) {
    let id = "guest-under-test";
    let mut bad = vec![];
    let mut total = 0;
    for p in CONSOLE_RIGHTS {
        for r in reachable(p, kind, id) {
            total += 1;
            let pat = r.split_once(' ').unwrap().1;
            if !ALLOWED.contains(&pat) {
                bad.push(format!("{p:?}: {r}"));
            }
        }
    }
    assert!(
        total > 0,
        "no console routes found for {kind}: scanner broke"
    );
    assert!(
        bad.is_empty(),
        "a console-only grant on a {kind} reaches more than its console:\n{}",
        bad.join("\n")
    );
}

#[test]
fn console_right_on_a_vm_reaches_only_its_console() {
    check("vms");
}

#[test]
fn console_right_on_a_container_reaches_only_its_console() {
    check("containers");
}

/// A grant on one guest says nothing about another guest.
#[test]
fn console_right_is_bound_to_the_guest_path() {
    for kind in ["vms", "containers"] {
        for r in reachable(Privilege::VmConsole, kind, "mine") {
            let pat = r.split_once(' ').unwrap().1;
            let other = concrete(pat, "theirs");
            let (m, _) = r.split_once(' ').unwrap();
            if let Requirement::Privilege { path, .. } = requirement(m, &other) {
                assert!(!path.ends_with("/mine"), "{r} still names the first guest");
                assert!(path.ends_with("/theirs"), "{r} -> {path}");
            }
        }
    }
}

/// Per built-in role: holding the console right never brings along power,
/// config, clone, snapshot, migrate, backup or delete on a guest unless the
/// role lists that privilege itself.
#[test]
fn every_builtin_role_console_access_is_separate_from_other_guest_rights() {
    let sensitive = [
        ("POST", "/api/vms/g/start", Privilege::VmPowerMgmt),
        ("POST", "/api/vms/g/stop", Privilege::VmPowerMgmt),
        ("PUT", "/api/vms/g/config", Privilege::VmConfig),
        ("DELETE", "/api/vms/g", Privilege::VmAllocate),
        ("POST", "/api/vms/g/clone", Privilege::VmClone),
        ("POST", "/api/vms/g/snapshots", Privilege::VmSnapshot),
        ("POST", "/api/vms/g/migrate", Privilege::VmMigrate),
        ("POST", "/api/vms/g/backup", Privilege::VmBackup),
        (
            "POST",
            "/api/vms/g/console/guest-tools/install",
            Privilege::VmConfig,
        ),
        ("POST", "/api/containers/g/start", Privilege::VmPowerMgmt),
        ("DELETE", "/api/containers/g", Privilege::VmAllocate),
    ];
    let mut checked = 0;
    for (name, _, privs) in builtin_roles() {
        for (m, path, want) in sensitive {
            match requirement(m, path) {
                Requirement::Privilege { privilege, .. } => {
                    assert_eq!(privilege, want, "{m} {path} needs {privilege:?}");
                    // a role without `want` has no way in, whatever console rights it holds
                    if !privs.contains(&want) {
                        assert!(
                            !CONSOLE_RIGHTS.contains(&privilege),
                            "{name}: {m} {path} is satisfied by a console right"
                        );
                    }
                    checked += 1;
                }
                other => panic!("{m} {path} -> {other:?}"),
            }
        }
    }
    assert!(checked >= 100, "{checked}");
}
