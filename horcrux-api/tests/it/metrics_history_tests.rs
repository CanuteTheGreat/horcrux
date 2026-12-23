//! Metrics history end to end: the real binary stores host series in its own
//! `metrics-history.db`, the read routes keep their shapes, and the history
//! survives a restart.

use crate::support::*;

#[tokio::test]
async fn history_is_listed_stored_on_disk_and_kept_over_a_restart() {
    let dir = scratch("metrics-history");
    let mut srv = Server::new(&dir);
    srv.start();
    srv.wait_healthy().await;
    let a = srv.api().await;

    // The collector samples the node at start: the series shows up at once.
    let mut idx = serde_json::Value::Null;
    for _ in 0..40 {
        let (s, v) = a.get("/monitoring/history").await;
        assert_eq!(s, 200, "{v}");
        idx = v;
        if idx["series"]
            .as_array()
            .is_some_and(|l| l.iter().any(|s| s["key"] == "node.cpu.usage"))
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    assert!(idx["history_days"].as_i64().unwrap() >= 7, "{idx}");
    assert_eq!(idx["persistent"], true, "{idx}");
    let s = idx["series"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["key"] == "node.cpu.usage")
        .unwrap_or_else(|| panic!("node.cpu.usage not listed: {idx}"));
    let first = s["first"].as_i64().unwrap();
    assert!(s["last"].as_i64().unwrap() >= first);

    // Old shape: array of {timestamp, value}.
    let (st, v) = a.get("/monitoring/history/node.cpu.usage").await;
    assert_eq!(st, 200, "{v}");
    let pts = v.as_array().unwrap();
    assert!(!pts.is_empty(), "{v}");
    assert!(pts[0]["timestamp"].is_i64() && pts[0]["value"].is_f64());

    // New params and the multi call.
    let now = chrono::Utc::now().timestamp();
    let q = format!("from={}&to={}&step=300&agg=max", now - 7 * 86_400, now + 60);
    let (st, v) = a
        .get(&format!("/monitoring/history/node.cpu.usage?{q}"))
        .await;
    assert_eq!(st, 200, "{v}");
    assert!(v[0]["timestamp"].is_i64(), "{v}");
    let (st, v) = a
        .get(&format!(
            "/monitoring/history-multi?keys=node.cpu.usage,nope&{q}"
        ))
        .await;
    assert_eq!(st, 200, "{v}");
    assert!(v["node.cpu.usage"][0][0].is_i64(), "{v}");
    assert_eq!(v["nope"].as_array().unwrap().len(), 0, "{v}");

    srv.restart_after(nix::sys::signal::Signal::SIGTERM).await;
    assert!(
        srv.data().join("metrics-history.db").exists(),
        "store file in the data dir"
    );
    let a = srv.api().await;
    let (_, v) = a.get("/monitoring/history").await;
    let s = v["series"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["key"] == "node.cpu.usage")
        .unwrap_or_else(|| panic!("series lost over the restart: {v}"));
    assert!(s["first"].as_i64().unwrap() <= first, "{v}");
}
