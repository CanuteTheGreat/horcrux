//! VM clones through the real API binary with real qemu-img disks
//! (per-push suite; needs qemu-img, and qemu-system-x86_64 for the failed
//! start check):
//!
//! * a linked clone's disk is a qcow2 overlay on the source disk, and a
//!   linked clone of that clone chains on top of it;
//! * deleting a VM whose disk backs linked clones is refused with 409
//!   naming every dependent (direct and further down the chain), and the
//!   disk stays; once the clones are gone the delete works (it used to
//!   delete the disk and leave the clones unbootable);
//! * every clone is recorded as a clone job (GET /api/clone-jobs used to
//!   stay empty), and a refused clone is not;
//! * a clone without an explicit id gets the next free number (`vm-100`,
//!   `vm-101`, ...; `GET /api/vms/next-id` says which), a chosen id (also a
//!   bare number) is used, and an id that's taken is refused before any
//!   disk is written;
//! * a QEMU start that fails (missing backing file) and a delete leave no
//!   `.qmp.sock` / `.serial.sock` behind.

use crate::support::*;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;

async fn disk_of(a: &Api, id: &str) -> PathBuf {
    let (s, vm) = a.get(&format!("/vms/{id}")).await;
    assert_eq!(s, 200, "{vm}");
    PathBuf::from(vm["disks"][0]["path"].as_str().expect("disk path"))
}

fn backing_of(disk: &Path) -> Option<PathBuf> {
    let out = Command::new("qemu-img")
        .args(["info", "--output=json", "-U"])
        .arg(disk)
        .output()
        .unwrap();
    assert!(out.status.success(), "qemu-img info {}", disk.display());
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    v["full-backing-filename"]
        .as_str()
        .or_else(|| v["backing-filename"].as_str())
        .map(PathBuf::from)
}

/// Files in the VM storage directory that belong to VM disk `disk`
/// (`<id>.qcow2`, `<id>.qmp.sock`, ...).
fn files_of(disk: &Path) -> Vec<String> {
    let stem = disk.file_stem().unwrap().to_string_lossy().to_string();
    let mut v: Vec<String> = std::fs::read_dir(disk.parent().unwrap())
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.starts_with(&format!("{stem}.")))
        .collect();
    v.sort();
    v
}

fn is_create_vm_id(id: &str) -> bool {
    id.strip_prefix("vm-")
        .is_some_and(|t| !t.is_empty() && t.chars().all(|c| c.is_ascii_digit()))
}

async fn clone(a: &Api, src: &str, body: Value) -> (u16, Value) {
    a.post(&format!("/vms/{src}/clone"), body).await
}

