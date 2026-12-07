//! Root-only local access to the running manager. The socket serves only
//! the Incus discovery/adoption routes, the guest-power and VM start/stop
//! routes and the backup routes (recovery never depends on a login).
use super::{routes, AdoptRequest};
use crate::AppState;
use hyper::server::conn::http1;
use hyper_util::{rt::TokioIo, service::TowerToHyperService};
use nix::unistd::Uid;
use reqwest::{Method, RequestBuilder};
use serde_json::Value;
use std::io::{self, ErrorKind};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::{UnixListener, UnixStream};
use tokio::task::{JoinHandle, JoinSet};

pub const SOCKET: &str = "/run/horcrux-incus-admin.sock";

pub struct Listener(JoinHandle<()>);

impl Drop for Listener {
    fn drop(&mut self) {
        self.0.abort();
        let _ = std::fs::remove_file(SOCKET);
    }
}

async fn bind() -> io::Result<UnixListener> {
    match UnixListener::bind(SOCKET) {
        Err(e) if e.kind() == ErrorKind::AddrInUse => {
            if std::fs::symlink_metadata(SOCKET)?.file_type().is_socket()
                && UnixStream::connect(SOCKET)
                    .await
                    .is_err_and(|e| e.kind() == ErrorKind::ConnectionRefused)
            {
                std::fs::remove_file(SOCKET)?;
                UnixListener::bind(SOCKET)
            } else {
                Err(e)
            }
        }
        result => result,
    }
}

pub async fn start(state: &Arc<AppState>) -> Option<Listener> {
    if !Uid::effective().is_root() {
        return None;
    }
    let listener = match bind().await {
        Ok(listener) => listener,
        Err(e) => {
            tracing::warn!("Incus admin socket unavailable: {e}");
            return None;
        }
    };
    if let Err(e) = std::fs::set_permissions(SOCKET, std::fs::Permissions::from_mode(0o600)) {
        let _ = std::fs::remove_file(SOCKET);
        tracing::warn!("Cannot set Incus admin socket permissions: {e}");
        return None;
    }
    // Recovery never needs a login: root on the host may run the guest-power
    // commands (status, discard, save, resume, policy) and start/stop/list
    // VMs and manage backups and backup jobs through this socket (peer uid 0 only, mode 0600), the same way
    // `horcrux-api incus ...` works.
    let app = routes()
        .merge(crate::api::guest_state::routes())
        .merge(crate::app::admin_vm_routes())
        .merge(crate::api::backup::local_routes())
        .with_state(state.clone());
    Some(Listener(tokio::spawn(async move {
        let mut connections = JoinSet::new();
        loop {
            tokio::select! {
                accepted = listener.accept() => {
                    let Ok((stream, _)) = accepted else {
                        break;
                    };
                    if !stream.peer_cred().is_ok_and(|peer| peer.uid() == 0) {
                        continue;
                    }
                    let service = TowerToHyperService::new(app.clone());
                    connections.spawn(async move {
                        let _ = http1::Builder::new()
                            .serve_connection(TokioIo::new(stream), service)
                            .await;
                    });
                }
                _ = connections.join_next(), if !connections.is_empty() => {}
            }
        }
    })))
}

fn request(method: Method, path: &str) -> anyhow::Result<RequestBuilder> {
    anyhow::ensure!(Uid::effective().is_root(), "this command requires root");
    let client = reqwest::Client::builder()
        .unix_socket(SOCKET)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(60))
        .build()?;
    Ok(client.request(method, format!("http://localhost{path}")))
}

async fn send(req: RequestBuilder) -> anyhow::Result<Value> {
    let res = req.send().await?;
    let status = res.status();
    let body: Value = res.json().await?;
    anyhow::ensure!(
        status.is_success(),
        "manager returned {status}: {}",
        body["message"].as_str().unwrap_or("request failed")
    );
    Ok(body)
}

pub(super) async fn list() -> anyhow::Result<()> {
    let body = send(request(Method::GET, "/api/vms/incus")?).await?;
    for instance in serde_json::from_value::<Vec<super::DiscoveredInstance>>(body)? {
        println!(
            "{}\t{}\t{}\t{}\tmanaged={}\tid={}",
            instance.runtime,
            instance.name,
            instance.kind,
            instance.status,
            instance.managed,
            instance.id.as_deref().unwrap_or("-")
        );
    }
    Ok(())
}

pub(super) async fn adopt(name: &str, runtime: Option<&str>) -> anyhow::Result<()> {
    let req = request(Method::POST, "/api/vms/incus/adopt")?.json(&AdoptRequest {
        name: name.into(),
        runtime: runtime.map(str::to_owned),
    });
    let vm: horcrux_common::VmConfig = serde_json::from_value(send(req).await?)?;
    println!("Adopted {} as {}", vm.name, vm.id);
    Ok(())
}

pub(super) async fn guest_power() -> anyhow::Result<()> {
    let body = send(request(Method::GET, "/api/nodes/guest-power")?).await?;
    // the full guest-power overview (its `guests` list); a bare list from an older manager too
    let list = body.get("guests").cloned().unwrap_or(body);
    for guest in serde_json::from_value::<Vec<PowerEntry>>(list)? {
        println!(
            "{}\t{}\t{}\t{}",
            guest.runtime, guest.name, guest.status, guest.id
        );
    }
    Ok(())
}

#[derive(serde::Deserialize)]
struct PowerEntry {
    runtime: String,
    name: String,
    status: String,
    id: String,
}
