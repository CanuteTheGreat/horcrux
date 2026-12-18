//! Disposable QEMU execution and isolation.
use super::display::{qmp_command, DisplayRuntime};
use super::{qemu, VmManager};
use horcrux_common::{sandbox::Network, Error, Result, VmConfig, VmStatus};
use serde_json::json;
use std::net::Ipv4Addr;
use std::path::Path;
use std::process::{Output, Stdio};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

pub const SETTINGS_KIND: &str = "sandbox_settings";

/// Called by ordinary VM entry points, including internal starts, so a
/// configured base cannot be changed behind the sandbox API's back.
pub(super) async fn ensure_writable(
    store: &crate::db::config_store::ConfigStore,
    id: &str,
) -> Result<()> {
    #[derive(serde::Deserialize)]
    struct Base {
        base: Option<String>,
    }
    if store
        .load_values::<Base>(SETTINGS_KIND)
        .await?
        .iter()
        .any(|cfg| cfg.base.as_deref() == Some(id))
    {
        return Err(Error::Conflict(format!(
            "VM {id} is the designated read-only sandbox base"
        )));
    }
    Ok(())
}

#[derive(Default)]
pub(super) struct Runtime<'a> {
    pub namespace: Option<&'a str>,
    pub share: Option<&'a Path>,
}

