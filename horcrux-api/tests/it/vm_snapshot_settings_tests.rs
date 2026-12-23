//! A snapshot keeps the VM's settings; a rollback puts them back and says
//! what it restored ("disks and settings", never a bare "rolled back").
use crate::support::*;
use serde_json::json;
use std::process::Command;

#[tokio::test]
async fn rollback_restores_the_saved_settings_and_says_so() {
    if !Command::new("qemu-img")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        eprintln!("qemu-img not installed: skipped");
        return;
    }
    let dir = scratch("vm-snap-settings");
    let mut srv = Server::new(&dir);
    srv.start();
    srv.wait_healthy().await;
    let a = srv.api().await;

    let id = format!("snapset{}", std::process::id());
    let (s, b) = a
        .post(
            "/vms",
            json!({"id": id, "name": "snapshot settings", "hypervisor": "qemu",
                   "architecture": "x86_64", "cpus": 1, "memory": 256, "disk_size": 1,
                   "status": "stopped", "display": {"protocol": "none"}}),
        )
        .await;
    assert!((200..300).contains(&s), "create: {s} {b}");

    let (s, snap) = a
        .post(&format!("/vms/{id}/snapshots"), json!({"name": "before"}))
        .await;
    assert_eq!(s, 200, "snapshot: {snap}");
    assert_eq!(
        snap["settings_saved"], true,
        "new snapshots hold the settings"
    );
    let snap_id = snap["id"].as_str().expect("snapshot id").to_string();

    // Change settings after the snapshot.
    let (s, r) = a
        .post(
            &format!("/vms/{id}/changes"),
            json!({"set": {"cpus": 2, "memory": 512}}),
        )
        .await;
    assert_eq!(s, 200, "{r}");
    let (_, vm) = a.get(&format!("/vms/{id}")).await;
    assert_eq!(
        (vm["cpus"].as_u64(), vm["memory"].as_u64()),
        (Some(2), Some(512))
    );

    let (s, out) = a
        .post(&format!("/vms/{id}/snapshots/{snap_id}/restore"), json!({}))
        .await;
    assert_eq!(s, 200, "restore: {out}");
    assert_eq!(out["settings"], true, "{out}");
    let summary = out["summary"].as_str().unwrap_or_default();
    assert!(
        summary.contains("settings"),
        "summary says what came back: {out}"
    );
    let (_, vm) = a.get(&format!("/vms/{id}")).await;
    assert_eq!(
        (vm["cpus"].as_u64(), vm["memory"].as_u64()),
        (Some(1), Some(256)),
        "settings are back: {vm}"
    );

    // Opting out keeps the disks-only behaviour and says so.
    let (s, _) = a
        .post(&format!("/vms/{id}/changes"), json!({"set": {"cpus": 3}}))
        .await;
    assert_eq!(s, 200);
    let (s, out) = a
        .post(
            &format!("/vms/{id}/snapshots/{snap_id}/restore"),
            json!({"restore_settings": false}),
        )
        .await;
    assert_eq!(s, 200, "{out}");
    assert_eq!(out["settings"], false, "{out}");
    assert!(
        out["summary"]
            .as_str()
            .unwrap_or_default()
            .contains("disks only"),
        "{out}"
    );
    let (_, vm) = a.get(&format!("/vms/{id}")).await;
    assert_eq!(vm["cpus"].as_u64(), Some(3), "settings untouched: {vm}");
}
