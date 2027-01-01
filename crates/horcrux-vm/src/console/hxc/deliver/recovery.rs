use super::*;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;

async fn exercise(case: &'static str, silent: usize, lost: bool, code: i64) {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("agent.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        let mut calls = 0;
        let mut starts = 0;
        let mut first = None;
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            calls += 1;
            if calls <= silent {
                continue;
            }
            let (r, mut w) = stream.into_split();
            let mut r = BufReader::new(r);
            let mut buf = Vec::new();
            r.read_until(b'\n', &mut buf).await.unwrap();
            let sync: Value = serde_json::from_slice(&buf[1..]).unwrap();
            w.write_all(&[255]).await.unwrap();
            w.write_all(format!("{}\n", json!({"return":sync["arguments"]["id"]})).as_bytes())
                .await
                .unwrap();
            let mut line = String::new();
            r.read_line(&mut line).await.unwrap();
            let req: Value = serde_json::from_str(&line).unwrap();
            let response = match req["execute"].as_str().unwrap() {
                "guest-get-osinfo" => json!({"id":"debian"}),
                "guest-exec" => {
                    let script = req["arguments"]["arg"][1].as_str().unwrap().to_owned();
                    if let Some(previous) = &first {
                        assert_eq!(previous, &script);
                        assert!(script.contains("flock"));
                    } else {
                        first = Some(script);
                        starts += 1;
                        if lost {
                            continue;
                        }
                    }
                    json!({"pid":42})
                }
                "guest-exec-status" => json!({"exited":true,"exitcode":code}),
                _ => panic!(),
            };
            w.write_all(format!("{}\n", json!({"return":response})).as_bytes())
                .await
                .unwrap();
            if req["execute"] == "guest-exec-status" {
                return starts;
            }
        }
    });
    let path = socket.clone();
    let worker = tokio::spawn(async move { install_recorded(case, &path, "test", 5).await });
    tokio::time::timeout(Duration::from_secs(25), async {
        if matches!(case, "restart" | "stop") {
            while !last_install(case).is_some_and(|s| s.state == "waiting") {
                assert!(!worker.is_finished());
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            if case == "restart" {
                worker.abort();
                let _ = worker.await;
                STATES.lock().unwrap().as_mut().unwrap().remove(case);
                WAKE.lock().unwrap().remove(case);
            } else {
                let off = dir.path().join("off");
                std::fs::rename(&socket, &off).unwrap();
                assert!(worker.await.unwrap().is_err());
                assert_eq!(last_install(case).unwrap().state, "stopped");
                std::fs::rename(off, &socket).unwrap();
            }
            resume(case, socket.clone(), 5);
            while !last_install(case).is_some_and(|s| s.state == "installed") {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        } else {
            assert_eq!(worker.await.unwrap().unwrap().ok, code == 0);
        }
    })
    .await
    .unwrap();
    assert_eq!(server.await.unwrap(), 1);
    let state = last_install(case).unwrap();
    if code != 0 {
        assert!(state.error.unwrap().contains("Try now"));
    } else {
        assert_eq!(state.state, "installed");
    }
}

#[tokio::test]
async fn silent_agent() {
    exercise("silent", 3, false, 0).await;
}
#[tokio::test]
async fn lost_launch() {
    exercise("lost", 0, true, 0).await;
}
#[tokio::test]
async fn refusal() {
    exercise("refusal", 0, false, 17).await;
}

#[tokio::test]
async fn api_restart_after_lost_reply() {
    exercise("restart", 0, true, 0).await;
}
#[tokio::test]
async fn guest_stops_and_boots() {
    exercise("stop", 0, true, 0).await;
}

#[test]
fn overlapping_and_finished_launches_run_one_installer() {
    let dir = tempfile::tempdir().unwrap();
    let (_, args) = guarded_command("debian", "42");
    let script = args[1]
        .replace("/var/lib/horcrux-install", dir.path().to_str().unwrap())
        .replace(
            LINUX_INSTALL,
            "echo start >> \"$d/count\"; sleep 0.2; exit 17",
        );
    let launch = || {
        std::process::Command::new("/bin/sh")
            .args(["-c", &script])
            .spawn()
            .unwrap()
    };
    let mut first = launch();
    let mut second = launch();
    for process in [&mut first, &mut second, &mut launch()] {
        assert_eq!(process.wait().unwrap().code(), Some(17));
    }
    assert_eq!(launch().wait().unwrap().code(), Some(17));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("count")).unwrap(),
        "start\n"
    );
}
