//! System containers with a desktop (C6): the Horcrux desktop agent runs
//! inside an Incus or LXD container in listen mode
//! (`/run/horcrux-console/agent.sock`) and the node reaches it through a
//! `proxy` device it adds to the running container on demand:
//! `listen=unix:<socket_dir>/<container>.sock` (on the node, 0600 root),
//! `connect=unix:<agent_socket>` (in the container), `bind=host`.
//!
//! The device is added when a viewer (or an availability check) needs it
//! and removed when the last one is done (`containers.keep_device` keeps
//! it): the container's own configuration never carries a node path that
//! would make it fail to start where the node's runtime directory does not
//! exist yet. Sessions of a container are the broker's `ct/<id>` and are
//! agent-only (no QEMU: picture, input, clipboard and files all come from
//! the agent, and the session ends when it goes away).
//!
//! The agent serves one node connection at a time, so a container's
//! desktop has one viewer at a time: the same user opening it again takes
//! the session over; another user is told who has it.
use super::guest;
use crate::console::lxd::{self, Backend, Client};
use horcrux_common::console::{ConsoleSettings, ContainerConsoleSettings};
use horcrux_guest_proto::{Hello, HostHello};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;
use tokio::sync::Mutex;

pub use super::{container_key, container_of};

/// Incus/LXD instance names: letters, digits and '-', not starting with a
/// digit or '-' (the daemons' own rule); anything else never becomes a path.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        && !name.starts_with(['-', '0', '1', '2', '3', '4', '5', '6', '7', '8', '9'])
        && !name.ends_with('-')
}

/// The node end of a container's proxy device.
pub fn node_socket(s: &ContainerConsoleSettings, backend: Backend, name: &str) -> PathBuf {
    let rt = match backend {
        Backend::Incus => "incus",
        Backend::Lxd => "lxd",
    };
    PathBuf::from(&s.socket_dir).join(format!("{rt}-{name}.sock"))
}

/// Holders of each container's proxy device (sessions and checks): the
/// device goes when the last one is done. One lock for adding and removing
/// devices, so a removal never races a new holder.
fn holders() -> &'static Mutex<HashMap<String, usize>> {
    static H: OnceLock<Mutex<HashMap<String, usize>>> = OnceLock::new();
    H.get_or_init(Default::default)
}

fn holder_key(backend: Backend, name: &str) -> String {
    format!("{}/{name}", backend.label())
}

/// A claim on a container's proxy device; [`release`] it when done.
#[derive(Debug)]
pub struct Attached {
    pub backend: Backend,
    pub name: String,
    pub socket: PathBuf,
}