#[tokio::test]
async fn linked_clones_protect_their_base_and_are_recorded_as_jobs() {
    let dir = scratch("vm-clone");
    let mut srv = Server::new(&dir);
    srv.start();
    srv.wait_healthy().await;
    let a = srv.api().await;

    let src = format!("clsrc{}", std::process::id());
    let (s, b) = a
        .post(
            "/vms",
            json!({"id": src, "name": "clone source", "hypervisor": "qemu",
                   "architecture": "x86_64", "cpus": 1, "memory": 128, "disk_size": 1,
                   "status": "stopped", "display": {"protocol": "none"}}),
        )
        .await;
    assert!((200..300).contains(&s), "create source: {s} {b}");
    let src_disk = disk_of(&a, &src).await;
    assert!(src_disk.is_file());

    // Linked clone, no id: Create VM's id scheme, overlay on the source.
    let (s, linked) = clone(&a, &src, json!({"name": "cl linked", "mode": "linked"})).await;
    assert_eq!(s, 200, "linked clone: {linked}");
    let linked_id = linked["id"].as_str().unwrap().to_string();
    assert!(is_create_vm_id(&linked_id), "clone id {linked_id}");
    let linked_disk = disk_of(&a, &linked_id).await;
    assert_eq!(
        backing_of(&linked_disk).map(|p| std::fs::canonicalize(p).unwrap()),
        Some(std::fs::canonicalize(&src_disk).unwrap()),
        "linked clone disk is an overlay on the source"
    );

    // A linked clone of the linked clone chains on top of it.
    let (s, chained) = clone(
        &a,
        &linked_id,
        json!({"name": "cl chained", "mode": "linked"}),
    )
    .await;
    assert_eq!(s, 200, "chained clone: {chained}");
    let chained_id = chained["id"].as_str().unwrap().to_string();
    assert!(
        is_create_vm_id(&chained_id) && chained_id != linked_id,
        "{chained_id}"
    );
    let chained_disk = disk_of(&a, &chained_id).await;

    // Full clone: standalone disk.
    let (s, full) = clone(&a, &src, json!({"name": "cl full", "mode": "full"})).await;
    assert_eq!(s, 200, "full clone: {full}");
    let full_id = full["id"].as_str().unwrap().to_string();
    let full_disk = disk_of(&a, &full_id).await;
    assert_eq!(
        backing_of(&full_disk),
        None,
        "full clone has no backing file"
    );

    // An id that's taken is refused and the existing disk untouched.
    let before = std::fs::metadata(&linked_disk).unwrap().len();
    let (s, b) = clone(
        &a,
        &src,
        json!({"name": "dup", "id": linked_id, "mode": "full"}),
    )
    .await;
    assert_eq!(s, 409, "clone onto an existing id: {b}");
    assert!(backing_of(&linked_disk).is_some());
    assert_eq!(std::fs::metadata(&linked_disk).unwrap().len(), before);
    let (s, b) = clone(&a, &src, json!({"name": "x", "mode": "sideways"})).await;
    assert_eq!(s, 400, "bad mode: {b}");

    // Every clone is a completed clone job; the refused ones aren't jobs.
    let (s, jobs) = a.get("/clone-jobs").await;
    assert_eq!(s, 200, "{jobs}");
    let jobs = jobs.as_array().unwrap().clone();
    for (name, id, from) in [
        ("cl linked", &linked_id, &src),
        ("cl chained", &chained_id, &linked_id),
        ("cl full", &full_id, &src),
    ] {
        let j = jobs
            .iter()
            .find(|j| j["target_vm_name"] == name)
            .unwrap_or_else(|| panic!("no clone job for {name}: {jobs:?}"));
        assert_eq!(j["state"], "completed", "{j}");
        assert_eq!(j["progress"], 100, "{j}");
        assert_eq!(&j["target_vm_id"], id.as_str(), "{j}");
        assert_eq!(&j["source_vm_id"], from.as_str(), "{j}");
        let jid = j["id"].as_str().unwrap();
        let (s, one) = a.get(&format!("/clone-jobs/{jid}")).await;
        assert_eq!((s, &one["id"]), (200, &j["id"]), "{one}");
    }
    assert_eq!(jobs.len(), 3, "refused clones are not recorded: {jobs:?}");

    // The base of linked clones can't be deleted: 409 naming every
    // dependent (direct and chained); the disk stays.
    let (s, b) = a
        .call(reqwest::Method::DELETE, &format!("/vms/{src}"), None)
        .await;
    assert_eq!(s, 409, "delete base of linked clones: {b}");
    let msg = b["message"].as_str().unwrap_or_default();
    assert!(
        msg.contains(&linked_id) && msg.contains(&chained_id),
        "{msg}"
    );
    assert!(
        !msg.contains(&full_id),
        "a full clone is not a dependent: {msg}"
    );
    assert!(src_disk.is_file(), "base disk kept");
    let (s, _) = a.get(&format!("/vms/{src}")).await;
    assert_eq!(s, 200, "base VM still listed");
    // The middle of the chain is protected too.
    let (s, b) = a
        .call(reqwest::Method::DELETE, &format!("/vms/{linked_id}"), None)
        .await;
    assert_eq!(s, 409, "delete middle of a chain: {b}");

    // A start that fails after QEMU made its sockets (missing backing
    // file: the base disk is moved away behind the API's back) leaves no
    // sockets behind.
    if Command::new("qemu-system-x86_64")
        .arg("--version")
        .output()
        .is_ok()
    {
        let aside = src_disk.with_extension("aside");
        std::fs::rename(&src_disk, &aside).unwrap();
        let (s, b) = a.post(&format!("/vms/{linked_id}/start"), json!({})).await;
        assert!(
            s >= 400,
            "start without its backing file must fail: {s} {b}"
        );
        let left: Vec<String> = files_of(&linked_disk)
            .into_iter()
            .filter(|n| n.ends_with(".sock"))
            .collect();
        assert!(
            left.is_empty(),
            "sockets left after a failed start: {left:?}"
        );
        std::fs::rename(&aside, &src_disk).unwrap();
    }

    // A template's disk is protected the same way while a VM linked-cloned
    // from the template exists.
    let (s, tpl) = a
        .post(
            "/templates",
            json!({"vm_id": full_id, "name": "cl template"}),
        )
        .await;
    assert_eq!(s, 201, "create template: {tpl}");
    let tpl_id = tpl["id"].as_str().unwrap().to_string();
    let tplc = format!("{src}-tplc");
    let (s, b) = a
        .post(
            &format!("/templates/{tpl_id}/clone"),
            json!({"new_vm_id": tplc, "new_vm_name": tplc, "clone_type": "linked",
                   "storage_pool": null, "cloudinit_config": null}),
        )
        .await;
    assert!((200..300).contains(&s), "linked template clone: {s} {b}");
    let tplc_disk = disk_of(&a, &tplc).await;
    assert!(backing_of(&tplc_disk).is_some(), "template clone is linked");
    let (s, b) = a
        .call(
            reqwest::Method::DELETE,
            &format!("/templates/{tpl_id}"),
            None,
        )
        .await;
    assert_eq!(s, 409, "delete template under a linked clone: {b}");
    assert!(
        b["message"].as_str().unwrap_or_default().contains(&tplc),
        "{b}"
    );
    assert_eq!(a.delete(&format!("/vms/{tplc}")).await, 204);
    let (s, b) = a
        .call(
            reqwest::Method::DELETE,
            &format!("/templates/{tpl_id}"),
            None,
        )
        .await;
    assert!((200..300).contains(&s), "delete template: {s} {b}");

    // Stale sockets from a killed QEMU are removed with the VM.
    for ext in ["qmp.sock", "serial.sock"] {
        std::fs::write(chained_disk.with_extension(ext), b"").unwrap();
    }

    // Leaves first: then the base can go, and nothing of theirs is left.
    for (id, disk) in [
        (&chained_id, &chained_disk),
        (&linked_id, &linked_disk),
        (&full_id, &full_disk),
        (&src, &src_disk),
    ] {
        let (s, b) = a
            .call(reqwest::Method::DELETE, &format!("/vms/{id}"), None)
            .await;
        assert!((200..300).contains(&s), "delete {id}: {s} {b}");
        assert_eq!(files_of(disk), Vec::<String>::new(), "files left of {id}");
    }
}

