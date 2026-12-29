//! Database compatibility probe between two builds of the database layer (sqlx 0.8 / libsqlite3-sys
//! 0.30 and sqlx 0.9 / libsqlite3-sys >= 0.39). Driven by `ci/db-compat.py`, which runs the build of
//! the previous release and the build of HEAD alternately on ONE database file:
//!
//! * `write DB ROUND N` opens (and migrates) the database, commits N VMs, users, sessions and
//!   stacks (ROUND is part of every value), then dies by SIGABRT without closing the pool, so the
//!   -wal (and -shm) of a power cut are left behind;
//! * `dump DB` opens the database (migrations are a no-op when they ran), runs
//!   `PRAGMA integrity_check` and prints one line: counts and a digest of everything the
//!   application reads back (VMs, users, sessions, stacks).
//!
//! Not part of any shipped binary: an example of the crate. Written for both sqlx versions: static
//! SQL only, no `AssertSqlSafe`.

use horcrux_core::db::{stacks, users, vms, Database};
use serde_json::{json, Value};
use sqlx::Row;

fn fnv(bytes: &[u8]) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

#[tokio::main]
async fn main() {
    let a: Vec<String> = std::env::args().collect();
    match a.get(1).map(String::as_str) {
        Some("write") => {
            let (path, round, n) = (&a[2], &a[3], a[4].parse::<usize>().unwrap());
            let db = Database::new(&format!("sqlite://{path}"))
                .await
                .expect("open");
            db.migrate().await.expect("migrate");
            for i in 0..n {
                let id = format!("r{round}-vm{i}");
                let vm = serde_json::from_value(json!({
                    "id": id, "name": format!("vm {round}/{i} ünï"), "hypervisor": "qemu",
                    "memory": 512 + i, "cpus": 1 + (i % 4), "disk_size": 8, "status": "stopped"
                }))
                .expect("vm");
                vms::create_vm(db.pool(), &vm).await.expect("create_vm");
                let user = serde_json::from_value(json!({
                    "id": format!("r{round}-u{i}"), "username": format!("user-{round}-{i}"),
                    "password_hash": "x", "email": format!("u{i}@example.com"), "role": "viewer",
                    "realm": "local", "enabled": true
                }))
                .expect("user");
                users::create_user(db.pool(), &user)
                    .await
                    .expect("create_user");
                let session = serde_json::from_value(json!({
                    "id": format!("r{round}-s{i}"), "user_id": format!("r{round}-u{i}"),
                    "expires_at": "2031-05-04T03:02:01Z"
                }))
                .expect("session");
                users::create_session(db.pool(), &session)
                    .await
                    .expect("create_session");
                stacks::create_stack(
                    db.pool(),
                    &stacks::StackRecord {
                        id: format!("r{round}-st{i}"),
                        name: format!("stack-{round}-{i}"),
                        runtime: "docker".into(),
                        compose_yaml: "services: {}\n".into(),
                        created_at: 1_700_000_000 + i as i64,
                        updated_at: 1_700_000_100 + i as i64,
                    },
                )
                .await
                .expect("create_stack");
            }
            // The power cut: no close(), no checkpoint. SIGABRT skips every destructor.
            std::process::abort();
        }
        Some("dump") => {
            let db = Database::new(&format!("sqlite://{}", a[2]))
                .await
                .expect("open");
            db.migrate().await.expect("migrate");
            let ic: String = sqlx::query("PRAGMA integrity_check")
                .fetch_one(db.pool())
                .await
                .unwrap()
                .get(0);
            let ver: String = sqlx::query_scalar("SELECT sqlite_version()")
                .fetch_one(db.pool())
                .await
                .unwrap();
            let mut vm_list = db.list_vms().await.expect("list_vms");
            vm_list.sort_by(|x, y| x.id.cmp(&y.id));
            let mut user_list = users::list_users(db.pool()).await.expect("list_users");
            user_list.sort_by(|x, y| x.id.cmp(&y.id));
            let mut sessions = users::list_sessions(db.pool(), None)
                .await
                .expect("list_sessions");
            sessions.sort_by(|x, y| x.id.cmp(&y.id));
            let mut stack_list = stacks::list_stacks(db.pool()).await.expect("list_stacks");
            stack_list.sort_by(|x, y| x.id.cmp(&y.id));
            let doc: Value = json!({
                "vms": vm_list, "users": user_list.iter().map(|u| json!([u.id, u.username, u.email, u.role, u.realm, u.enabled])).collect::<Vec<_>>(),
                "sessions": sessions, "stacks": stack_list,
            });
            println!(
                "integrity={ic} sqlite={ver} digest={} tables=vms={},users={},sessions={},stacks={}",
                fnv(serde_json::to_string(&doc).unwrap().as_bytes()),
                vm_list.len(),
                user_list.len(),
                sessions.len(),
                stack_list.len()
            );
        }
        _ => {
            eprintln!("usage: db_compat write DB ROUND N | dump DB");
            std::process::exit(2);
        }
    }
}
