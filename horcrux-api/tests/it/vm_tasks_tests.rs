//! State-changing actions are tasks: user, absolute start time, duration, result, live log.
use crate::support::*;
use serde_json::json;
use std::process::Command;

#[tokio::test]
async fn settings_edits_and_clones_are_tasks_with_times_result_and_log() {
    if !Command::new("qemu-img")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        eprintln!("qemu-img not installed: skipped");
        return;
    }
    let dir = scratch("vm-tasks");
    let mut srv = Server::new(&dir);
    srv.start();
    srv.wait_healthy().await;
    let a = srv.api().await;

    let id = format!("task{}", std::process::id());
    let (s, b) = a
        .post(
            "/vms",
            json!({"id": id, "name": "task test", "hypervisor": "qemu",
                   "architecture": "x86_64", "cpus": 1, "memory": 256, "disk_size": 1,
                   "status": "stopped", "display": {"protocol": "none"}}),
        )
        .await;
    assert!((200..300).contains(&s), "create: {s} {b}");

    // A settings edit (stopped VM: saved at once) is a task; its preview is not.
    let (s, _) = a
        .post(&format!("/vms/{id}/changes"), json!({"set": {"cpus": 2}}))
        .await;
    assert_eq!(s, 200);
    let (s, _) = a
        .post(
            &format!("/vms/{id}/changes"),
            json!({"set": {"cpus": 3}, "dry_run": true}),
        )
        .await;
    assert_eq!(s, 200);
    let (s, list) = a.get("/tasks?type=vm-config&limit=50").await;
    assert_eq!(s, 200, "{list}");
    let mine: Vec<_> = list
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["target"] == id.as_str())
        .collect();
    assert_eq!(mine.len(), 1, "one edit, the preview is not a task: {list}");
    let t = mine[0];
    assert_eq!(t["status"], "ok", "{t}");
    assert!(t["user"].as_str().is_some_and(|u| !u.is_empty()), "{t}");
    // Absolute times: ISO 8601 with an explicit offset (UTC), plus unix seconds.
    assert!(t["started_at"].as_str().unwrap().ends_with('Z'), "{t}");
    assert!(t["finished_at"].as_str().unwrap().ends_with('Z'), "{t}");
    assert!(t["start_time"].as_i64().unwrap() > 1_700_000_000, "{t}");
    assert!(t["duration_secs"].as_i64().unwrap() >= 0, "{t}");
    assert_eq!(t["progress"], 100, "{t}");
    assert!(
        t["result"].as_str().unwrap().contains("cpus"),
        "the result says what was applied: {t}"
    );

    // Live log, from a line on.
    let upid = t["upid"].as_str().unwrap();
    let (s, log) = a.get(&format!("/tasks/{upid}/log")).await;
    assert_eq!(s, 200, "{log}");
    let total = log["total"].as_u64().unwrap();
    assert!(total >= 2, "{log}");
    let (_, tail) = a
        .get(&format!("/tasks/{upid}/log?from={}", total - 1))
        .await;
    assert_eq!(tail["lines"].as_array().unwrap().len(), 1, "{tail}");
    assert_eq!(tail["running"], false);

    // A clone is a task of the source VM too.
    let (s, c) = a
        .post(
            &format!("/vms/{id}/clone"),
            json!({"name": "task clone", "mode": "full"}),
        )
        .await;
    assert_eq!(s, 200, "clone: {c}");
    let (_, list) = a.get("/tasks?type=vm-clone&limit=50").await;
    assert!(
        list.as_array()
            .unwrap()
            .iter()
            .any(|t| t["target"] == id.as_str() && t["status"] == "ok"),
        "{list}"
    );
}