/// A RUNNING VM clones live: the full clone is taken through QMP
/// blockdev-backup (it used to fail with qemu-img's "Failed to get shared
/// write lock"), the guest is never paused, the copy equals the disk it was
/// taken from, and a linked clone of a running VM is refused (409).
#[tokio::test]
async fn running_vm_is_cloned_live_without_pausing() {
    let have = |b: &str| {
        Command::new(b)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    };
    if !have("qemu-system-x86_64") || !have("qemu-img") || !have("qemu-io") {
        eprintln!("qemu not installed: skipped");
        return;
    }
    let dir = scratch("vm-clone-live");
    let mut srv = Server::new(&dir);
    srv.start();
    srv.wait_healthy().await;
    let a = srv.api().await;

    let src = format!("liveclone{}", std::process::id());
    let (s, b) = a
        .post(
            "/vms",
            json!({"id": src, "name": "live source", "hypervisor": "qemu",
                   "architecture": "x86_64", "cpus": 1, "memory": 128, "disk_size": 1,
                   "status": "stopped", "display": {"protocol": "none"}}),
        )
        .await;
    assert!((200..300).contains(&s), "create source: {s} {b}");
    let disk = disk_of(&a, &src).await;
    run(
        "qemu-io",
        &[
            "-f",
            "qcow2",
            "-c",
            "write -P 0x5a 1M 4M",
            &disk.to_string_lossy(),
        ],
    );
    let (s, b) = a.post(&format!("/vms/{src}/start"), json!({})).await;
    assert!((200..300).contains(&s), "start: {s} {b}");
    let qmp = disk.with_extension("qmp.sock");
    for _ in 0..100 {
        if qmp.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }

    // Linked clone of a running VM: refused with a reason.
    let (s, b) = clone(&a, &src, json!({"name": "no", "mode": "linked"})).await;
    assert_eq!(s, 409, "linked clone of a running VM: {b}");

    // Full clone, polled over QMP: the guest must stay "running".
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let poller = {
        let (stop, qmp) = (stop.clone(), qmp.clone());
        std::thread::spawn(move || {
            let mut seen = std::collections::BTreeSet::new();
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                if let Some(st) = qmp_status(&qmp) {
                    seen.insert(st);
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            seen
        })
    };
    let (s, full) = clone(
        &a,
        &src,
        json!({"name": "live full", "id": format!("{src}-c"), "mode": "full"}),
    )
    .await;
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let seen = poller.join().unwrap();
    assert_eq!(s, 200, "full clone of a running VM: {full}");
    assert!(
        seen.iter().all(|st| st == "running") && !seen.is_empty(),
        "the guest was never paused during the clone: {seen:?}"
    );
    let cdisk = disk_of(&a, full["id"].as_str().unwrap()).await;
    assert_eq!(backing_of(&cdisk), None, "standalone copy");
    let cmp = Command::new("qemu-img")
        .args(["compare", "-U", "-f", "qcow2", "-F", "qcow2"])
        .arg(&disk)
        .arg(&cdisk)
        .output()
        .unwrap();
    assert!(
        cmp.status.success(),
        "clone equals the source disk: {}",
        String::from_utf8_lossy(&cmp.stdout)
    );
    // The clone is detached from the source's QEMU again.
    let blocks = qmp_exec_raw(&qmp, "query-named-block-nodes");
    assert!(
        !blocks.contains(&format!("{src}-c.qcow2")),
        "clone target detached from QEMU: {blocks}"
    );

    let _ = a.post(&format!("/vms/{src}/stop"), json!({})).await;
    for id in [format!("{src}-c"), src.clone()] {
        let _ = a.delete(&format!("/vms/{id}")).await;
    }
}

/// The guest's run state from QMP query-status.
fn qmp_status(sock: &Path) -> Option<String> {
    let v = qmp_json(sock, "query-status")?;
    v["return"]["status"].as_str().map(String::from)
}

fn qmp_exec_raw(sock: &Path, cmd: &str) -> String {
    qmp_json(sock, cmd)
        .map(|v| v.to_string())
        .unwrap_or_default()
}

fn qmp_json(sock: &Path, cmd: &str) -> Option<Value> {
    use std::io::{BufRead, BufReader, Write};
    let s = std::os::unix::net::UnixStream::connect(sock).ok()?;
    s.set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .ok()?;
    let mut w = s.try_clone().ok()?;
    let mut r = BufReader::new(s);
    let mut line = String::new();
    r.read_line(&mut line).ok()?;
    writeln!(w, "{}", json!({"execute": "qmp_capabilities"})).ok()?;
    writeln!(w, "{}", json!({"execute": cmd})).ok()?;
    for _ in 0..20 {
        line.clear();
        if r.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let v: Value = serde_json::from_str(&line).ok()?;
        if v.get("return").is_some() && !v["return"].as_object().is_some_and(|o| o.is_empty()) {
            return Some(v);
        }
    }
    None
}

/// Clone with a target storage pool: the clone's disk is written into that
/// pool's directory and recorded on the disk; an unknown pool is refused
/// before anything is written. The pool list reports what each pool's space
/// comes from (`backing`), so totals count it once.
#[tokio::test]
async fn clone_into_a_chosen_storage_pool() {
    let dir = scratch("vm-clone-pool");
    let pool_dir = dir.join("pool-b");
    std::fs::create_dir_all(&pool_dir).unwrap();
    let mut srv = Server::new(&dir);
    srv.start();
    srv.wait_healthy().await;
    let a = srv.api().await;
    let (s, p) = a
        .post(
            "/storage/pools",
            json!({"name": "pool-b", "storage_type": "directory",
                   "path": pool_dir.to_string_lossy()}),
        )
        .await;
    assert!((200..300).contains(&s), "create pool: {s} {p}");
    let pool_id = p["id"].as_str().expect("pool id").to_string();
    let (s, pools) = a.get("/storage/pools").await;
    assert_eq!(s, 200);
    let me = pools
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == pool_id.as_str())
        .expect("new pool listed");
    assert!(
        me["backing"].as_str().is_some_and(|b| b.contains(':')),
        "pool backing: {me}"
    );

    let src = format!("clpool{}", std::process::id());
    let (s, b) = a
        .post(
            "/vms",
            json!({"id": src, "name": "pool source", "hypervisor": "qemu",
                   "architecture": "x86_64", "cpus": 1, "memory": 128, "disk_size": 1,
                   "status": "stopped", "display": {"protocol": "none"}}),
        )
        .await;
    assert!((200..300).contains(&s), "create: {s} {b}");
    let (s, c) = clone(
        &a,
        &src,
        json!({"name": "in pool b", "mode": "full", "storage": pool_id}),
    )
    .await;
    assert!((200..300).contains(&s), "clone into pool: {s} {c}");
    let disk = PathBuf::from(c["disks"][0]["path"].as_str().unwrap());
    assert!(disk.starts_with(&pool_dir), "{}", disk.display());
    assert!(disk.is_file());
    assert_eq!(c["disks"][0]["storage"], pool_id.as_str());

    let (s, e) = clone(
        &a,
        &src,
        json!({"name": "nowhere", "mode": "full", "storage": "no-such-pool"}),
    )
    .await;
    assert_eq!(s, 422, "unknown pool: {e}");
    let (_, jobs) = a.get("/clone-jobs").await;
    assert!(
        !jobs
            .as_array()
            .unwrap()
            .iter()
            .any(|j| j["target_vm_name"] == "nowhere"),
        "a refused clone is not recorded as a job"
    );
    let id = c["id"].as_str().unwrap().to_string();
    let _ = a.delete(&format!("/vms/{id}")).await;
    let _ = a.delete(&format!("/vms/{src}")).await;
}

