//! OS type at VM creation: `GET /api/vms/os-types`, and `os_type` on `POST /api/vms`
//! sets machine, firmware, TPM, disk and network models.
use crate::support::*;
use serde_json::json;
use std::process::Command;

#[tokio::test]
async fn os_type_sets_the_models_a_default_install_needs() {
    if !Command::new("qemu-img")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        eprintln!("qemu-img not installed: skipped");
        return;
    }
    let dir = scratch("vm-os-type");
    let mut srv = Server::new(&dir);
    srv.start();
    srv.wait_healthy().await;
    let a = srv.api().await;

    let (s, t) = a.get("/vms/os-types").await;
    assert_eq!(s, 200, "{t}");
    let ids: Vec<_> = t["types"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        ids,
        ["linux", "windows11", "windows_server", "other"],
        "{t}"
    );
    assert!(t["types"][1]["summary"].as_str().unwrap().contains("TPM"));

    let tag = std::process::id();
    let body = |id: String, mem: u64, disk: u64, os: &str| {
        json!({"id": id, "name": "os type test", "hypervisor": "qemu",
               "architecture": "x86_64", "cpus": 2, "memory": mem, "disk_size": disk,
               "status": "stopped", "display": {"protocol": "none"},
               "hardware": {"nets": []}, "os_type": os})
    };

    // Windows 11: UEFI + Secure Boot + TPM 2.0, SATA disk (no driver needed).
    let (s, vm) = a
        .post("/vms", body(format!("w11-{tag}"), 4096, 64, "windows11"))
        .await;
    if s == 400 && vm.to_string().contains("not installed") {
        // No OVMF/swtpm on this machine: the refusal says what to install.
        eprintln!("OVMF/swtpm missing here, Windows 11 create not checked: {vm}");
    } else {
        assert_eq!(s, 201, "{vm}");
        let hw = &vm["hardware"];
        assert_eq!(hw["machine"], "q35", "{vm}");
        assert_eq!(hw["firmware"], "ovmf", "{vm}");
        assert_eq!(hw["secure_boot"], true);
        assert_eq!(hw["tpm"], true);
        assert_eq!(hw["os_type"], "windows11");
        assert_eq!(vm["disks"][0]["disk_type"], "sata", "{vm}");
        assert!(hw["adv"]["hotplug_slots"].as_u64().unwrap_or(0) > 0, "{vm}");
    }

    // Too small for Windows 11: refused with what to do, nothing created.
    let (s, e) = a
        .post("/vms", body(format!("w11s-{tag}"), 2048, 64, "windows11"))
        .await;
    assert_eq!(s, 400, "{e}");
    assert!(e.to_string().contains("4096 MB"), "{e}");
    let (s, _) = a.get(&format!("/vms/w11s-{tag}")).await;
    assert_eq!(s, 404);

    // Linux: virtio disk. Other: used as sent.
    let (s, vm) = a
        .post("/vms", body(format!("lin-{tag}"), 512, 2, "linux"))
        .await;
    assert_eq!(s, 201, "{vm}");
    assert_eq!(vm["disks"][0]["disk_type"], "virtio", "{vm}");
    let (s, vm) = a
        .post("/vms", body(format!("oth-{tag}"), 512, 2, "other"))
        .await;
    assert_eq!(s, 201, "{vm}");
    assert!(vm["hardware"]["machine"].is_null() || vm["hardware"]["machine"] == "i440fx");
}
