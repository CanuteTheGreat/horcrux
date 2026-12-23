//! Editing a RUNNING VM through the real API binary and a real QEMU:
//!
//! * `POST /api/vms/:id/changes` with `dry_run` says per field whether it
//!   applies now (`live`), after a restart (`restart`) or is refused, and
//!   changes nothing;
//! * memory and CPUs grow in the running QEMU (checked over QMP), the name
//!   changes, the rest is stored as pending beside the current value;
//! * `PUT /config` with the whole form never reverts a pending value;
//! * a pending field is reverted alone, or all at once;
//! * stop + start applies what waited and clears it.
use crate::support::*;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::Command;

fn have(b: &str) -> bool {
    Command::new(b)
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn field<'a>(r: &'a Value, name: &str) -> &'a Value {
    r["fields"]
        .as_array()
        .and_then(|a| a.iter().find(|f| f["field"] == name))
        .unwrap_or_else(|| panic!("no field {name} in {r}"))
}

#[tokio::test]
async fn a_running_vm_takes_hotplug_now_and_keeps_the_rest_pending() {
    if !have("qemu-system-x86_64") || !have("qemu-img") {
        eprintln!("qemu not installed: skipped");
        return;
    }
    let dir = scratch("vm-pending");
    let mut srv = Server::new(&dir);
    srv.start();
    srv.wait_healthy().await;
    let a = srv.api().await;

    let id = format!("pend{}", std::process::id());
    let (s, b) = a
        .post(
            "/vms",
            json!({"id": id, "name": "pending test", "hypervisor": "qemu",
                   "architecture": "x86_64", "cpus": 1, "memory": 128, "disk_size": 1,
                   "status": "stopped", "display": {"protocol": "none"},
                   "hardware": {"adv": {"max_cpus": 4, "max_memory_mb": 1024}}}),
        )
        .await;
    assert!((200..300).contains(&s), "create: {s} {b}");
    let disk = PathBuf::from(b["disks"][0]["path"].as_str().expect("disk path"));

    // Stopped VM: nothing is pending, the edit is saved at once.
    let (s, r) = a
        .post(
            &format!("/vms/{id}/changes"),
            json!({"set": {"hardware.balloon": true}}),
        )
        .await;
    assert_eq!(s, 200, "{r}");
    assert_eq!(r["running"], false);
    assert_eq!(r["applied"], json!(["hardware.balloon"]), "{r}");
    let (_, p) = a.get(&format!("/vms/{id}/pending")).await;
    assert_eq!(p["pending"], json!([]));
    let (s, _) = a
        .post(
            &format!("/vms/{id}/changes"),
            json!({"set": {"hardware.balloon": false}}),
        )
        .await;
    assert_eq!(s, 200);

    let (s, b) = a.post(&format!("/vms/{id}/start"), json!({})).await;
    assert!((200..300).contains(&s), "start: {s} {b}");
    let qmp_sock = disk.with_extension("qmp.sock");
    wait_until("qmp socket", 20, || qmp_sock.exists()).await;

    // Preview: nothing changes.
    let set = json!({"memory": 256, "cpus": 2, "name": "renamed", "hardware.balloon": true,
                     "hardware.machine": "q35"});
    let (s, r) = a
        .post(
            &format!("/vms/{id}/changes"),
            json!({"set": set, "dry_run": true}),
        )
        .await;
    assert_eq!(s, 200, "{r}");
    assert_eq!(r["dry_run"], true);
    assert_eq!(r["running"], true);
    assert_eq!(field(&r, "memory")["mode"], "live", "{r}");
    assert_eq!(field(&r, "cpus")["mode"], "live");
    assert_eq!(field(&r, "name")["mode"], "live");
    assert_eq!(field(&r, "hardware.balloon")["mode"], "restart");
    assert_eq!(field(&r, "hardware.machine")["mode"], "restart");
    assert!(
        field(&r, "hardware.balloon")["reason"]
            .as_str()
            .unwrap()
            .contains("restart"),
        "{r}"
    );
    let (_, vm) = a.get(&format!("/vms/{id}")).await;
    assert_eq!(
        (vm["memory"].as_u64(), vm["cpus"].as_u64()),
        (Some(128), Some(1))
    );

    // Real edit: live now, the rest pending.
    let (s, r) = a
        .post(&format!("/vms/{id}/changes"), json!({"set": set}))
        .await;
    assert_eq!(s, 200, "{r}");
    let mut applied: Vec<&str> = r["applied"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    applied.sort_unstable();
    assert_eq!(applied, ["cpus", "memory", "name"], "{r}");
    let mut waiting: Vec<&str> = r["pending_restart"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    waiting.sort_unstable();
    assert_eq!(waiting, ["hardware.balloon", "hardware.machine"], "{r}");
    assert_eq!(r["config"]["memory"], 256);
    assert_eq!(r["config"]["cpus"], 2);
    assert_eq!(r["config"]["name"], "renamed");

    // QEMU really has them.
    let cpus = qmp(&qmp_sock, json!({"execute": "query-cpus-fast"}));
    assert_eq!(
        cpus["return"].as_array().map(|a| a.len()),
        Some(2),
        "{cpus}"
    );
    let mem = qmp(&qmp_sock, json!({"execute": "query-memory-size-summary"}));
    assert_eq!(
        mem["return"]["base-memory"].as_u64().unwrap()
            + mem["return"]["plugged-memory"].as_u64().unwrap_or(0),
        256 * 1024 * 1024,
        "{mem}"
    );

    // Pending list: current beside pending.
    let (s, p) = a.get(&format!("/vms/{id}/pending")).await;
    assert_eq!(s, 200);
    assert_eq!(p["running"], true);
    assert_eq!(p["restart_required"], true);
    let list = p["pending"].as_array().unwrap();
    assert_eq!(list.len(), 2, "{p}");
    let m = list
        .iter()
        .find(|e| e["field"] == "hardware.machine")
        .unwrap();
    assert_eq!(m["pending"], "q35");
    assert_eq!(m["mode"], "restart");
    assert!(m["since"].as_i64().unwrap() > 1_700_000_000);

    // Re-sending the whole form (a client that never heard of pending) keeps them.
    let (_, vm) = a.get(&format!("/vms/{id}")).await;
    let (s, r) = a
        .put(
            &format!("/vms/{id}/config"),
            json!({"name": "renamed", "cpus": 2, "memory": 256, "hardware": vm["hardware"]}),
        )
        .await;
    assert_eq!(s, 200, "{r}");
    assert_eq!(
        r["hardware"]["adv"]["pending"].as_object().map(|o| o.len()),
        Some(2),
        "pending must survive a full-form PUT: {r}"
    );

    // Shrinking memory waits for a restart; a locked VM refuses.
    let (s, r) = a
        .post(
            &format!("/vms/{id}/changes"),
            json!({"set": {"memory": 128}}),
        )
        .await;
    assert_eq!(s, 200, "{r}");
    assert_eq!(r["pending_restart"], json!(["memory"]));
    assert!(
        field(&r, "memory")["reason"]
            .as_str()
            .unwrap()
            .contains("grow"),
        "{r}"
    );

    // Revert one, then everything.
    let (s, p) = a
        .call(
            reqwest::Method::DELETE,
            &format!("/vms/{id}/pending/memory"),
            None,
        )
        .await;
    assert_eq!(s, 200, "{p}");
    assert_eq!(p["pending"].as_array().unwrap().len(), 2);
    let (s, _) = a
        .call(
            reqwest::Method::DELETE,
            &format!("/vms/{id}/pending/memory"),
            None,
        )
        .await;
    assert_eq!(s, 404, "reverting a field with nothing pending");
    let (s, p) = a
        .call(reqwest::Method::DELETE, &format!("/vms/{id}/pending"), None)
        .await;
    assert_eq!(s, 200);
    assert_eq!(p["pending"], json!([]));
    assert_eq!(p["restart_required"], false);

    // Setting a field back to what runs drops its pending entry.
    let _ = a
        .post(
            &format!("/vms/{id}/changes"),
            json!({"set": {"hardware.machine": "q35"}}),
        )
        .await;
    let (_, r) = a
        .post(
            &format!("/vms/{id}/changes"),
            json!({"set": {"hardware.machine": null}}),
        )
        .await;
    assert_eq!(field(&r, "hardware.machine")["result"], "unchanged", "{r}");
    let (_, p) = a.get(&format!("/vms/{id}/pending")).await;
    assert_eq!(p["pending"], json!([]), "{p}");

    // Wait for a restart, then it applies and clears.
    let _ = a
        .post(
            &format!("/vms/{id}/changes"),
            json!({"set": {"hardware.machine": "q35", "hardware.balloon": true}}),
        )
        .await;
    let (s, b) = a.post(&format!("/vms/{id}/stop"), json!({})).await;
    assert!((200..300).contains(&s), "stop: {s} {b}");
    wait_until("qemu gone", 30, || qemu_pid(&id).is_none()).await;
    let (_, p) = a.get(&format!("/vms/{id}/pending")).await;
    assert_eq!(p["running"], false);
    assert_eq!(
        p["restart_required"], false,
        "a stopped VM needs no restart: {p}"
    );
    assert_eq!(p["pending"].as_array().unwrap().len(), 2);
    let (s, b) = a.post(&format!("/vms/{id}/start"), json!({})).await;
    assert!((200..300).contains(&s), "start: {s} {b}");
    let (_, vm) = a.get(&format!("/vms/{id}")).await;
    assert_eq!(vm["hardware"]["machine"], "q35", "{vm}");
    assert_eq!(vm["hardware"]["balloon"], true);
    assert!(
        vm["hardware"]["adv"].get("pending").is_none(),
        "cleared at start: {vm}"
    );
    let (_, p) = a.get(&format!("/vms/{id}/pending")).await;
    assert_eq!(p["pending"], json!([]));

    let _ = a.post(&format!("/vms/{id}/stop"), json!({})).await;
    wait_until("qemu gone", 30, || qemu_pid(&id).is_none()).await;
    let _ = a.delete(&format!("/vms/{id}")).await;
}
