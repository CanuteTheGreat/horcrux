//! NAS snapshot policies and replication tasks through the real server (USE=nas).
//!
//! The handlers once selected columns the migrations never created, so every
//! call answered 500 or an empty list and no test noticed. These tests start the
//! real `horcrux-api`:
//!
//! * create / list / get / edit / delete of both objects, their refusals, and a
//!   run (which fails with a reason, as this test node has no such dataset);
//! * a database left by the release BEFORE this fix (migrations up to 031, rows
//!   written with the columns 015/016 made) is updated by the new binary, and
//!   its rows are listed, edited and run;
//! * the server log never says "Internal API error".
//!
//! Real snapshots, pruning and replication run on a real ZFS pool in
//! `tests/nas_zfs_auto_e2e.sh`.

use crate::support::*;
use serde_json::json;
use sqlx::sqlite::SqlitePoolOptions;
use std::time::Duration;

async fn wait_run_end(a: &Api, path: &str) -> serde_json::Value {
    for _ in 0..60 {
        let (s, v) = a.get(path).await;
        assert_eq!(s, 200, "{path}: {v}");
        if v["running"] == json!(false)
            && v["last_status"] != json!("running")
            && !v["last_status"].is_null()
        {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    panic!("{path}: the run never ended");
}

#[tokio::test]
async fn snapshot_policies_and_replication_tasks_crud() {
    let dir = scratch("nas-auto-crud");
    let mut srv = Server::new(&dir);
    srv.start();
    srv.wait_healthy().await;
    let a = srv.api().await;

    // ---- snapshot policy
    let (s, _) = a
        .post(
            "/nas/snapshot-policies",
            json!({"name": "p", "dataset": "tank/$(x)"}),
        )
        .await;
    assert!(s == 400 || s == 422, "bad dataset: {s}");
    let (s, _) = a
        .post(
            "/nas/snapshot-policies",
            json!({"name": "p", "dataset": "tank/data", "schedule": "every day"}),
        )
        .await;
    assert!(s == 400 || s == 422, "bad schedule: {s}");
    let (s, _) = a
        .post("/nas/snapshot-policies", json!({"dataset": "tank/data"}))
        .await;
    assert_eq!(s, 400, "missing name");
    let (s, p) = a
        .post(
            "/nas/snapshot-policies",
            json!({"name": "nightly", "dataset": "tank/data", "schedule": "30 2 * * *", "retention": {"count": 5, "daily": 7}}),
        )
        .await;
    assert!(s == 200 || s == 201, "create: {s} {p}");
    assert_eq!(p["dataset"], "tank/data");
    assert_eq!(p["recursive"], true);
    assert_eq!(p["retention"]["count"], 5);
    assert_eq!(p["retention"]["daily"], 7);
    assert!(
        p["retention"]["hourly"].is_null(),
        "a retention object replaces the defaults: {p}"
    );
    assert!(p["next_run"].as_i64().unwrap() > p["created_at"].as_i64().unwrap());
    assert!(p["last_run"].is_null() && p["last_status"].is_null());
    let id = p["id"].as_str().unwrap().to_string();
    let (s, _) = a
        .post(
            "/nas/snapshot-policies",
            json!({"name": "nightly", "dataset": "tank/x"}),
        )
        .await;
    assert_eq!(s, 409, "duplicate name");
    let (s, d) = a
        .post(
            "/nas/snapshot-policies",
            json!({"name": "defaults", "dataset": "tank/y"}),
        )
        .await;
    assert!(s == 200 || s == 201);
    assert_eq!(
        d["retention"]["hourly"], 24,
        "no retention given: the old defaults"
    );
    assert_eq!(d["schedule"], "0 * * * *");
    let (s, l) = a.get("/nas/snapshot-policies").await;
    assert_eq!(s, 200);
    assert_eq!(l.as_array().unwrap().len(), 2, "{l}");
    let (s, g) = a.get(&format!("/nas/snapshot-policies/{id}")).await;
    assert_eq!(s, 200);
    assert_eq!(g["name"], "nightly");
    let (s, e) = a
        .put(
            &format!("/nas/snapshot-policies/{id}"),
            json!({"schedule": "0 4 * * *", "enabled": false, "retention": {"hourly": 3}}),
        )
        .await;
    assert_eq!(s, 200, "{e}");
    assert_eq!(e["schedule"], "0 4 * * *");
    assert_eq!(e["enabled"], false);
    assert!(e["next_run"].is_null(), "a paused policy has no next run");
    assert_eq!(e["retention"]["hourly"], 3);
    assert_eq!(e["retention"]["count"], 0, "the count rule is off now");
    let (s, _) = a
        .put(
            &format!("/nas/snapshot-policies/{id}"),
            json!({"schedule": "nope"}),
        )
        .await;
    assert_eq!(s, 400);
    let (s, _) = a
        .put("/nas/snapshot-policies/none", json!({"enabled": true}))
        .await;
    assert_eq!(s, 404);
    // a run on a node without that dataset ends failed, with the reason on the row
    let (s, r) = a
        .post(&format!("/nas/snapshot-policies/{id}/run"), json!({}))
        .await;
    assert_eq!(s, 200, "{r}");
    assert_eq!(r["status"], "started");
    let done = wait_run_end(&a, &format!("/nas/snapshot-policies/{id}")).await;
    assert_eq!(done["last_status"], "failed");
    assert!(
        !done["last_message"].as_str().unwrap_or("").is_empty(),
        "{done}"
    );
    assert!(done["last_run"].as_i64().is_some());
    assert_eq!(a.delete(&format!("/nas/snapshot-policies/{id}")).await, 200);
    assert_eq!(a.delete(&format!("/nas/snapshot-policies/{id}")).await, 404);

    // ---- replication task
    let (s, _) = a
        .post(
            "/nas/replication/tasks",
            json!({"name": "t", "source_dataset": "tank/data", "target_dataset": "nopool"}),
        )
        .await;
    assert!(s == 400 || s == 422, "destination below a pool: {s}");
    let (s, _) = a
        .post(
            "/nas/replication/tasks",
            json!({"name": "t", "source_dataset": "tank/data", "target_dataset": "tank/data"}),
        )
        .await;
    assert_eq!(s, 400, "local copy onto itself");
    let (s, _) = a.post("/nas/replication/tasks", json!({"name": "t", "source_dataset": "tank/data", "target_host": "-oProxyCommand=x", "target_dataset": "b/c"})).await;
    assert_eq!(s, 400, "host that is an ssh option");
    let (s, t) = a
        .post(
            "/nas/replication/tasks",
            json!({"name": "to-b", "source_dataset": "tank/data", "target_host": "node-b", "target_dataset": "backup/data", "schedule": "0 1 * * *"}),
        )
        .await;
    assert!(s == 200 || s == 201, "{s} {t}");
    assert_eq!(t["transport"], "ssh");
    assert_eq!(t["target_host"], "node-b");
    assert_eq!(t["dest_dataset"], "backup/data");
    let tid = t["id"].as_str().unwrap().to_string();
    let (s, l) = a.post("/nas/replication/tasks", json!({"name": "local", "source_dataset": "tank/data", "target_dataset": "second/copy", "schedule": ""})).await;
    assert!(s == 200 || s == 201, "{l}");
    assert_eq!(l["transport"], "local");
    assert!(l["schedule"].is_null(), "empty schedule = manual only");
    let lid = l["id"].as_str().unwrap().to_string();
    let (s, all) = a.get("/nas/replication/tasks").await;
    assert_eq!(s, 200);
    assert_eq!(all.as_array().unwrap().len(), 2);
    let (s, e) = a
        .put(
            &format!("/nas/replication/tasks/{tid}"),
            json!({"schedule": "0 5 * * *", "enabled": false}),
        )
        .await;
    assert_eq!(s, 200, "{e}");
    assert_eq!(e["enabled"], false);
    assert_eq!(e["schedule"], "0 5 * * *");
    let (s, r) = a
        .post(&format!("/nas/replication/tasks/{lid}/run"), json!({}))
        .await;
    assert_eq!(s, 200, "{r}");
    assert!(r["history_id"].is_i64());
    let done = wait_run_end(&a, &format!("/nas/replication/tasks/{lid}")).await;
    assert_eq!(done["last_status"], "failed");
    assert!(!done["last_message"].as_str().unwrap_or("").is_empty());
    let (s, h) = a
        .get(&format!("/nas/replication/tasks/{lid}/history"))
        .await;
    assert_eq!(s, 200);
    assert_eq!(h[0]["status"], "failed");
    assert!(
        h[0]["error_message"]
            .as_str()
            .is_some_and(|m| !m.is_empty()),
        "{h}"
    );
    assert_eq!(h[0]["trigger"], "manual");
    assert_eq!(
        a.delete(&format!("/nas/replication/tasks/{lid}")).await,
        200
    );
    assert_eq!(
        a.delete(&format!("/nas/replication/tasks/{tid}")).await,
        200
    );
    assert_eq!(
        a.delete(&format!("/nas/replication/tasks/{tid}")).await,
        404
    );
    let (_, h) = a
        .get(&format!("/nas/replication/tasks/{lid}/history"))
        .await;
    assert_eq!(h, json!([]), "the history goes with the task");

    let log = srv.log_text();
    assert!(!log.contains("Internal API error"), "{log}");
}

/// What the release before this fix left behind: migrations up to 031 ran, and the
/// only rows that can exist were written with the columns 015/016 made.
#[tokio::test]
async fn database_of_the_previous_release_is_updated_and_its_rows_work() {
    let dir = scratch("nas-auto-old-db");
    let mut srv = Server::new(&dir);
    std::fs::create_dir_all(srv.data()).unwrap();
    let db = srv.data().join("horcrux.db");
    {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect(&format!("sqlite://{}?mode=rwc", db.display()))
            .await
            .unwrap();
        horcrux_api::db::migrations::run_migrations_until(
            &pool,
            Some("032_nas_snapshot_policy_run_state"),
        )
        .await
        .unwrap();
        // the old state really lacks the new columns
        assert!(sqlx::query("SELECT prefix FROM nas_snapshot_policies")
            .fetch_all(&pool)
            .await
            .is_err());
        sqlx::query("INSERT INTO nas_snapshot_policies (id, name, target_pattern, schedule, keep_count, keep_days, enabled, created_at, updated_at) VALUES ('old-p', 'legacy', 'tank/legacy', '0 3 * * *', 10, 14, 1, 1700000000, 1700000000)")
            .execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO nas_replication_tasks (id, name, source_dataset, dest_dataset, dest_host, schedule, created_at, updated_at) VALUES ('old-t', 'legacy-copy', 'tank/legacy', 'backup/legacy', 'nas2', '0 4 * * *', 1700000000, 1700000000)")
            .execute(&pool).await.unwrap();
        pool.close().await;
    }
    srv.start();
    srv.wait_healthy().await;
    let a = srv.api().await;
    let (s, p) = a.get("/nas/snapshot-policies/old-p").await;
    assert_eq!(s, 200, "{p}");
    assert_eq!(p["dataset"], "tank/legacy");
    assert_eq!(p["retention"]["count"], 10);
    assert_eq!(p["retention"]["daily"], 14);
    assert_eq!(
        p["prefix"], "hxauto",
        "the new column has its default on an old row"
    );
    assert_eq!(p["enabled"], true);
    let (s, t) = a.get("/nas/replication/tasks/old-t").await;
    assert_eq!(s, 200, "{t}");
    assert_eq!(t["target_host"], "nas2");
    assert_eq!(t["target_dataset"], "backup/legacy");
    assert_eq!(t["ssh_user"], "root");
    let (s, e) = a
        .put(
            "/nas/snapshot-policies/old-p",
            json!({"retention": {"count": 3}}),
        )
        .await;
    assert_eq!(s, 200, "{e}");
    let (s, r) = a.post("/nas/snapshot-policies/old-p/run", json!({})).await;
    assert_eq!(s, 200, "{r}");
    let done = wait_run_end(&a, "/nas/snapshot-policies/old-p").await;
    assert_eq!(done["last_status"], "failed"); // no such dataset on this node: a reason, not a 500
                                               // a second start applies nothing more and keeps everything
    let first_log = srv.log_text();
    assert!(!first_log.contains("Internal API error"), "{first_log}");
    srv.restart_after(nix::sys::signal::Signal::SIGTERM).await;
    let a = srv.api().await;
    let (s, l) = a.get("/nas/snapshot-policies").await;
    assert_eq!(s, 200);
    assert_eq!(l.as_array().unwrap().len(), 1);
    assert_eq!(
        l[0]["last_status"], "failed",
        "the last result survives a restart"
    );
    let log = srv.log_text();
    assert!(!log.contains("Internal API error"), "{log}");
}
