//! Raw Incus VMs through the real API binary against a fake Incus daemon
//! (a unix socket named by HORCRUX_INCUS_SOCKET):
//!
//! * `GET /api/vms/incus` lists the daemon's instances and whether Horcrux
//!   manages them; a container is tracked on its own, a VM is not;
//! * `POST /api/vms/incus/adopt` records the VM (running, 6 CPUs, 10 GiB),
//!   a second adopt is a 409, a container or unknown name is refused;
//! * the adopted VM is in `/api/vms` and in the guest-power overview, the
//!   node's save/resume list;
//! * the daemon only ever sees GET requests: adopting and listing leave
//!   `migration.stateful`, `boot.host_shutdown_action` and the root
//!   `size.state` alone (a PATCH/PUT/POST/DELETE would change the instance).

use crate::support::*;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::sync::{Arc, Mutex};

fn instances() -> Value {
    json!([
        {"name": "labvm", "type": "virtual-machine", "status": "Running",
         "created_at": "2026-11-01T10:00:00Z",
         "config": {"limits.cpu": "6", "limits.memory": "10GiB",
                    "migration.stateful": "true",
                    "boot.host_shutdown_action": "stateful-stop"},
         "devices": {"root": {"type": "disk", "path": "/", "pool": "default",
                              "size": "40GiB", "size.state": "12GiB"}}},
        {"name": "sparevm", "type": "virtual-machine", "status": "Stopped",
         "config": {}, "devices": {}},
        {"name": "webbox", "type": "container", "status": "Running",
         "created_at": "2026-11-02T10:00:00Z",
         "config": {"limits.cpu": "2", "limits.memory": "512MiB"}, "devices": {}}
    ])
}

/// Serve the daemon API subset Horcrux reads; record every request line.
fn spawn_fake_incus(sock: &Path) -> Arc<Mutex<Vec<String>>> {
    let _ = std::fs::remove_file(sock);
    let l = UnixListener::bind(sock).unwrap();
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = seen.clone();
    std::thread::spawn(move || {
        for conn in l.incoming().flatten() {
            let log = log.clone();
            std::thread::spawn(move || {
                let mut conn = conn;
                let mut buf = Vec::new();
                let mut chunk = [0u8; 1024];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    match conn.read(&mut chunk) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                }
                let text = String::from_utf8_lossy(&buf).to_string();
                let line = text.lines().next().unwrap_or("").to_string();
                log.lock().unwrap().push(line.clone());
                let mut parts = line.split_whitespace();
                let (method, path) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
                let (code, body) = if method != "GET" {
                    (
                        403,
                        json!({"type": "error", "error": "read-only test daemon", "error_code": 403}),
                    )
                } else if path.starts_with("/1.0/instances?") {
                    (
                        200,
                        json!({"type": "sync", "status_code": 200, "metadata": instances()}),
                    )
                } else if let Some(name) = path.strip_prefix("/1.0/instances/") {
                    let name = name.split('?').next().unwrap_or("");
                    match instances()
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|i| i["name"] == name)
                    {
                        Some(i) => (
                            200,
                            json!({"type": "sync", "status_code": 200, "metadata": i}),
                        ),
                        None => (
                            404,
                            json!({"type": "error", "error": "not found", "error_code": 404}),
                        ),
                    }
                } else {
                    (
                        404,
                        json!({"type": "error", "error": "not found", "error_code": 404}),
                    )
                };
                let body = body.to_string();
                let _ = write!(
                    conn,
                    "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    seen
}

#[tokio::test]
async fn a_raw_incus_vm_is_listed_adopted_and_left_untouched() {
    let dir = scratch("incus-adopt");
    let sock = dir.join("incus.sock");
    let seen = spawn_fake_incus(&sock);
    let mut s = Server::new(&dir).env("HORCRUX_INCUS_SOCKET", &sock.to_string_lossy());
    s.start();
    s.wait_healthy().await;
    let a = s.api().await;

    let (st, list) = a.get("/vms/incus").await;
    assert_eq!(st, 200, "{list}");
    let by = |n: &str| -> Value {
        list.as_array()
            .unwrap()
            .iter()
            .find(|i| i["name"] == n)
            .unwrap_or_else(|| panic!("{n} not listed: {list}"))
            .clone()
    };
    let lab = by("labvm");
    assert_eq!(lab["runtime"], "incus");
    assert_eq!(lab["kind"], "virtual-machine");
    assert_eq!(lab["managed"], false);
    assert_eq!(lab["stateful"], true);
    assert_eq!(lab["host_shutdown_action"], "stateful-stop");
    assert_eq!(lab["size_state"], "12GiB");
    assert_eq!(
        (lab["cpus"].as_u64(), lab["memory_mb"].as_u64()),
        (Some(6), Some(10240))
    );
    // a container is tracked without asking
    assert_eq!(by("webbox")["managed"], true, "{list}");

    let (st, vm) = a.post("/vms/incus/adopt", json!({"name": "labvm"})).await;
    assert_eq!(st, 201, "{vm}");
    assert_eq!(vm["id"], "incus-labvm");
    assert_eq!(vm["hypervisor"], "incus");
    assert_eq!(vm["status"], "running");
    assert_eq!(vm["cpus"], 6);

    let (st, again) = a.post("/vms/incus/adopt", json!({"name": "labvm"})).await;
    assert_eq!(st, 409, "{again}");
    let (st, r) = a.post("/vms/incus/adopt", json!({"name": "webbox"})).await;
    assert_eq!(st, 404, "{r}");
    let (st, r) = a.post("/vms/incus/adopt", json!({"name": "nope"})).await;
    assert_eq!(st, 404, "{r}");
    let (st, r) = a
        .post(
            "/vms/incus/adopt",
            json!({"name": "x", "runtime": "docker"}),
        )
        .await;
    assert_eq!(st, 422, "{r}");

    let (_, vms) = a.get("/vms").await;
    assert!(
        vms.as_array()
            .unwrap()
            .iter()
            .any(|v| v["id"] == "incus-labvm"),
        "{vms}"
    );
    let (_, list) = a.get("/vms/incus").await;
    let lab = list
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["name"] == "labvm")
        .unwrap();
    assert_eq!(lab["managed"], true);
    assert_eq!(lab["id"], "incus-labvm");

    // The node's guest list (what horcrux-guests saves and resumes).
    let (st, power) = a.get("/nodes/guest-power").await;
    assert_eq!(st, 200, "{power}");
    let guests = power["guests"].as_array().expect("guests");
    let g = guests
        .iter()
        .find(|g| g["id"] == "incus-labvm")
        .unwrap_or_else(|| panic!("labvm missing from guest power: {power}"));
    assert_eq!(g["name"], "labvm");

    // It survives an API restart (the record is persisted).
    s.restart_after(nix::sys::signal::Signal::SIGTERM).await;
    let a = s.api().await;
    let (st, vm) = a.get("/vms/incus-labvm").await;
    assert_eq!(st, 200, "{vm}");
    assert_eq!(vm["status"], "running");

    // Nothing but reads ever reached the daemon.
    let seen = seen.lock().unwrap().clone();
    assert!(!seen.is_empty());
    let writes: Vec<_> = seen.iter().filter(|l| !l.starts_with("GET ")).collect();
    assert!(writes.is_empty(), "daemon was changed: {writes:?}");
}