/// Clone > Snapshot: the clone holds the disk as it was at the snapshot,
/// the source keeps its current data, a linked clone from a snapshot and an
/// unknown snapshot are refused, and the snapshot can be named by name.
#[tokio::test]
async fn clone_from_a_snapshot_gets_the_snapshot_state() {
    let dir = scratch("vm-clone-snap");
    let mut srv = Server::new(&dir);
    srv.start();
    srv.wait_healthy().await;
    let a = srv.api().await;
    let src = format!("clsnap{}", std::process::id());
    let (s, b) = a
        .post(
            "/vms",
            json!({"id": src, "name": "snap source", "hypervisor": "qemu",
                   "architecture": "x86_64", "cpus": 1, "memory": 128, "disk_size": 1,
                   "status": "stopped", "display": {"protocol": "none"}}),
        )
        .await;
    assert!((200..300).contains(&s), "create: {s} {b}");
    let disk = disk_of(&a, &src).await;
    let io = |cmd: &str, img: &Path| {
        let o = Command::new("qemu-io")
            .args(["-f", "qcow2", "-c", cmd])
            .arg(img)
            .output()
            .expect("qemu-io");
        let out = String::from_utf8_lossy(&o.stdout).to_string();
        assert!(
            o.status.success() && !out.contains("verification failed"),
            "qemu-io {cmd} {}: {out}",
            img.display()
        );
    };
    io("write -P 0x11 0 64k", &disk);
    let (s, snap) = a
        .post(
            &format!("/vms/{src}/snapshots"),
            json!({"name": "before", "include_memory": false}),
        )
        .await;
    assert_eq!(s, 200, "snapshot: {snap}");
    let snap_id = snap["id"].as_str().unwrap().to_string();
    io("write -P 0x22 0 64k", &disk);

    let (s, e) = clone(
        &a,
        &src,
        json!({"name": "linked from snap", "mode": "linked", "snapshot": snap_id}),
    )
    .await;
    assert_eq!(s, 400, "linked clone from a snapshot: {e}");
    let (s, e) = clone(
        &a,
        &src,
        json!({"name": "no snap", "mode": "full", "snapshot": "no-such-snapshot"}),
    )
    .await;
    assert_eq!(s, 404, "unknown snapshot: {e}");

    for (name, which) in [("by id", snap_id.as_str()), ("by name", "before")] {
        let (s, c) = clone(
            &a,
            &src,
            json!({"name": format!("from snap {name}"), "mode": "full", "snapshot": which}),
        )
        .await;
        assert!(
            (200..300).contains(&s),
            "clone from snapshot {name}: {s} {c}"
        );
        let cdisk = PathBuf::from(c["disks"][0]["path"].as_str().unwrap());
        assert_ne!(cdisk, disk);
        assert_eq!(backing_of(&cdisk), None, "a full copy, no backing file");
        io("read -P 0x11 0 64k", &cdisk);
        let id = c["id"].as_str().unwrap().to_string();
        let _ = a.delete(&format!("/vms/{id}")).await;
    }
    io("read -P 0x22 0 64k", &disk);
    let _ = a.delete(&format!("/vms/{src}/snapshots/{snap_id}")).await;
    let _ = a.delete(&format!("/vms/{src}")).await;
}

