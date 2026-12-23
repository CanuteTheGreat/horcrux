//! Per-user preferences: GET/PUT /api/auth/me/prefs against a real server.

use crate::support::{scratch, Api, Server};
use serde_json::{json, Value};

const PATH: &str = "/auth/me/prefs";

fn row_count(srv: &Server, user_id: &str) -> String {
    let db = srv.data().join("horcrux.db");
    let out = std::process::Command::new("python3")
        .arg("-c")
        .arg(
            "import sqlite3,sys; print(sqlite3.connect(sys.argv[1]).execute(\
             'select count(*) from user_prefs where user_id=?', (sys.argv[2],)).fetchone()[0])",
        )
        .arg(&db)
        .arg(user_id)
        .output()
        .expect("python3 sqlite3");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[tokio::test]
async fn user_prefs_roundtrip_isolation_and_cleanup() {
    let dir = scratch("prefs");
    let mut srv = Server::new(&dir);
    srv.start();
    srv.wait_healthy().await;
    let adm = srv.api().await;

    // empty to begin with
    let (s, v) = adm.get(PATH).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v, json!({"prefs": {}, "updated_at": null}));

    // merge
    let (s, v) = adm.put(PATH, json!({"ui_v2": true, "theme": "dark"})).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["prefs"], json!({"ui_v2": true, "theme": "dark"}));
    assert!(v["updated_at"].as_i64().unwrap() > 0);
    let (s, v) = adm.put(PATH, json!({"lang": "en"})).await;
    assert_eq!(s, 200);
    assert_eq!(
        v["prefs"],
        json!({"ui_v2": true, "theme": "dark", "lang": "en"})
    );
    let (s, got) = adm.get(PATH).await;
    assert_eq!(s, 200);
    assert_eq!(got["prefs"], v["prefs"]);

    // null deletes
    let (s, v) = adm.put(PATH, json!({"theme": null})).await;
    assert_eq!(s, 200);
    assert_eq!(v["prefs"], json!({"ui_v2": true, "lang": "en"}));

    // 422 cases, each with a plain message, and nothing stored
    let deep = json!({"k": {"a": {"b": {"c": {"d": 1}}}}});
    let big = json!({"big": "x".repeat(17 * 1024)});
    for (what, body) in [
        ("array body", json!([1, 2])),
        ("long key", json!({"a".repeat(65): 1})),
        ("bad key chars", json!({"Bad Key": 1})),
        ("too deep", deep),
        ("too big", big),
    ] {
        let (s, v) = adm.put(PATH, body).await;
        assert_eq!(s, 422, "{what}: {v}");
        assert!(v.to_string().len() > 10, "{what}: {v}");
    }
    let r = adm
        .c
        .put(format!("{}{}", adm.base, PATH))
        .bearer_auth(&adm.token)
        .header("content-type", "application/json")
        .body("not json")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 422);
    let (_, v) = adm.get(PATH).await;
    assert_eq!(v["prefs"], json!({"ui_v2": true, "lang": "en"}));

    // a second user starts empty and cannot see or change the admin's
    let (s, u) = adm
        .post(
            "/users",
            json!({"username": "prefsbob", "password": "prefs-bob-pass-1", "email": "bob@example.com"}),
        )
        .await;
    assert_eq!(s, 201, "{u}");
    let bob_id = u["id"].as_str().unwrap().to_string();
    let bob = Api::login_with(srv.client(), &srv.base(), "prefsbob", "prefs-bob-pass-1").await;
    let (s, v) = bob.get(PATH).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["prefs"], json!({}));
    let (s, v) = bob.put(PATH, json!({"theme": "light"})).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["prefs"], json!({"theme": "light"}));
    let (_, v) = adm.get(PATH).await;
    assert_eq!(v["prefs"], json!({"ui_v2": true, "lang": "en"}));
    // the path cannot name another user
    let (s, _) = bob.get(&format!("{PATH}/{bob_id}")).await;
    assert!(s == 404 || s == 405, "{s}");

    // API keys see the owner's prefs
    let (s, k) = bob
        .post("/users/prefsbob/api-keys", json!({"name": "prefs"}))
        .await;
    assert_eq!(s, 200, "{k}");
    let r = bob
        .c
        .get(format!("{}{}", bob.base, PATH))
        .header("X-API-Key", k["key"].as_str().unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["prefs"], json!({"theme": "light"}));

    // unauthenticated
    let r = bob
        .c
        .get(format!("{}{}", bob.base, PATH))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);

    // deleting the user removes the row
    assert_eq!(row_count(&srv, &bob_id), "1");
    assert_eq!(adm.delete(&format!("/users/{bob_id}")).await, 204);
    assert_eq!(row_count(&srv, &bob_id), "0");
}
