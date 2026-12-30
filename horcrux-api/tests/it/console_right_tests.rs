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
    // handler modules compiled in their own crate (2026-12-30)
    dirs.push(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../crates/horcrux-api-handlers/src/handlers"),
    );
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
    // the frame and label a native viewer draws (the web page has them in the page itself)
    "/api/console/:vm_id/hxc/frame",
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

/// Who may answer the question "may this domain's clipboard/file leave (or come in)?" (`POST /api/console/:vm/hxc/asks/:id`): the owner of
/// THAT domain (VM.Config on it), never somebody who only sees or operates its screen, and a grant on another guest says nothing.
#[test]
fn only_the_domains_owner_may_answer_its_questions() {
    let granted = |role: &str, on: &str, vm: &str| -> bool {
        let privs = builtin_roles()
            .into_iter()
            .find(|(n, _, _)| *n == role)
            .unwrap()
            .2;
        match requirement("POST", &format!("/api/console/{vm}/hxc/asks/abc123")) {
            Requirement::Privilege { privilege, path } => {
                privs.contains(&privilege) && (path == on || path.starts_with(&format!("{on}/")))
            }
            other => panic!("the answer route must need a privilege, got {other:?}"),
        }
    };
    // a console-only grant (every console sub-right at once) on this guest
    for p in CONSOLE_RIGHTS {
        match requirement("POST", "/api/console/a/hxc/asks/abc123") {
            Requirement::Privilege { privilege, .. } => {
                assert_ne!(privilege, p, "{p:?} answers a question")
            }
            other => panic!("{other:?}"),
        }
    }
    // an operator who may use the screen (console, input, clipboard, files, power) of this domain but does not own it
    assert!(
        !granted("VMUser", "/vms/a", "a"),
        "a user of the screen answered"
    );
    // an owner of ANOTHER domain only
    assert!(
        !granted("VMAdmin", "/vms/b", "a"),
        "the owner of another domain answered"
    );
    // the owner of this domain
    assert!(granted("VMAdmin", "/vms/a", "a"));
    // read-only roles never
    assert!(!granted("Auditor", "/vms/a", "a"));
}

/// The same, end to end against a running server with real accounts: console-only, a user of the screen, the owner of another
/// domain and the owner of this one each POST an answer.
#[tokio::test]
async fn the_ask_route_refuses_everybody_but_the_owner_of_the_domain() {
    use crate::support::{scratch, Server};
    use serde_json::json;
    let dir = scratch("ask-owner");
    let mut srv = Server::new(&dir);
    srv.start();
    srv.wait_healthy().await;
    let api = srv.api().await;
    let mut keys = vec![];
    for (name, role, privs, path) in [
        (
            "conly",
            "role-conly",
            json!([
                "VM.Console",
                "VM.Console.Input",
                "VM.Console.Clipboard",
                "VM.Console.Files"
            ]),
            "/vms/doma",
        ),
        ("screen", "VMUser", json!(null), "/vms/doma"),
        ("other", "VMAdmin", json!(null), "/vms/domb"),
        ("owner", "VMAdmin", json!(null), "/vms/doma"),
    ] {
        if !privs.is_null() {
            let (s, v) = api
                .post("/roles", json!({"name": role, "privileges": privs}))
                .await;
            assert_eq!(s, 201, "{v}");
        }
        let (s, v) = api
            .post("/users", json!({"username": name, "realm": "pam"}))
            .await;
        assert_eq!(s, 201, "{v}");
        let (s, v) = api
            .post("/acl", json!({"path": path, "subject_type": "user", "subject": format!("{name}@pam"), "role": role}))
            .await;
        assert_eq!(s, 201, "{v}");
        let (s, v) = api
            .post(&format!("/users/{name}@pam/api-keys"), json!({"name": "k"}))
            .await;
        assert_eq!(s, 200, "{v}");
        keys.push((name, v["key"].as_str().unwrap().to_string()));
    }
    let (bs, bv) = api
        .post(
            "/console/doma/hxc/asks/0123abcd",
            json!({"answer": "allow"}),
        )
        .await;
    println!("admin baseline: {bs} {bv}");
    let c = srv.client();
    let mut got = vec![];
    for (name, key) in &keys {
        let r = c
            .post(format!("{}/console/doma/hxc/asks/0123abcd", srv.base()))
            .header("X-API-Key", key)
            .json(&json!({"answer": "allow"}))
            .send()
            .await
            .unwrap();
        let st = r.status().as_u16();
        let body = r.text().await.unwrap_or_default();
        println!("ask answer by {name}: {st} {body}");
        got.push((*name, st));
    }
    for (name, st) in &got {
        if *name == "owner" {
            // allowed in: the question itself does not exist (404), which is not a refusal
            assert!(*st != 401 && *st != 403, "the owner was refused: {got:?}");
        } else {
            assert_eq!(*st, 403, "{name} may not answer: {got:?}");
        }
    }
}

/// The frame and label of a VM (what a native viewer draws around the picture) needs the console right on that VM, no more and no less.
#[tokio::test]
async fn the_frame_route_needs_the_console_right_on_that_vm() {
    use crate::support::{scratch, Server};
    use serde_json::json;
    let dir = scratch("frame-route");
    let mut srv = Server::new(&dir);
    srv.start();
    srv.wait_healthy().await;
    let api = srv.api().await;
    let (s, v) = api
        .post(
            "/roles",
            json!({"name": "role-conly", "privileges": ["VM.Console"]}),
        )
        .await;
    assert_eq!(s, 201, "{v}");
    let mut keys = vec![];
    for (name, path) in [("here", "/vms/doma"), ("there", "/vms/domb")] {
        let (s, v) = api
            .post("/users", json!({"username": name, "realm": "pam"}))
            .await;
        assert_eq!(s, 201, "{v}");
        let (s, v) = api
            .post("/acl", json!({"path": path, "subject_type": "user", "subject": format!("{name}@pam"), "role": "role-conly"}))
            .await;
        assert_eq!(s, 201, "{v}");
        let (s, v) = api
            .post(&format!("/users/{name}@pam/api-keys"), json!({"name": "k"}))
            .await;
        assert_eq!(s, 200, "{v}");
        keys.push((name, v["key"].as_str().unwrap().to_string()));
    }
    let c = srv.client();
    for (name, key) in &keys {
        let r = c
            .get(format!("{}/console/doma/hxc/frame", srv.base()))
            .header("X-API-Key", key)
            .send()
            .await
            .unwrap();
        let st = r.status().as_u16();
        println!("frame of doma for {name}: {st}");
        if *name == "here" {
            // allowed in: the VM does not exist on this scratch node (404), which is not a refusal
            assert!(st != 401 && st != 403, "the console user was refused: {st}");
        } else {
            assert_eq!(st, 403, "a console right on another VM is not enough");
        }
    }
    let r = c
        .get(format!("{}/console/doma/hxc/frame", srv.base()))
        .send()
        .await
        .unwrap();
    assert!(
        matches!(r.status().as_u16(), 401 | 403),
        "no credentials: {}",
        r.status()
    );
}
