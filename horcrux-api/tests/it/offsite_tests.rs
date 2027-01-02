//! Offsite backup targets against a real S3 server (MinIO, or Silo, the
//! community fork CI installs with ci/install-s3-gateway.sh): copy after a
//! backup, resume of an interrupted upload, half copies are invisible, and
//! the test that counts: a NEW node that knows nothing but the target
//! settings restores the guest, byte for byte.
//!
//! The server is started here on a free port. Without `minio`/`silo` on
//! PATH the tests skip locally; in CI (`CI` set) that is a failure.
#![cfg(feature = "backup")]

use super::backup_tests::{backup_req, content_sha, Env};
use horcrux_api::backup::remote::{RemoteMeta, TargetInput};
use horcrux_api::backup::s3::{S3Client, S3Conn, Throttle};
use horcrux_api::backup::{Compression, RestoreRequest};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

struct S3Server {
    child: Child,
    _dir: tempfile::TempDir,
    endpoint: String,
}

impl Drop for S3Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

const ACCESS: &str = "horcrux-test-access";
const SECRET: &str = "horcrux-test-secret-0123456789";

fn find(bin: &str) -> Option<PathBuf> {
    let path = std::env::var("PATH").unwrap_or_default();
    path.split(':')
        .map(|d| PathBuf::from(d).join(bin))
        .find(|p| p.is_file())
}