fn output(result: std::io::Result<Output>, operation: &str) -> Result<String> {
    let out = result.map_err(|e| Error::System(format!("{operation}: {e}")))?;
    if !out.status.success() {
        return Err(Error::System(format!(
            "{operation}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

async fn ip(args: &[&str]) -> Result<String> {
    output(
        Command::new("ip").args(args).output().await,
        &format!("ip {}", args.join(" ")),
    )
}

async fn nft(script: &str) -> Result<()> {
    let mut child = Command::new("nft")
        .args(["-f", "-"])
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| Error::System(format!("nft: {e}")))?;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(script.as_bytes())
        .await
        .map_err(|e| Error::System(format!("nft input: {e}")))?;
    output(child.wait_with_output().await, "sandbox nft transaction")?;
    Ok(())
}

/// Check node prerequisites before the launch allocates a record or disk.
pub async fn check_network() -> Result<()> {
    if tokio::fs::read_to_string("/proc/sys/net/ipv4/ip_forward")
        .await
        .map(|s| s.trim() != "1")
        .unwrap_or(true)
    {
        return Err(Error::NodeLacks {
            reason: "sandbox_ipv4_forwarding",
            message: "Internet-only sandbox networking requires IPv4 forwarding.".into(),
            hint: "Enable net.ipv4.ip_forward in the node's sysctl configuration.".into(),
        });
    }
    ip(&["-Version"]).await.map_err(|e| Error::NodeLacks {
        reason: "sandbox_iproute",
        message: e.to_string(),
        hint: "Install iproute2 on the node.".into(),
    })?;
    output(
        Command::new("nft").args(["list", "tables"]).output().await,
        "sandbox nftables preflight",
    )
    .map_err(|e| Error::NodeLacks {
        reason: "sandbox_nftables",
        message: e.to_string(),
        hint: "Install nftables and allow the manager to administer the node firewall.".into(),
    })?;
    Ok(())
}

/// A dedicated link and namespace for the QEMU process. The API keeps using
/// Unix sockets for QMP, the guest agent and the Horcrux Console.
pub async fn prepare_network(
    id: &str,
    gateway: Ipv4Addr,
    address: Ipv4Addr,
    dns: Ipv4Addr,
    blocked: &[String],
) -> Result<()> {
    let gateway_cidr = format!("{gateway}/30");
    let guest_cidr = format!("{address}/30");
    let etc = Path::new("/etc/netns").join(id);
    ip(&["netns", "add", id]).await?;
    tokio::fs::create_dir_all(&etc).await.map_err(system)?;
    tokio::fs::write(etc.join("resolv.conf"), format!("nameserver {dns}\n"))
        .await
        .map_err(system)?;
    ip(&[
        "link", "add", id, "type", "veth", "peer", "name", "wan", "netns", id,
    ])
    .await?;
    ip(&["addr", "add", &gateway_cidr, "dev", id]).await?;
    ip(&["-n", id, "addr", "add", &guest_cidr, "dev", "wan"]).await?;
    ip(&["-n", id, "link", "set", "lo", "up"]).await?;
    ip(&["-n", id, "link", "set", "wan", "up"]).await?;
    ip(&[
        "-n",
        id,
        "route",
        "add",
        "default",
        "via",
        &gateway.to_string(),
    ])
    .await?;
    // Include all on-link IPv4 routes, including LANs numbered with global
    // address space. Future site networks can also be denied explicitly.
    let routes = ip(&["-j", "-4", "route", "show", "table", "all", "scope", "link"]).await?;
    let routes: Vec<serde_json::Value> = serde_json::from_str(&routes)
        .map_err(|e| Error::System(format!("reading host routes: {e}")))?;
    let on_link = routes
        .iter()
        .filter_map(|route| route["dst"].as_str())
        .filter(|cidr| valid_cidr(cidr));
    let denied = [
        "0.0.0.0/8",
        "10.0.0.0/8",
        "100.64.0.0/10",
        "127.0.0.0/8",
        "169.254.0.0/16",
        "172.16.0.0/12",
        "192.168.0.0/16",
        "198.18.0.0/15",
        "224.0.0.0/3",
    ]
    .into_iter()
    .chain(on_link)
    .chain(blocked.iter().map(String::as_str))
    .collect::<Vec<_>>()
    .join(", ");
    nft(&format!(
        "table inet {id} {{
            set denied {{ type ipv4_addr; flags interval; auto-merge; elements = {{ {denied} }}; }}
            chain ingress {{
                type filter hook prerouting priority -110;
                iifname \"{id}\" meta nfproto != ipv4 drop;
                iifname \"{id}\" ip daddr @denied drop;
                iifname \"{id}\" fib daddr type local drop;
            }}
            chain input {{ type filter hook input priority -10; iifname \"{id}\" drop; }}
            chain forward {{
                type filter hook forward priority -10;
                iifname \"{id}\" ip saddr != {address} drop;
                iifname \"{id}\" meta nfproto != ipv4 drop;
                iifname \"{id}\" ip daddr @denied drop;
                oifname \"{id}\" ct state != {{ established, related }} drop;
            }}
            chain nat {{ type nat hook postrouting priority srcnat; iifname \"{id}\" masquerade; }}
        }}"
    ))
    .await?;
    ip(&["link", "set", id, "up"]).await?;
    Ok(())
}

pub fn valid_cidr(s: &str) -> bool {
    match s.split_once('/') {
        Some((addr, bits)) => {
            addr.parse::<Ipv4Addr>().is_ok() && bits.parse::<u8>().is_ok_and(|n| n <= 32)
        }
        None => s.parse::<Ipv4Addr>().is_ok(),
    }
}

pub async fn remove_network(id: &str) -> Result<()> {
    let links = ip(&["-j", "link", "show"]).await?;
    let links: Vec<serde_json::Value> =
        serde_json::from_str(&links).map_err(|e| Error::System(format!("reading links: {e}")))?;
    if links.iter().any(|link| link["ifname"] == id) {
        ip(&["link", "delete", id]).await?;
    }
    if Path::new("/run/netns").join(id).exists() {
        ip(&["netns", "delete", id]).await?;
    }
    // Delete only a table that belongs to this launch. A missing table is
    // normal after host reboot or when launch failed before nft committed.
    let tables = output(
        Command::new("nft").args(["list", "tables"]).output().await,
        "listing nft tables",
    )?;
    if tables
        .lines()
        .any(|line| line == format!("table inet {id}"))
    {
        nft(&format!("delete table inet {id}\n")).await?;
    }
    let etc = Path::new("/etc/netns").join(id);
    if etc.exists() {
        tokio::fs::remove_dir_all(etc).await.map_err(system)?;
    }
    Ok(())
}

fn system(e: std::io::Error) -> Error {
    Error::System(e.to_string())
}

impl VmManager {
    pub(super) async fn ensure_writable_sandbox_base(&self, id: &str) -> Result<()> {
        if let Some(db) = &self.db {
            ensure_writable(&crate::db::config_store::ConfigStore::new(db), id).await?;
        }
        Ok(())
    }

    pub async fn boot_sandbox(
        &self,
        id: &str,
        network: Network,
        share: Option<&Path>,
        saved: Option<(&Path, &super::savestate::VmSaveOutcome)>,
        timeout: Duration,
    ) -> Result<VmConfig> {
        let runtime = Runtime {
            namespace: (network == Network::InternetOnly).then_some(id),
            share,
        };
        if let Some((file, saved)) = saved {
            self.resume_with_runtime(id, file, saved, timeout, &runtime)
                .await?;
        } else {
            self.qemu
                .start_vm_with(&self.qemu_vm(id).await?, false, &runtime)
                .await?;
        }
        // Add the NIC after loading RAM. The source was saved without a
        // network card: sessions inherit neither an open socket nor a lease.
        // SLIRP gives each launch its own DHCP server and NAT.
        if network != Network::Off {
            let vm = self.qemu_vm(id).await?;
            let sock = DisplayRuntime::qmp_socket(&vm.disk_path);
            qmp_command(
                &sock,
                json!({
                    "execute": "netdev_add",
                    "arguments": {"type": "user", "id": "sandbox", "ipv6": false,
                                  "restrict": false}
                }),
            )
            .await?;
            let mac = super::clone::VmCloneManager::generate_mac_address();
            qmp_command(
                &sock,
                json!({
                    "execute": "device_add",
                    "arguments": {"driver": "virtio-net-pci", "id": "sandbox-nic",
                                  "netdev": "sandbox", "mac": mac}
                }),
            )
            .await?;
        }
        self.record_status(id, VmStatus::Running).await
    }

    pub async fn discard_sandbox(&self, id: &str) -> Result<()> {
        super::migrate::kill_qemu(id).await;
        if qemu::QemuManager::process_running(id) {
            return Err(Error::Conflict(format!("sandbox {id} is still running")));
        }
        match self.get_vm(id).await {
            Ok(_) => self.delete_vm(id).await,
            Err(Error::VmNotFound(_)) => Ok(()),
            Err(e) => Err(e),
        }
    }
}

impl VmManager {
    /// Flatten the live overlay in place using QEMU's existing block job
    /// interface. The VM and its console stay connected during promotion.
    pub async fn flatten_sandbox(&self, id: &str, timeout: Duration) -> Result<VmConfig> {
        let vm = self.qemu_vm(id).await?;
        let sock = DisplayRuntime::qmp_socket(&vm.disk_path);
        let drive = qemu::disk_drive_id(0);
        let work = async {
            let mut started = false;
            loop {
                let blocks = qmp_command(&sock, json!({"execute": "query-block"})).await?;
                let disk = blocks
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|b| b["device"] == drive)
                    .ok_or_else(|| Error::System("sandbox disk is missing from QEMU".into()))?;
                if disk["inserted"]["backing_file_depth"].as_u64() == Some(0) {
                    return Ok(vm.to_config());
                }
                let jobs = qmp_command(&sock, json!({"execute": "query-block-jobs"})).await?;
                let streaming = jobs
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|job| job["device"] == "sandbox-keep");
                if !streaming {
                    if started {
                        return Err(Error::System(
                            "QEMU's sandbox block-stream did not finish".into(),
                        ));
                    }
                    qmp_command(&sock, json!({
                        "execute": "block-stream", "arguments": {"device": drive, "job-id": "sandbox-keep"}
                    })).await?;
                }
                started = true;
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        };
        tokio::time::timeout(timeout, work).await.map_err(|_| {
            Error::Conflict(
                "sandbox flattening is still running; retry Keep to check its progress".into(),
            )
        })?
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn nft_prefixes_reject_rule_syntax() {
        assert!(super::valid_cidr("192.0.2.0/24"));
        assert!(!super::valid_cidr("192.0.2.0/33"));
        assert!(!super::valid_cidr("192.0.2.0; accept"));
    }
}
