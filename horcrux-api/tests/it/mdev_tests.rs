//! Passthrough devices and mediated devices (vGPU) over HTTP against a
//! freshly spawned horcrux-api. The CI runner has no IOMMU / vfio / mdev
//! hardware, so this proves the API contract (types, validation, refusal of
//! devices the host can't give, hostpci stored with the VM, the mdev routes
//! answering with an empty host); the QEMU arguments and the sysfs handling
//! are unit-tested against fixture trees (`vm::mdev`, `vm::qemu`).

use crate::support::{scratch, Server};
use serde_json::json;

#[tokio::test]
async fn hostpci_is_validated_refused_without_the_device_and_mdev_routes_answer() {
    let dir = scratch("mdev");
    let mut srv = Server::new(&dir);
    srv.start();
    srv.wait_healthy().await;
    let api = srv.api().await;

    let (s, v) = api
        .post(
            "/vms",
            json!({"id": "gpuvm", "name": "gpuvm", "hypervisor": "qemu", "architecture": "x86_64",
                   "cpus": 1, "memory": 256, "disk_size": 1, "status": "stopped"}),
        )
        .await;
    assert!(s == 200 || s == 201, "{v}");

    // malformed device strings never reach a QEMU command line
    for bad in ["", "0000:01:00.0,x-vga=on", "../../etc", "01:00.9"] {
        let (s, v) = api
            .put(
                "/vms/gpuvm/config",
                json!({"hardware": {"hostpci": [{"device": bad}]}}),
            )
            .await;
        assert!(s == 400 || s == 422, "{bad:?}: {s} {v}");
    }
    // duplicates / two primary GPUs
    let (s, _) = api
        .put(
            "/vms/gpuvm/config",
            json!({"hardware": {"hostpci": [{"device": "01:00.0"}, {"device": "0000:01:00.0"}]}}),
        )
        .await;
    assert!(s == 400 || s == 422, "duplicate device: {s}");

    // a well-formed device this host doesn't have (or hasn't bound to
    // vfio-pci) is refused with the reason, and nothing is stored
    let (s, v) = api
        .put(
            "/vms/gpuvm/config",
            json!({"hardware": {"hostpci": [{"device": "0000:ff:1f.7"}]}}),
        )
        .await;
    assert!(s == 400 || s == 422, "{s} {v}");
    assert!(v.to_string().contains("does not exist"), "{v}");
    let (s, v) = api
        .put(
            "/vms/gpuvm/config",
            json!({"hardware": {"hostpci": [{"device": "6b1f3a6e-5d0b-4b5f-9f61-0123456789ab"}]}}),
        )
        .await;
    assert!(s == 400 || s == 422, "{s} {v}");
    assert!(v.to_string().contains("mediated device"), "{v}");
    let (s, v) = api.get("/vms/gpuvm").await;
    assert_eq!(s, 200);
    assert!(
        v["hardware"]["hostpci"].is_null() || v["hardware"]["hostpci"] == json!([]),
        "{v}"
    );

    // mdev routes: an empty host has no types or devices
    let (s, v) = api.get("/gpu/mdev/types").await;
    assert_eq!(s, 200, "{v}");
    assert!(v.is_array());
    let (s, v) = api.get("/gpu/mdev/devices").await;
    assert_eq!(s, 200, "{v}");
    assert!(v.is_array());
    let (s, v) = api
        .post(
            "/gpu/mdev/devices",
            json!({"parent": "0000:00:02.0", "type": "i915-GVTg_V5_4"}),
        )
        .await;
    assert!(
        s == 404 || s == 409 || s == 500 || s == 400,
        "no such parent must be refused: {s} {v}"
    );
    let (s, _) = api
        .post("/gpu/mdev/devices", json!({"parent": "../x", "type": "y"}))
        .await;
    assert!(s == 400 || s == 422, "path-like parent: {s}");
    assert_eq!(
        api.delete("/gpu/mdev/devices/11111111-1111-4111-8111-111111111111")
            .await,
        404
    );
    assert!(matches!(
        api.delete("/gpu/mdev/devices/..%2Fetc").await,
        400 | 404 | 422
    ));
}