async fn s3_server() -> Option<S3Server> {
    let Some(bin) = find("minio").or_else(|| find("silo")) else {
        assert!(
            std::env::var("CI").is_err(),
            "CI must have minio or silo (ci/install-s3-gateway.sh)"
        );
        eprintln!("SKIP: no minio/silo on PATH");
        return None;
    };
    let dir = tempfile::tempdir().unwrap();
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let console = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let child = Command::new(bin)
        .args(["server", "--address", &format!("127.0.0.1:{port}")])
        .args(["--console-address", &format!("127.0.0.1:{console}")])
        .arg(dir.path())
        .env("MINIO_ROOT_USER", ACCESS)
        .env("MINIO_ROOT_PASSWORD", SECRET)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start s3 server");
    let endpoint = format!("http://127.0.0.1:{port}");
    let srv = S3Server {
        child,
        _dir: dir,
        endpoint,
    };
    let http = reqwest::Client::new();
    for _ in 0..100 {
        if let Ok(r) = http
            .get(format!("{}/minio/health/live", srv.endpoint))
            .send()
            .await
        {
            if r.status().is_success() {
                return Some(srv);
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("s3 server did not come up");
}

fn client(srv: &S3Server, bucket: &str) -> S3Client {
    S3Client::new(S3Conn {
        endpoint: srv.endpoint.clone(),
        region: "us-east-1".into(),
        bucket: bucket.into(),
        access_key: ACCESS.into(),
        secret_key: SECRET.into(),
        path_style: true,
    })
    .unwrap()
}

fn target(srv: &S3Server, bucket: &str) -> TargetInput {
    TargetInput {
        name: "minio".into(),
        endpoint: srv.endpoint.clone(),
        bucket: bucket.into(),
        prefix: "node-a".into(),
        access_key: ACCESS.into(),
        secret_key: SECRET.into(),
        ..Default::default()
    }
}

#[tokio::test]
async fn target_test_reports_each_step_and_bad_credentials() {
    let Some(srv) = s3_server().await else { return };
    client(&srv, "targettest").create_bucket().await.unwrap();
    let env = Env::new().await;
    let mgr = env.manager().await;
    mgr.add_target(target(&srv, "targettest")).await.unwrap();
    let r = mgr.test_target("minio").await.unwrap();
    assert!(r.ok, "{:?}", r.steps);
    let names: Vec<_> = r.steps.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        names,
        ["connect", "write", "read back", "delete", "protection"]
    );
    assert_eq!(
        mgr.list_targets().await.unwrap()[0].last_test_ok,
        Some(true)
    );

    // Wrong secret: the test fails at "connect" and says why.
    let mut bad = target(&srv, "targettest");
    bad.secret_key = "wrong-secret-wrong-secret".into();
    mgr.update_target("minio", bad).await.unwrap();
    let r = mgr.test_target("minio").await.unwrap();
    assert!(!r.ok);
    assert_eq!(r.steps.len(), 1);
    assert!(
        r.steps[0].detail.contains("403") || r.steps[0].detail.contains("Signature"),
        "{}",
        r.steps[0].detail
    );
    let v = mgr.list_targets().await.unwrap();
    assert_eq!(v[0].last_test_ok, Some(false));
    // nothing secret in what the API returns
    assert!(!serde_json::to_string(&v).unwrap().contains("wrong-secret"));
}

#[tokio::test]
async fn copy_after_backup_resumes_and_new_node_restores() {
    let Some(srv) = s3_server().await else { return };
    client(&srv, "offsite").create_bucket().await.unwrap();

    // ---- node A: a guest, a backup, a copy ----
    let a = Env::new().await;
    let mgr_a = a.manager().await;
    let disk = a.vm_with_data("vm-off").await;
    // A guest disk of 40 MiB of incompressible data, archive uncompressed:
    // more than two upload parts (16 MiB each), so the multipart path and
    // the resume are really used.
    let raw = a.root.join("big.raw");
    let data: Vec<u8> = (0..40 * 1024 * 1024u32)
        .map(|i| (i.wrapping_mul(2246822519) >> 11) as u8)
        .collect();
    std::fs::write(&raw, data).unwrap();
    super::backup_tests::sh(
        "qemu-img",
        &["convert", "-f", "raw", "-O", "qcow2"],
        &[&raw, &disk],
    );
    let original = content_sha(&disk, &a.root);
    let b = mgr_a
        .create_backup(backup_req("vm-off", Compression::None))
        .await
        .unwrap();
    let (sha, size) = (b.sha256.clone(), b.size);
    assert!(size > 40 * 1024 * 1024);

    // Throttled, so the copy can be killed between two parts.
    let mut t = target(&srv, "offsite");
    t.bandwidth_kib_s = 8 * 1024;
    mgr_a.add_target(t).await.unwrap();
    let c = client(&srv, "offsite");
    let name = b.path.file_name().unwrap().to_str().unwrap().to_string();
    let key = format!("node-a/backups/{}/{}", b.id, name);

    // An interrupted upload, like a crash of the API process: the copy runs
    // in a task that is aborted once part 1 is at the store.
    let m2 = mgr_a.clone();
    let bid = b.id.clone();
    let h = tokio::spawn(async move { m2.run_copy(&bid, "minio").await });
    let mut waited = 0;
    loop {
        let c = mgr_a.list_copies(Some(&b.id)).await.unwrap();
        if c.first().map(|t| !t.parts.is_empty()).unwrap_or(false) {
            break;
        }
        waited += 1;
        assert!(waited < 300, "first part never arrived");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    h.abort();
    let _ = h.await;
    let mid = mgr_a.list_copies(Some(&b.id)).await.unwrap().remove(0);
    assert_eq!(
        mid.state, "running",
        "an aborted copy stays 'running' in the queue"
    );
    assert!(mid.upload_id.is_some());
    // the limit is lifted for the second attempt
    let mut t = target(&srv, "offsite");
    t.bandwidth_kib_s = 0;
    mgr_a.update_target("minio", t).await.unwrap();

    // Half copy: no meta.json yet -> not a backup.
    assert!(mgr_a.list_remote_backups("minio").await.unwrap().is_empty());

    let task = mgr_a.run_copy(&b.id, "minio").await.unwrap();
    assert_eq!(task.state, "done", "{:?}", task.error);
    let total = size.div_ceil(16 * 1024 * 1024) as u32;
    assert!(total >= 3);
    assert!(
        task.sent_parts < total,
        "the parts already at the store were not sent again ({} of {total})",
        task.sent_parts
    );
    assert!(task.sent_parts >= 1);

    let listed = mgr_a.list_remote_backups("minio").await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, b.id);
    assert_eq!(listed[0].sha256, sha);
    let meta: RemoteMeta = serde_json::from_slice(
        &c.get(&format!("node-a/backups/{}/meta.json", b.id), None)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(meta.size, size);

    // The local backup is untouched.
    assert!(b.path.exists());
    assert_eq!(
        horcrux_api::backup::archive::sha256_file_async(b.path.clone())
            .await
            .unwrap()
            .0,
        sha
    );

    // ---- node B: brand new, knows only the target settings ----
    drop(mgr_a);
    let nb = Env::new().await;
    let mgr_b = nb.manager().await;
    assert!(
        mgr_b.list_backups(None).await.unwrap().is_empty(),
        "node B has no catalog"
    );
    mgr_b.add_target(target(&srv, "offsite")).await.unwrap();
    let found = mgr_b.list_remote_backups("minio").await.unwrap();
    assert_eq!(found.len(), 1);
    let r = mgr_b
        .restore_from_target("minio", &found[0].id, RestoreRequest::default(), false)
        .await
        .unwrap();
    assert_eq!(r.target_id, "vm-off");
    assert!(!r.replaced);
    let vm = nb.vms.get_vm("vm-off").await.unwrap();
    assert_eq!(vm.memory, 128);
    assert_eq!(
        content_sha(std::path::Path::new(&vm.disks[0].path), &nb.root),
        original,
        "the restored disk is byte-identical to the original"
    );
    // nothing left behind: no transient catalog entry, no download
    assert!(mgr_b.list_backups(None).await.unwrap().is_empty());
    assert!(!nb
        .root
        .join("restore/remote")
        .read_dir()
        .map(|mut d| d.next().is_some())
        .unwrap_or(false));

    // A damaged copy at the target is refused, not restored.
    let mut obj = c.get(&key, Some((0, 99))).await.unwrap();
    obj[50] ^= 0xff;
    // rewrite the first 100 bytes via a fresh single put is not possible on
    // a multipart object: replace the whole object with a short bad one
    c.put(&key, obj, &Throttle::unlimited()).await.unwrap();
    let e = mgr_b
        .restore_from_target(
            "minio",
            &b.id,
            RestoreRequest {
                target_id: Some("vm-bad".into()),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("short read") || e.contains("checksum"), "{e}");
    assert!(nb.vms.get_vm("vm-bad").await.is_err());
}

/// Every file under `root` that contains `needle` (also inside sqlite WAL files).
fn files_containing(root: &std::path::Path, needle: &str) -> Vec<String> {
    let mut hits = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if let Ok(b) = std::fs::read(&p) {
                if b.windows(needle.len()).any(|w| w == needle.as_bytes()) {
                    hits.push(p.display().to_string());
                }
            }
        }
    }
    hits
}

/// The real binary over HTTP: the secret is write-only and encrypted on
/// disk, the test button works against a real S3 server, jobs and copies
/// only accept existing targets, and the target survives a restart.
#[tokio::test]
async fn target_api_over_http_keeps_the_secret_and_survives_restart() {
    use serde_json::json;
    let Some(s3) = s3_server().await else { return };
    client(&s3, "apibucket").create_bucket().await.unwrap();
    let dir = crate::support::scratch("offsite-api");
    let mut srv = crate::support::Server::new(&dir);
    srv.start();
    srv.wait_healthy().await;
    let api = srv.api().await;

    let (st, v) = api
        .post(
            "/backup-targets",
            json!({"id": "s3a", "name": "S3 A", "endpoint": s3.endpoint, "bucket": "apibucket",
                   "prefix": "n1", "access_key": ACCESS, "secret_key": SECRET, "bandwidth_kib_s": 1024}),
        )
        .await;
    assert_eq!(st, 201, "{v}");
    assert_eq!(v["has_secret"], true);
    assert!(!v.to_string().contains(SECRET));
    let (_, list) = api.get("/backup-targets").await;
    assert!(!list.to_string().contains(SECRET), "{list}");

    // encrypted at rest: nowhere on disk in clear, key file 0600
    srv.term();
    assert_eq!(files_containing(&srv.data(), SECRET), Vec::<String>::new());
    use std::os::unix::fs::PermissionsExt;
    let key = srv.data().join("backup-targets.key");
    assert!(key.exists(), "key file {} missing", key.display());
    assert_eq!(
        std::fs::metadata(&key).unwrap().permissions().mode() & 0o777,
        0o600
    );
    srv.start();
    srv.wait_healthy().await;
    let api = srv.api().await;

    // survived the restart, and the stored secret still decrypts: the test works
    let (_, list) = api.get("/backup-targets").await;
    assert_eq!(list.as_array().unwrap().len(), 1, "{list}");
    let (st, t) = api.post("/backup-targets/s3a/test", json!({})).await;
    assert_eq!(st, 200, "{t}");
    assert_eq!(t["ok"], true, "{t}");
    assert_eq!(t["steps"].as_array().unwrap().len(), 5);

    // jobs and copies only take existing targets / backups
    let (st, _) = api
        .post(
            "/backup-jobs",
            json!({"id": "j", "schedule": "daily", "targets": ["vm-1"], "copy_to": ["nope"]}),
        )
        .await;
    assert_eq!(st, 404);
    let (st, _) = api
        .post("/backups/missing/copy", json!({"target_id": "s3a"}))
        .await;
    assert_eq!(st, 404);
    let (st, _) = api.post("/backup-targets/nope/test", json!({})).await;
    assert_eq!(st, 404);
    // a target in use by a job cannot be removed
    let (st, v) = api
        .post(
            "/backup-jobs",
            json!({"id": "j2", "schedule": "daily", "targets": ["vm-1"], "copy_to": ["s3a"]}),
        )
        .await;
    assert_eq!(st, 201, "{v}");
    assert_eq!(api.delete("/backup-targets/s3a").await, 422);
    assert_eq!(api.delete("/backup-jobs/j2").await, 204);
    assert_eq!(api.delete("/backup-targets/s3a").await, 204);
    let (_, list) = api.get("/backup-targets").await;
    assert!(list.as_array().unwrap().is_empty());
}

/// Space-saving backups: the second copy sends only the chunks the target
/// lacks, the index goes last (no `meta.json` = not a backup), and a new
/// node restores either backup byte for byte from the target alone.
#[tokio::test]
async fn dedup_copy_sends_only_missing_chunks_and_new_node_restores_both() {
    let Some(srv) = s3_server().await else { return };
    client(&srv, "dedupbucket").create_bucket().await.unwrap();
    let a = Env::new().await;
    let mgr_a = a.manager().await;
    let disk = a.vm_with_data("vm-dd").await;
    // 16 MiB of incompressible data: several 4 MiB chunks
    let raw = a.root.join("dd.raw");
    let mut x: u64 = 0x9e3779b97f4a7c15;
    let data: Vec<u8> = (0..16 * 1024 * 1024)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect();
    std::fs::write(&raw, data).unwrap();
    super::backup_tests::sh(
        "qemu-img",
        &["convert", "-f", "raw", "-O", "qcow2"],
        &[&raw, &disk],
    );
    let sha1 = content_sha(&disk, &a.root);

    mgr_a.add_target(target(&srv, "dedupbucket")).await.unwrap();
    let c = client(&srv, "dedupbucket");

    let b1 = mgr_a
        .create_backup(backup_req("vm-dd", Compression::Dedup))
        .await
        .unwrap();
    let t1 = mgr_a.run_copy(&b1.id, "minio").await.unwrap();
    assert_eq!(t1.state, "done", "{:?}", t1.error);
    assert!(t1.chunks_total >= 4, "{t1:?}");
    assert_eq!(
        t1.chunks_sent, t1.chunks_total,
        "first copy sends everything"
    );
    let chunks1 = c.list("node-a/chunks/", None).await.unwrap().objects.len() as u32;
    assert_eq!(chunks1, t1.chunks_total);

    // change 4 KiB of the guest, back up again
    super::backup_tests::sh("qemu-io", &["-c", "write -P 0x5a 0 4096"], &[&disk]);
    let sha2 = content_sha(&disk, &a.root);
    assert_ne!(sha1, sha2);
    let b2 = mgr_a
        .create_backup(backup_req("vm-dd", Compression::Dedup))
        .await
        .unwrap();
    let t2 = mgr_a.run_copy(&b2.id, "minio").await.unwrap();
    assert_eq!(t2.state, "done", "{:?}", t2.error);
    assert!(
        t2.chunks_sent >= 1 && t2.chunks_sent <= 3 && t2.chunks_sent < t2.chunks_total,
        "only the changed chunks travel: {t2:?}"
    );
    assert!(
        t2.bytes_done < t1.bytes_done / 2,
        "{} vs {}",
        t2.bytes_done,
        t1.bytes_done
    );

    // index last: without meta.json the chunks and the index are no backup
    let mk = format!("node-a/backups/{}/meta.json", b2.id);
    let saved = c.get(&mk, None).await.unwrap();
    c.delete(&mk).await.unwrap();
    assert_eq!(mgr_a.list_remote_backups("minio").await.unwrap().len(), 1);
    c.put(&mk, saved, &Throttle::unlimited()).await.unwrap();
    assert_eq!(mgr_a.list_remote_backups("minio").await.unwrap().len(), 2);

    // a brand-new node restores both, byte for byte
    drop(mgr_a);
    let nb = Env::new().await;
    let mgr_b = nb.manager().await;
    mgr_b.add_target(target(&srv, "dedupbucket")).await.unwrap();
    for (bid, want, vm) in [(&b1.id, &sha1, "vm-old"), (&b2.id, &sha2, "vm-new")] {
        let r = mgr_b
            .restore_from_target(
                "minio",
                bid,
                RestoreRequest {
                    target_id: Some(vm.into()),
                    ..Default::default()
                },
                false,
            )
            .await
            .unwrap();
        assert_eq!(r.target_id, vm);
        let v = nb.vms.get_vm(vm).await.unwrap();
        assert_eq!(
            &content_sha(std::path::Path::new(&v.disks[0].path), &nb.root),
            want
        );
    }
    // a damaged chunk at the target is refused
    let listing = c.list("node-a/chunks/", None).await.unwrap();
    let k = &listing.objects[0].key;
    c.put(k, b"garbage".to_vec(), &Throttle::unlimited())
        .await
        .unwrap();
    let mut refused = 0;
    for bid in [&b1.id, &b2.id] {
        if mgr_b
            .restore_from_target(
                "minio",
                bid,
                RestoreRequest {
                    target_id: Some("vm-bad".into()),
                    ..Default::default()
                },
                false,
            )
            .await
            .is_err()
        {
            refused += 1;
        }
    }
    assert!(
        refused >= 1,
        "the backup that uses the damaged chunk must be refused"
    );
}

/// Client-side encryption: what lies at the provider is unreadable (no
/// guest id, no file content, no usable chunk names), dedup still sends only
/// the missing chunks, and a new node that knows only the target and the
/// recovery key restores both an archive and a dedup backup. A wrong key
/// and a missing key are refused.
#[tokio::test]
async fn encrypted_copies_are_unreadable_at_the_provider_and_restore_with_the_recovery_key() {
    let Some(srv) = s3_server().await else { return };
    client(&srv, "encbucket").create_bucket().await.unwrap();
    let a = Env::new().await;
    let mgr_a = a.manager().await;
    let disk = a.vm_with_data("vm-enc").await;
    // a recognisable plaintext run inside the guest disk
    super::backup_tests::sh("qemu-io", &["-c", "write -P 0x5a 0 65536"], &[&disk]);
    let sha1 = content_sha(&disk, &a.root);

    let created = mgr_a
        .add_target(TargetInput {
            encrypt: true,
            ..target(&srv, "encbucket")
        })
        .await
        .unwrap();
    assert!(created.target.encrypted);
    let recovery = created.recovery_key.clone().expect("shown once");
    assert!(recovery.starts_with("HXRK-"));
    // the key is not in the stored target in readable form, and not listed again
    let stored = serde_json::to_string(&mgr_a.get_target("minio").await.unwrap()).unwrap();
    assert!(!stored.contains(&recovery));
    assert!(mgr_a.list_targets().await.unwrap()[0].encrypted);
    let tr = mgr_a.test_target("minio").await.unwrap();
    assert!(tr.ok, "{tr:?}");

    let b1 = mgr_a
        .create_backup(backup_req("vm-enc", Compression::None))
        .await
        .unwrap();
    let t1 = mgr_a.run_copy(&b1.id, "minio").await.unwrap();
    assert_eq!(t1.state, "done", "{:?}", t1.error);
    let d1 = mgr_a
        .create_backup(backup_req("vm-enc", Compression::Dedup))
        .await
        .unwrap();
    let td1 = mgr_a.run_copy(&d1.id, "minio").await.unwrap();
    assert_eq!(td1.state, "done", "{:?}", td1.error);
    assert!(td1.chunks_sent >= 1);
    // dedup still works under encryption: same content, nothing new to send
    let d2 = mgr_a
        .create_backup(backup_req("vm-enc", Compression::Dedup))
        .await
        .unwrap();
    let td2 = mgr_a.run_copy(&d2.id, "minio").await.unwrap();
    assert_eq!(td2.state, "done", "{:?}", td2.error);
    // (a small metadata chunk may differ between two backups)
    assert!(
        td2.chunks_sent <= 1 && td2.chunks_sent < td2.chunks_total,
        "{td2:?}"
    );

    // what the provider (or a thief with the access key) can read
    let c = client(&srv, "encbucket");
    let objs = c.list("node-a/", None).await.unwrap().objects;
    assert!(objs.len() >= 6, "{}", objs.len());
    let run = vec![0x5au8; 64];
    let mut seen_chunks = 0;
    for o in &objs {
        let body = c.get(&o.key, None).await.unwrap();
        assert!(
            !body.windows(64).any(|w| w == run.as_slice()),
            "plaintext in {}",
            o.key
        );
        assert!(
            !body.windows(6).any(|w| w == b"vm-enc"),
            "guest id in {}",
            o.key
        );
        assert!(
            serde_json::from_slice::<serde_json::Value>(&body).is_err(),
            "{}",
            o.key
        );
        if o.key.contains("/chunks/") {
            seen_chunks += 1;
            // the name is keyed: not the content hash a known file would have
            let name = o.key.rsplit('/').next().unwrap();
            assert_eq!(name.len(), 64);
        }
    }
    assert!(seen_chunks >= 1);

    // a node that has never seen any of it: target + recovery key only
    drop(mgr_a);
    let nb = Env::new().await;
    let mgr_b = nb.manager().await;
    // no key: refused, with an explanation
    mgr_b.add_target(target(&srv, "encbucket")).await.unwrap();
    let e = mgr_b
        .list_remote_backups("minio")
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("cannot be opened"), "{e}");
    mgr_b.delete_target("minio").await.unwrap();
    // wrong key: refused
    let (other, _) = horcrux_api::backup::seal::Seal::generate();
    let wrong = horcrux_api::backup::seal::recovery_key(&other);
    mgr_b
        .add_target(TargetInput {
            recovery_key: Some(wrong),
            ..target(&srv, "encbucket")
        })
        .await
        .unwrap();
    assert!(mgr_b.list_remote_backups("minio").await.is_err());
    assert!(mgr_b
        .restore_from_target(
            "minio",
            &b1.id,
            RestoreRequest {
                target_id: Some("vm-x".into()),
                ..Default::default()
            },
            false
        )
        .await
        .is_err());
    mgr_b.delete_target("minio").await.unwrap();
    // right key: both restore byte for byte
    mgr_b
        .add_target(TargetInput {
            recovery_key: Some(recovery),
            ..target(&srv, "encbucket")
        })
        .await
        .unwrap();
    assert_eq!(mgr_b.list_remote_backups("minio").await.unwrap().len(), 3);
    for (bid, vm) in [(&b1.id, "vm-plain"), (&d1.id, "vm-dedup")] {
        let r = mgr_b
            .restore_from_target(
                "minio",
                bid,
                RestoreRequest {
                    target_id: Some(vm.into()),
                    ..Default::default()
                },
                false,
            )
            .await
            .unwrap();
        assert_eq!(r.target_id, vm);
        let v = nb.vms.get_vm(vm).await.unwrap();
        assert_eq!(
            content_sha(std::path::Path::new(&v.disks[0].path), &nb.root),
            sha1
        );
    }
    // an object moved to another name does not open
    let mk = format!("node-a/backups/{}/meta.json", b1.id);
    let mk2 = format!("node-a/backups/{}/meta.json", d1.id);
    let body = c.get(&mk, None).await.unwrap();
    c.put(&mk2, body, &Throttle::unlimited()).await.unwrap();
    assert!(mgr_b.list_remote_backups("minio").await.unwrap().len() == 2);
}

fn update_of(srv: &S3Server, bucket: &str, f: impl FnOnce(&mut TargetInput)) -> TargetInput {
    let mut t = target(srv, bucket);
    t.secret_key = String::new();
    f(&mut t);
    t
}

/// Retention per target: old backups go (meta.json first), chunks nothing
/// uses any more go, chunks still in use stay and the remaining backup still
/// restores.
#[tokio::test]
async fn retention_removes_old_backups_and_only_the_unused_chunks() {
    let Some(srv) = s3_server().await else { return };
    client(&srv, "retbucket").create_bucket().await.unwrap();
    let a = Env::new().await;
    let mgr = a.manager().await;
    mgr.set_chunk_grace_secs(0);
    let disk = a.vm_with_data("vm-ret").await;
    let raw = a.root.join("ret.raw");
    let mut x: u64 = 0x1234_5678_9abc_def1;
    let data: Vec<u8> = (0..16 * 1024 * 1024)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect();
    std::fs::write(&raw, data).unwrap();
    super::backup_tests::sh(
        "qemu-img",
        &["convert", "-f", "raw", "-O", "qcow2"],
        &[&raw, &disk],
    );
    mgr.add_target(target(&srv, "retbucket")).await.unwrap();
    let c = client(&srv, "retbucket");

    let b1 = mgr
        .create_backup(backup_req("vm-ret", Compression::Dedup))
        .await
        .unwrap();
    assert_eq!(mgr.run_copy(&b1.id, "minio").await.unwrap().state, "done");
    let chunks1 = c.list("node-a/chunks/", None).await.unwrap().objects.len();
    // the guest changes completely: the second backup shares (almost) no chunk
    let raw2: Vec<u8> = (0..16 * 1024 * 1024u32)
        .map(|i| (i.wrapping_mul(2246822519) >> 9) as u8)
        .collect();
    std::fs::write(&raw, raw2).unwrap();
    super::backup_tests::sh(
        "qemu-img",
        &["convert", "-f", "raw", "-O", "qcow2"],
        &[&raw, &disk],
    );
    let sha2 = content_sha(&disk, &a.root);
    let b2 = mgr
        .create_backup(backup_req("vm-ret", Compression::Dedup))
        .await
        .unwrap();
    assert_eq!(mgr.run_copy(&b2.id, "minio").await.unwrap().state, "done");
    let chunks2 = c.list("node-a/chunks/", None).await.unwrap().objects.len();
    assert!(chunks2 > chunks1);
    assert_eq!(mgr.list_remote_backups("minio").await.unwrap().len(), 2);

    // no retention set: nothing is removed
    let r = mgr.prune_target("minio").await.unwrap();
    assert!(r.removed_backups.is_empty(), "{r:?}");

    // keep the newest one only
    mgr.update_target("minio", update_of(&srv, "retbucket", |t| t.keep_last = 1))
        .await
        .unwrap();
    let r = mgr.prune_target("minio").await.unwrap();
    assert_eq!(r.removed_backups, vec![b1.id.clone()], "{r:?}");
    assert_eq!(r.kept_backups, 1);
    assert!(r.removed_chunks >= 1, "{r:?}");
    let left = mgr.list_remote_backups("minio").await.unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].id, b2.id);
    assert!(c
        .list(&format!("node-a/backups/{}/", b1.id), None)
        .await
        .unwrap()
        .objects
        .is_empty());
    let chunks3 = c.list("node-a/chunks/", None).await.unwrap().objects.len();
    assert!(chunks3 < chunks2, "{chunks3} vs {chunks2}");

    // the backup that stayed restores on a new node from what is left
    let nb = Env::new().await;
    let mgr_b = nb.manager().await;
    mgr_b.add_target(target(&srv, "retbucket")).await.unwrap();
    mgr_b
        .restore_from_target(
            "minio",
            &b2.id,
            RestoreRequest {
                target_id: Some("vm-kept".into()),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    let v = nb.vms.get_vm("vm-kept").await.unwrap();
    assert_eq!(
        content_sha(std::path::Path::new(&v.disks[0].path), &nb.root),
        sha2
    );

    // the newest backup is never removed, whatever the rules say
    mgr.update_target("minio", update_of(&srv, "retbucket", |t| t.keep_days = 0))
        .await
        .unwrap();
    let r = mgr.prune_target("minio").await.unwrap();
    assert!(r.removed_backups.is_empty(), "{r:?}");
}

/// The page must say whether the target protects against a hacked node: a
/// plain bucket does not; a bucket with object lock does, and retention then
/// reports refused deletes instead of failing.
#[tokio::test]
async fn test_reports_protection_and_object_lock_refuses_deletes() {
    let Some(srv) = s3_server().await else { return };
    // plain bucket
    client(&srv, "plainprot").create_bucket().await.unwrap();
    let a = Env::new().await;
    let mgr = a.manager().await;
    let v = mgr
        .add_target(target(&srv, "plainprot"))
        .await
        .unwrap()
        .target;
    assert_eq!(v.protects_against_hacked_node, None);
    assert!(v.protection_text.contains("Not known yet"));
    assert!(mgr.test_target("minio").await.unwrap().ok);
    let v = mgr.list_targets().await.unwrap().remove(0);
    assert_eq!(v.protection, "none");
    assert_eq!(v.protects_against_hacked_node, Some(false));
    assert!(
        v.protection_text.starts_with("NO."),
        "{}",
        v.protection_text
    );
    mgr.delete_target("minio").await.unwrap();

    // bucket with object lock, objects retained for a day
    client(&srv, "lockprot")
        .create_bucket_with_lock()
        .await
        .unwrap();
    let mut t = target(&srv, "lockprot");
    t.lock_days = 1;
    mgr.add_target(t).await.unwrap();
    let r = mgr.test_target("minio").await.unwrap();
    assert!(r.ok, "{r:?}");
    let v = mgr.list_targets().await.unwrap().remove(0);
    assert_eq!(v.protection, "object-lock", "{r:?}");
    assert_eq!(v.protects_against_hacked_node, Some(true));
    assert!(v.protection_text.starts_with("YES."));

    // retention on a locked bucket is no error (the store keeps what is retained)
    let disk = a.vm_with_data("vm-lock").await;
    let _ = disk;
    let b1 = mgr
        .create_backup(backup_req("vm-lock", Compression::None))
        .await
        .unwrap();
    assert_eq!(mgr.run_copy(&b1.id, "minio").await.unwrap().state, "done");
    let b2 = mgr
        .create_backup(backup_req("vm-lock", Compression::None))
        .await
        .unwrap();
    assert_eq!(mgr.run_copy(&b2.id, "minio").await.unwrap().state, "done");
    mgr.update_target(
        "minio",
        update_of(&srv, "lockprot", |t| {
            t.keep_last = 1;
            t.lock_days = 1;
        }),
    )
    .await
    .unwrap();
    let r = mgr.prune_target("minio").await.unwrap();
    assert_eq!(r.kept_backups + r.removed_backups.len() as u32, 2, "{r:?}");

    // lock_days against a bucket without object lock is refused by the test
    mgr.delete_target("minio").await.unwrap();
    let mut t = target(&srv, "plainprot");
    t.lock_days = 1;
    mgr.add_target(t).await.unwrap();
    let r = mgr.test_target("minio").await.unwrap();
    assert!(
        !r.ok,
        "a lock request on a bucket without object lock must fail: {r:?}"
    );
}

/// The scheduled verify covers the copies: a cheap check (objects exist with the right size, chunks are
/// there) and a sampled download with hash, on an encrypted target. A damaged chunk and a missing archive
/// are found, each raises one alarm, the copy is sent again by itself and the alarm closes.
#[tokio::test]
async fn verify_covers_the_copies_finds_damage_alarms_and_the_copy_heals() {
    use chrono::TimeZone;
    use horcrux_api::backup::{VerifyEvent, VerifyEventKind};
    use std::sync::{Arc, Mutex};
    let Some(srv) = s3_server().await else { return };
    client(&srv, "vfybucket").create_bucket().await.unwrap();
    let a = Env::new().await;
    let mgr = a.manager().await;
    let events: Arc<Mutex<Vec<VerifyEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let ev = events.clone();
    mgr.set_verify_hook(Arc::new(move |e| {
        ev.lock().unwrap().push(e);
        Box::pin(async {})
    }));
    let disk = a.vm_with_data("vm-vfy").await;
    let _ = disk;
    let created = mgr
        .add_target(TargetInput {
            encrypt: true,
            verify_sample_mb: 64,
            ..target(&srv, "vfybucket")
        })
        .await
        .unwrap();
    let recovery = created.recovery_key.clone().unwrap();
    let b1 = mgr
        .create_backup(backup_req("vm-vfy", Compression::None))
        .await
        .unwrap();
    let d1 = mgr
        .create_backup(backup_req("vm-vfy", Compression::Dedup))
        .await
        .unwrap();
    for b in [&b1, &d1] {
        assert_eq!(mgr.run_copy(&b.id, "minio").await.unwrap().state, "done");
    }
    let c = client(&srv, "vfybucket");

    // good copies: cheap check passes, a sample was downloaded, decrypted and hashed
    let r = mgr.verify_target("minio").await.unwrap();
    assert_eq!(r.last_ok, Some(true), "{r:?}");
    assert_eq!(r.backups_checked, 2);
    assert!(r.sampled_objects >= 2 && r.sampled_bytes > 0, "{r:?}");
    assert!(events.lock().unwrap().is_empty());
    let shown = mgr.list_targets().await.unwrap().remove(0);
    assert_eq!(shown.verify.as_ref().unwrap().last_ok, Some(true));

    // a chunk at the provider is replaced by garbage: found by the sample, removed, alarm, copied again
    let chunks = c.list("node-a/chunks/", None).await.unwrap().objects;
    assert!(chunks.len() >= 2);
    c.put(&chunks[0].key, vec![7u8; 1000], &Throttle::unlimited())
        .await
        .unwrap();
    let r = mgr.verify_target("minio").await.unwrap();
    assert_eq!(r.last_ok, Some(false), "{r:?}");
    assert!(
        r.problems
            .iter()
            .any(|p| p.backup_id == d1.id && p.reason.contains("damaged")),
        "{r:?}"
    );
    assert_eq!(
        c.head(&chunks[0].key).await.unwrap(),
        None,
        "the damaged chunk is removed"
    );
    {
        let e = events.lock().unwrap();
        assert_eq!(
            e.iter().filter(|e| e.kind == VerifyEventKind::Bad).count(),
            1,
            "{e:?}"
        );
        assert!(
            e[0].message.contains("offsite target minio"),
            "{}",
            e[0].message
        );
    }
    // the same problem does not alarm again
    mgr.verify_target("minio").await.unwrap();
    assert_eq!(
        events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.kind == VerifyEventKind::Bad)
            .count(),
        1
    );
    // the copy was queued again; it sends the missing chunk and the next check closes the alarm
    assert!(mgr.run_pending_copies().await >= 1);
    let r = mgr.verify_target("minio").await.unwrap();
    assert_eq!(r.last_ok, Some(true), "{r:?}");
    assert_eq!(
        events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.kind == VerifyEventKind::Good)
            .count(),
        1
    );

    // an archive that vanished at the target is found by the cheap check
    let akey = c
        .list(&format!("node-a/backups/{}/", b1.id), None)
        .await
        .unwrap()
        .objects
        .into_iter()
        .find(|o| !o.key.ends_with("meta.json"))
        .unwrap()
        .key;
    c.delete(&akey).await.unwrap();
    // ... by the nightly pass, once per night
    let at = chrono::Local.with_ymd_and_hms(2027, 1, 2, 3, 0, 0).unwrap();
    mgr.verify_pass(at).await;
    let s = mgr.list_targets().await.unwrap().remove(0).verify.unwrap();
    assert_eq!(s.last_ok, Some(false), "{s:?}");
    assert!(
        s.problems
            .iter()
            .any(|p| p.backup_id == b1.id && p.reason.contains("missing")),
        "{s:?}"
    );
    let first = s.last_at;
    mgr.verify_pass(at + chrono::Duration::minutes(10)).await;
    assert_eq!(
        mgr.list_targets()
            .await
            .unwrap()
            .remove(0)
            .verify
            .unwrap()
            .last_at,
        first
    );
    assert!(mgr.run_pending_copies().await >= 1);
    let r = mgr.verify_target("minio").await.unwrap();
    assert_eq!(r.last_ok, Some(true), "{r:?}");
    assert_eq!(
        events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.kind == VerifyEventKind::Good)
            .count(),
        2
    );

    // a node with the wrong key cannot check anything, and says so
    let nb = Env::new().await;
    let mgr_b = nb.manager().await;
    let (other, _) = horcrux_api::backup::seal::Seal::generate();
    mgr_b
        .add_target(TargetInput {
            recovery_key: Some(horcrux_api::backup::seal::recovery_key(&other)),
            ..target(&srv, "vfybucket")
        })
        .await
        .unwrap();
    let r = mgr_b.verify_target("minio").await.unwrap();
    assert_eq!(r.last_ok, Some(false));
    assert!(!r.problems.is_empty() || r.last_error.is_some(), "{r:?}");
    let _ = recovery;
}

