//! A container engine that says "no such image / network / volume" is a 404 for the caller, never a 500, and a node
//! without any engine answers 424 ("install it"), never a 500. Both ways run against the real `horcrux-api` binary,
//! so the answer does not depend on whether the machine running the test has a Docker:
//!
//! * a stand-in Docker socket (`DOCKER_HOST=unix://...`) answers every request with Docker's own 404 JSON;
//! * no socket and no `docker` on `PATH`.

use crate::support::*;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::os::unix::net::UnixListener;
use std::path::Path;

/// Docker's way of saying "not there": status 404 and `{"message": "..."}`.
fn spawn_not_found_docker(sock: &Path) {
    let _ = std::fs::remove_file(sock);
    let l = UnixListener::bind(sock).unwrap();
    std::thread::spawn(move || {
        for conn in l.incoming().flatten() {
            std::thread::spawn(move || {
                let mut conn = conn;
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    match conn.read(&mut chunk) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                }
                let text = String::from_utf8_lossy(&buf).to_string();
                let path = text
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("")
                    .to_string();
                let msg = if path.contains("/images/create") {
                    "pull access denied for rbac-probe, repository does not exist or may require 'docker login'"
                } else if path.contains("/networks/") {
                    "network rbac-probe not found"
                } else if path.contains("/volumes/") {
                    "get rbac-probe: no such volume"
                } else {
                    "No such image: rbac-probe"
                };
                let body = json!({ "message": msg }).to_string();
                let _ = write!(
                    conn,
                    "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
}

/// The routes whose engine answer used to come back as a 500.
fn probes() -> Vec<(reqwest::Method, &'static str, Option<Value>)> {
    use reqwest::Method as M;
    vec![
        (M::GET, "/images/rbac-probe?runtime=docker", None),
        (M::DELETE, "/images/rbac-probe?runtime=docker", None),
        (
            M::POST,
            "/images/rbac-probe/tag",
            Some(json!({"repo": "rbac-probe", "tag": "x", "runtime": "docker"})),
        ),
        (
            M::POST,
            "/images/pull",
            Some(json!({"name": "rbac-probe", "tag": "latest", "runtime": "docker"})),
        ),
        (
            M::GET,
            "/container-networks/rbac-probe?runtime=docker",
            None,
        ),
        (
            M::POST,
            "/container-networks/rbac-probe/connect",
            Some(json!({"container_id": "rbac-probe", "runtime": "docker"})),
        ),
        (
            M::POST,
            "/container-networks/rbac-probe/disconnect",
            Some(json!({"container_id": "rbac-probe", "runtime": "docker"})),
        ),
        (M::GET, "/volumes/rbac-probe?runtime=docker", None),
    ]
}

#[tokio::test]
async fn a_docker_that_says_not_found_is_a_404_not_a_500() {
    let dir = scratch("engine-404");
    let sock = dir.join("docker.sock");
    spawn_not_found_docker(&sock);
    let mut s = Server::new(&dir).env("DOCKER_HOST", &format!("unix://{}", sock.display()));
    s.start();
    s.wait_healthy().await;
    let a = s.api().await;
    for (m, p, b) in probes() {
        let (st, v) = a.call(m.clone(), p, b).await;
        assert_eq!(st, 404, "{m} {p}: {st} {v}");
        let text = v.to_string();
        assert!(!text.contains("internal server error"), "{m} {p}: {text}");
    }
}

#[tokio::test]
async fn a_node_without_a_container_engine_answers_424_not_500() {
    let dir = scratch("engine-none");
    let empty_path = dir.join("empty-path");
    std::fs::create_dir_all(&empty_path).unwrap();
    let mut s = Server::new(&dir)
        .env(
            "DOCKER_HOST",
            &format!("unix://{}", dir.join("no.sock").display()),
        )
        .env("PATH", &empty_path.to_string_lossy());
    s.start();
    s.wait_healthy().await;
    let a = s.api().await;
    for (m, p, b) in probes() {
        let (st, v) = a.call(m.clone(), p, b).await;
        assert!(st == 424 || st == 404, "{m} {p}: {st} {v}");
    }
}