/// Make sure the running container has the proxy device to its agent and
/// claim it. Errors are for the user ("why not").
pub async fn attach(
    settings: &ConsoleSettings,
    backend: Backend,
    name: &str,
) -> Result<Attached, String> {
    let s = &settings.containers;
    if !valid_name(name) {
        return Err(format!(
            "{name:?} is not an {} container name",
            backend.label()
        ));
    }
    let client = Client::new(backend);
    if !client.available() {
        return Err(format!(
            "The {} daemon is not running on this node",
            backend.label()
        ));
    }
    let socket = node_socket(s, backend, name);
    let want = lxd::console_proxy_device(&socket, &s.agent_socket);
    let mut h = holders().lock().await;
    let (state, devices) = client
        .instance_devices(name)
        .await
        .map_err(|e| e.to_string())?;
    if state.is_vm() {
        return Err(format!(
            "{name} is an {} VM: open its VM console",
            backend.label()
        ));
    }
    if !state.is_running() {
        return Err(format!(
            "The container is {}: start it to view its desktop",
            state.status.to_lowercase()
        ));
    }
    let have = devices.get(&s.device_name);
    let same = have
        .map(|d| d["listen"] == want["listen"] && d["connect"] == want["connect"])
        .unwrap_or(false);
    if !same || !socket.exists() {
        if let Some(dir) = socket.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
        if have.is_some() {
            // stale (another socket path, or its socket is gone): replace
            let _ = client.remove_device(name, &s.device_name).await;
        }
        client
            .add_device(name, &s.device_name, want)
            .await
            .map_err(|e| format!("adding the console proxy device: {e}"))?;
        // the daemon's proxy creates the listening socket
        for _ in 0..50 {
            if socket.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        if !socket.exists() {
            return Err(format!(
                "the {} proxy device did not create {}",
                backend.label(),
                socket.display()
            ));
        }
    }
    *h.entry(holder_key(backend, name)).or_insert(0) += 1;
    Ok(Attached {
        backend,
        name: name.to_string(),
        socket,
    })
}

/// Give up a claim. When it was the last, the device is removed after
/// `device_linger_secs` unless someone claimed it again meanwhile (or
/// `keep_device`).
pub async fn release(settings: &ConsoleSettings, a: Attached) {
    let k = holder_key(a.backend, &a.name);
    {
        let mut h = holders().lock().await;
        if let Some(n) = h.get_mut(&k) {
            *n = n.saturating_sub(1);
            if *n > 0 {
                return;
            }
        }
    }
    if settings.containers.keep_device {
        return;
    }
    let linger = Duration::from_secs(settings.containers.device_linger_secs as u64);
    let device = settings.containers.device_name.clone();
    let task = async move {
        tokio::time::sleep(linger).await;
        let mut h = holders().lock().await;
        if h.get(&k).copied().unwrap_or(0) > 0 {
            return;
        }
        h.remove(&k);
        match Client::new(a.backend).remove_device(&a.name, &device).await {
            Ok(_) => {}
            // a container that stopped or went away has nothing to remove
            Err(e) => tracing::debug!("console proxy device of {}: {e}", a.name),
        }
    };
    if linger.is_zero() {
        task.await
    } else {
        tokio::spawn(task);
    }
}

/// Remove console proxy devices left in containers' configuration by an
/// earlier run of the node (it stopped while a session ran). Run at start.
pub async fn sweep(settings: &ConsoleSettings) {
    if settings.containers.keep_device {
        return;
    }
    for backend in [Backend::Incus, Backend::Lxd] {
        let client = Client::quick(backend);
        if !client.available() {
            continue;
        }
        let names = match client
            .containers_with_device(&settings.containers.device_name)
            .await
        {
            Ok(n) => n,
            Err(e) => {
                tracing::debug!("console proxy sweep ({}): {e}", backend.label());
                continue;
            }
        };
        for n in names {
            let _h = holders().lock().await;
            match client
                .remove_device(&n, &settings.containers.device_name)
                .await
            {
                Ok(_) => tracing::info!(
                    "removed the leftover Horcrux Console proxy device of {} container {n}",
                    backend.label()
                ),
                Err(e) => tracing::warn!("console proxy device of {n}: {e}"),
            }
        }
    }
}

/// Ask the agent behind `socket` who it is (one short connection).
pub async fn probe_agent(
    socket: &std::path::Path,
    wait: Duration,
) -> Result<Option<Hello>, String> {
    Ok(guest::connect(socket, wait, HostHello::default())
        .await?
        .map(|l| l.hello))
}

/// Why the agent's answer is not enough to show a picture (None = fine).
pub fn capture_problem(h: &Hello) -> Option<String> {
    if h.caps.capture.is_empty() {
        return Some(
            "The Horcrux desktop agent in the container finds no X display (start the \
             desktop: Xvfb or Xorg with the dummy driver, or set x_display in \
             /etc/horcrux/guest-tools.conf)"
                .into(),
        );
    }
    if !h.caps.codecs.iter().any(|c| c == "h264") {
        return Some(
            "The Horcrux desktop agent in the container has no H.264 encoder (install \
             FFmpeg with libx264 in the container)"
                .into(),
        );
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use horcrux_guest_proto::Caps;

    #[test]
    fn keys_and_names() {
        assert_eq!(container_key("desk1"), "ct/desk1");
        assert_eq!(container_of("ct/desk1"), Some("desk1"));
        assert_eq!(container_of("vm-100"), None);
        assert_eq!(container_of("ct/"), None);
        assert!(valid_name("desk-1"));
        assert!(!valid_name("1desk"));
        assert!(!valid_name("-desk"));
        assert!(!valid_name("desk-"));
        assert!(!valid_name("../etc"));
        assert!(!valid_name("a/b"));
        assert!(!valid_name(""));
        assert!(!valid_name(&"a".repeat(64)));
        let s = ContainerConsoleSettings::default();
        assert_eq!(
            node_socket(&s, Backend::Incus, "desk1"),
            PathBuf::from("/run/horcrux/hxct/incus-desk1.sock")
        );
        assert_eq!(
            node_socket(&s, Backend::Lxd, "desk1"),
            PathBuf::from("/run/horcrux/hxct/lxd-desk1.sock")
        );
    }

    #[test]
    fn capture_problems_are_explained() {
        let mut h = Hello::default();
        assert!(capture_problem(&h).unwrap().contains("no X display"));
        h.caps = Caps {
            capture: vec!["x11grab".into()],
            ..Default::default()
        };
        assert!(capture_problem(&h).unwrap().contains("H.264"));
        h.caps.codecs = vec!["h264".into()];
        assert_eq!(capture_problem(&h), None);
    }

    #[tokio::test]
    async fn probe_reads_the_agents_hello() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("a.sock");
        let l = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        let t = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let hello = Hello {
                os: "linux".into(),
                caps: Caps {
                    capture: vec!["x11grab".into()],
                    ..Default::default()
                },
                ..Default::default()
            };
            horcrux_guest_proto::write_msg(&mut s, &horcrux_guest_proto::Msg::Hello(hello))
                .unwrap();
            let _ = horcrux_guest_proto::read_msg(&mut s);
            // a closed connection right away = nobody listening inside
            let (s2, _) = l.accept().unwrap();
            drop(s2);
        });
        let h = probe_agent(&sock, Duration::from_secs(2))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(h.os, "linux");
        let none = probe_agent(&sock, Duration::from_secs(2)).await.unwrap();
        assert!(none.is_none());
        t.join().unwrap();
        let gone = probe_agent(&dir.path().join("nope.sock"), Duration::from_millis(100)).await;
        assert!(gone.is_err());
    }
}