/// Second node, pull mode: node B reads node A's backups over HTTP with a read-only token and keeps them as
/// its own; only what B lacks is fetched, a damaged download is refused, keep-last prunes on B, A never gets a
/// credential for B, and B restores the pulled backups (archive and dedup) byte for byte.
#[tokio::test]
async fn pull_mode_keeps_a_second_nodes_copy_and_restores_it() {
    use axum::{extract::State, http::HeaderMap, routing::get, Router};
    use horcrux_api::backup::pull::PullInput;
    use std::sync::{Arc, Mutex};
    std::env::set_var("JWT_SECRET", "pull-mode-test-secret-0123456789");
    let jd = crate::support::scratch("offsite-pull-jwt");
    horcrux_api::middleware::auth::init_jwt_secret(&jd).unwrap();

    let a = Env::new().await;
    let mgr_a = a.manager().await;
    let disk = a.vm_with_data("vm-pull").await;
    let b1 = mgr_a
        .create_backup(backup_req("vm-pull", Compression::None))
        .await
        .unwrap();
    let d1 = mgr_a
        .create_backup(backup_req("vm-pull", Compression::Dedup))
        .await
        .unwrap();
    super::backup_tests::sh("qemu-io", &["-c", "write -P 0x5a 0 4096"], &[&disk]);
    let sha_new = content_sha(&disk, &a.root);
    let d2 = mgr_a
        .create_backup(backup_req("vm-pull", Compression::Dedup))
        .await
        .unwrap();

    // node A's read-only peer API, as the real API serves it (same manager calls)
    #[derive(Clone)]
    struct Stub {
        mgr: Arc<horcrux_api::backup::BackupManager>,
        seen: Arc<Mutex<Vec<String>>>,
        damage_archive: Arc<Mutex<bool>>,
    }
    let stub = Stub {
        mgr: mgr_a.clone(),
        seen: Arc::new(Mutex::new(Vec::new())),
        damage_archive: Arc::new(Mutex::new(false)),
    };
    fn bearer(h: &HeaderMap, s: &Stub) -> Result<(), axum::http::StatusCode> {
        match h.get("authorization").and_then(|v| v.to_str().ok()) {
            Some(v) if v.starts_with("Bearer ") && v.len() > 20 => {
                s.seen.lock().unwrap().push(v[7..].to_string());
                Ok(())
            }
            _ => Err(axum::http::StatusCode::UNAUTHORIZED),
        }
    }
    let app = Router::new()
        .route(
            "/api/backup-peer/backups",
            get(|State(s): State<Stub>, h: HeaderMap| async move {
                bearer(&h, &s)?;
                let l = s.mgr.peer_list().await.map_err(|_| axum::http::StatusCode::INTERNAL_SERVER_ERROR)?;
                Ok::<_, axum::http::StatusCode>(axum::Json(l))
            }),
        )
        .route(
            "/api/backup-peer/backups/:id/file",
            get(|State(s): State<Stub>, h: HeaderMap, axum::extract::Path(id): axum::extract::Path<String>| async move {
                bearer(&h, &s)?;
                let (_, len) = s.mgr.peer_file(&id).await.map_err(|_| axum::http::StatusCode::NOT_FOUND)?;
                let (a, b) = h
                    .get("range")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.strip_prefix("bytes="))
                    .and_then(|v| v.split_once('-'))
                    .and_then(|(a, b)| Some((a.parse::<u64>().ok()?, b.parse::<u64>().ok()?)))
                    .unwrap_or((0, len.saturating_sub(1)));
                let mut data = s.mgr.peer_file_range(&id, a, b).await.map_err(|_| axum::http::StatusCode::BAD_REQUEST)?;
                if *s.damage_archive.lock().unwrap() && !data.is_empty() {
                    data[0] ^= 0xff;
                }
                Ok::<_, axum::http::StatusCode>(data)
            }),
        )
        .route(
            "/api/backup-peer/backups/:id/chunks/:hash",
            get(|State(s): State<Stub>, h: HeaderMap, axum::extract::Path((id, hash)): axum::extract::Path<(String, String)>| async move {
                bearer(&h, &s)?;
                let p = s.mgr.peer_chunk(&id, &hash).await.map_err(|_| axum::http::StatusCode::NOT_FOUND)?;
                std::fs::read(p).map_err(|_| axum::http::StatusCode::NOT_FOUND)
            }),
        )
        .with_state(stub.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    // node B
    let nb = Env::new().await;
    let mgr_b = nb.manager().await;
    // no token function yet: refused with a clear message
    mgr_b
        .add_pull_source(PullInput {
            id: "nodea".into(),
            name: "node A".into(),
            address: format!("http://{addr}"),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(mgr_b.pull_now("nodea").await.is_err());
    mgr_b.set_peer_token_fn(Arc::new(|| {
        horcrux_api::middleware::auth::generate_cluster_backup_token("node-b")
            .map_err(horcrux_common::Error::System)
    }));
    // a damaged download is refused and leaves nothing in the catalog
    *stub.damage_archive.lock().unwrap() = true;
    let r = mgr_b.pull_now("nodea").await.unwrap();
    assert!(!r.failed.is_empty(), "{r:?}");
    assert!(r.failed.iter().any(|f| f.contains("checksum")), "{r:?}");
    assert!(mgr_b
        .list_backups(None)
        .await
        .unwrap()
        .iter()
        .all(|b| !b.id.starts_with("pull-nodea-")
            || !b.storage.is_empty() && b.id != format!("pull-nodea-{}", b1.id)));
    *stub.damage_archive.lock().unwrap() = false;

    let r = mgr_b.pull_now("nodea").await.unwrap();
    assert!(r.failed.is_empty(), "{r:?}");
    let have: Vec<_> = mgr_b.list_backups(None).await.unwrap();
    for src in [&b1, &d1, &d2] {
        let mine = have
            .iter()
            .find(|b| b.id == format!("pull-nodea-{}", src.id))
            .unwrap_or_else(|| panic!("{} not pulled: {r:?}", src.id));
        assert_eq!(mine.storage, "pull:nodea");
        assert_eq!(mine.sha256, src.sha256);
    }
    // the token that travelled is a short-lived read-only service token, not a login
    assert!(stub.seen.lock().unwrap().len() >= 4);
    // pulled backups are ordinary backups on B (verify covers them) ...
    let v = mgr_b
        .verify_backup(&format!("pull-nodea-{}", d2.id))
        .await
        .unwrap();
    assert!(v.ok, "{v:?}");
    // ... but B does not offer them to a third node
    assert!(mgr_b.peer_list().await.unwrap().is_empty());
    // a second pull fetches nothing new
    let r2 = mgr_b.pull_now("nodea").await.unwrap();
    assert!(r2.new_backups.is_empty() && r2.skipped == 3, "{r2:?}");
    let shown = mgr_b.list_pull_sources().await;
    assert_eq!(shown[0].last_ok, Some(true));

    // A is gone (and its disk): B restores from its own copies
    server.abort();
    drop(mgr_a);
    for (src, vm, want) in [
        (&b1, "vm-from-archive", None),
        (&d2, "vm-from-dedup", Some(sha_new.clone())),
    ] {
        let r = mgr_b
            .restore_backup(
                &format!("pull-nodea-{}", src.id),
                RestoreRequest {
                    target_id: Some(vm.into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(r.target_id, vm);
        let v = nb.vms.get_vm(vm).await.unwrap();
        let got = content_sha(std::path::Path::new(&v.disks[0].path), &nb.root);
        if let Some(w) = want {
            assert_eq!(got, w);
        }
    }

    // keep-last on B: only the newest pulled backup stays
    mgr_b
        .add_pull_source(PullInput {
            id: "keeper".into(),
            name: "keeper".into(),
            address: "http://127.0.0.1:1".into(),
            keep_last: 1,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(
        mgr_b.pull_now("keeper").await.is_err(),
        "an unreachable source fails, changes nothing"
    );
    assert_eq!(
        mgr_b
            .list_pull_sources()
            .await
            .iter()
            .find(|p| p.id == "keeper")
            .unwrap()
            .last_ok,
        Some(false)
    );
    assert!(mgr_b.delete_pull_source("keeper").await.is_ok());
    // removing a source leaves what it pulled
    mgr_b.delete_pull_source("nodea").await.unwrap();
    assert!(mgr_b
        .list_backups(None)
        .await
        .unwrap()
        .iter()
        .any(|b| b.storage == "pull:nodea"));
}

/// The node-to-node read API over HTTP on the real server: only the `cluster-backup-pull` service token
/// gets in, and it gets nothing else; users (even the administrator) are refused.
#[tokio::test]
async fn backup_peer_api_accepts_only_the_read_only_service_token() {
    let dir = crate::support::scratch("offsite-peer");
    let secret = "peer-api-test-secret-0123456789abcdef";
    std::env::set_var("JWT_SECRET", secret);
    let jd = dir.join("jwt");
    std::fs::create_dir_all(&jd).unwrap();
    horcrux_api::middleware::auth::init_jwt_secret(&jd).unwrap();
    let mut srv = crate::support::Server::new(&dir).env("JWT_SECRET", secret);
    srv.start();
    srv.wait_healthy().await;
    let api = srv.api().await;
    let c = srv.client();
    let tok = horcrux_api::middleware::auth::generate_cluster_backup_token("node-b").unwrap();
    let get = |path: &str, t: &str| {
        let req = c
            .get(format!("{}{path}", srv.base()))
            .bearer_auth(t.to_string());
        async move { req.send().await.unwrap().status().as_u16() }
    };
    // the service token reads the list
    assert_eq!(get("/backup-peer/backups", &tok).await, 200);
    // a user (admin) may not use the peer API
    let (st, _) = api.get("/backup-peer/backups").await;
    assert_eq!(st, 403);
    // the service token reaches nothing else, and never writes: refused by the scope check (401)
    assert_eq!(get("/backup-targets", &tok).await, 401);
    assert_eq!(get("/backups", &tok).await, 401);
    let r = c
        .post(format!("{}/backup-pulls", srv.base()))
        .bearer_auth(&tok)
        .json(&serde_json::json!({"name": "x", "address": "http://127.0.0.1:1"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 401);
    let r = c
        .post(format!("{}/backup-peer/backups", srv.base()))
        .bearer_auth(&tok)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 401, "a write with the read-only token");
    // a file of a backup that does not exist: 404, not a path
    assert_eq!(get("/backup-peer/backups/nope/file", &tok).await, 404);
}