#[tokio::test]
async fn hostpci_can_be_removed_via_the_plain_vm_put_alias() {
    // The operator's escape hatch: an adopted VM whose passthrough device
    // keeps it from booting must be editable through the obvious route. A
    // plain `PUT /api/vms/:id` (not .../config) used to 405; it now updates
    // the VM, so dropping the device with an empty hostpci list works and
    // persists.
    let dir = scratch("hostpci-remove");
    let mut srv = Server::new(&dir);
    srv.start();
    srv.wait_healthy().await;
    let api = srv.api().await;

    let (s, _) = api
        .post(
            "/vms",
            json!({"id": "router", "name": "router", "hypervisor": "qemu", "architecture": "x86_64",
                   "cpus": 1, "memory": 256, "disk_size": 1, "status": "stopped"}),
        )
        .await;
    assert!(s == 200 || s == 201);

    // The plain alias accepts a hardware update (empty hostpci) and a rename.
    let (s, v) = api
        .put(
            "/vms/router",
            json!({"name": "router-no-pci", "hardware": {"hostpci": []}}),
        )
        .await;
    assert_eq!(s, 200, "plain PUT /api/vms/:id must update, not 405: {v}");

    let (s, v) = api.get("/vms/router").await;
    assert_eq!(s, 200);
    assert_eq!(v["name"], "router-no-pci", "{v}");
    assert!(
        v["hardware"]["hostpci"].is_null() || v["hardware"]["hostpci"] == json!([]),
        "hostpci must be gone after removal: {v}"
    );
}

#[tokio::test]
async fn pci_inventory_routes_answer_and_refuse_bad_requests() {
    let dir = scratch("pci");
    let mut srv = Server::new(&dir);
    srv.start();
    srv.wait_healthy().await;
    let api = srv.api().await;

    let (s, v) = api.get("/gpu/pci/status").await;
    assert_eq!(s, 200, "{v}");
    assert!(
        v["iommu_enabled"].is_boolean() && v["message"].is_string(),
        "{v}"
    );
    // gaming-VM readiness: host facts + one row per GPU with a verdict
    let (s, g) = api.get("/gpu/pci/gaming-check").await;
    assert_eq!(s, 200, "{g}");
    assert!(
        g["kvm"].is_boolean() && g["cpus"]["online"].is_array(),
        "{g}"
    );
    assert!(g["suggested_vcpus"].as_u64().is_some_and(|n| n >= 1), "{g}");
    for gpu in g["gpus"].as_array().expect("gpus") {
        assert!(
            matches!(
                gpu["verdict"].as_str(),
                Some("ready" | "ready-with-warnings" | "single-gpu" | "blocked")
            ),
            "{gpu}"
        );
    }
    let (s, v) = api.get("/gpu/pci/devices").await;
    assert_eq!(s, 200, "{v}");
    let devs = v.as_array().expect("array");
    for d in devs.iter().take(5) {
        assert!(
            d["address"].is_string() && d["class_name"].is_string(),
            "{d}"
        );
        assert!(d["vms"].as_array().is_some_and(|a| a.is_empty()), "{d}");
    }
    // not a PCI address / no such device / traversal
    let (s, _) = api
        .post("/gpu/pci/devices/nonsense/bind-vfio", json!({}))
        .await;
    assert!(s == 400 || s == 422, "{s}");
    let (s, _) = api
        .post("/gpu/pci/devices/0000:ff:1f.7/bind-vfio", json!({}))
        .await;
    assert_eq!(s, 404);
    let (s, _) = api
        .post("/gpu/pci/devices/0000:ff:1f.7/unbind-vfio", json!({}))
        .await;
    assert_eq!(s, 404);
    let (s, _) = api
        .post("/gpu/pci/devices/..%2F..%2Fetc/bind-vfio", json!({}))
        .await;
    assert!(matches!(s, 400 | 404 | 422), "{s}");
}