#[tokio::test]
async fn clones_get_the_next_free_number_and_the_id_can_be_chosen() {
    let dir = scratch("vm-clone-ids");
    let mut srv = Server::new(&dir);
    srv.start();
    srv.wait_healthy().await;
    let a = srv.api().await;

    // A source with an old-style timestamp id must not push the counter up.
    let src = "vm-1797983571";
    let (s, b) = a
        .post(
            "/vms",
            json!({"id": src, "name": "id source", "hypervisor": "qemu",
                   "architecture": "x86_64", "cpus": 1, "memory": 128, "disk_size": 1,
                   "status": "stopped", "display": {"protocol": "none"}}),
        )
        .await;
    assert!((200..300).contains(&s), "create source: {s} {b}");

    let (s, n) = a.get("/vms/next-id").await;
    assert_eq!(s, 200, "{n}");
    assert_eq!(n["id"], "vm-100", "first number");

    let (s, c1) = clone(&a, src, json!({"name": "first", "mode": "full"})).await;
    assert_eq!(s, 200, "{c1}");
    assert_eq!(c1["id"], "vm-100");
    let (s, c2) = clone(&a, src, json!({"name": "second", "mode": "full"})).await;
    assert_eq!(s, 200, "{c2}");
    assert_eq!(c2["id"], "vm-101", "the next number, not a timestamp");
    let (_, n) = a.get("/vms/next-id").await;
    assert_eq!(n["id"], "vm-102");

    // A chosen id: a bare number means vm-<number>.
    let (s, c3) = clone(
        &a,
        src,
        json!({"name": "chosen", "id": "250", "mode": "full"}),
    )
    .await;
    assert_eq!(s, 200, "{c3}");
    assert_eq!(c3["id"], "vm-250");
    let (_, n) = a.get("/vms/next-id").await;
    assert_eq!(n["id"], "vm-251", "counter follows the highest number");

    // Taken in either spelling, or not a valid id: refused, nothing written.
    for taken in ["vm-250", "250", "100"] {
        let (s, e) = clone(&a, src, json!({"name": "dup", "id": taken, "mode": "full"})).await;
        assert_eq!(s, 409, "{taken}: {e}");
    }
    let (s, e) = clone(
        &a,
        src,
        json!({"name": "bad", "id": "no spaces!", "mode": "full"}),
    )
    .await;
    assert_eq!(s, 400, "{e}");

    for id in ["vm-100", "vm-101", "vm-250", src] {
        let _ = a.delete(&format!("/vms/{id}")).await;
    }
}
