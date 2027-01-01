//! Stable host-side interface names for container NICs (`vc<hash>i<n>`,
//! see `horcrux_common::ct_veth_name`), so a container's firewall rules
//! can match its traffic and nothing else.
//!
//! - LXC: `lxc.net.N.veth.pair` in the generated config (lxc_config.rs).
//! - LXD/Incus: the NIC's `host_name` device option, set before start.
//! - Docker/Podman: the runtime picks a random `vethXXXX`; after the
//!   container starts, its host-side peers are renamed (down, rename, up:
//!   the port stays on its bridge).
use horcrux_common::{ContainerRuntime, Result};
use tracing::{debug, warn};

/// `ip -o link` lines inside a netns: (container ifname, host peer ifindex)
/// for every veth whose peer lives in another namespace (`eth0@if7`).
pub fn parse_peer_links(ip_o_link: &str) -> Vec<(String, u32)> {
    let mut out = Vec::new();
    for line in ip_o_link.lines() {
        // "12: eth0@if13: <BROADCAST,...> mtu 1500 ..."
        let Some(name_part) = line.split(':').nth(1) else {
            continue;
        };
        let name_part = name_part.trim();
        if let Some((name, peer)) = name_part.split_once("@if") {
            if let Ok(idx) = peer.parse::<u32>() {
                out.push((name.to_string(), idx));
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Rename the host-side veths of a running Docker/Podman container to the
/// container's stable names. Returns the names now in place. The rename is the
/// helper's (it needs root): one typed call of the engine client.
pub async fn name_docker_veths(
    runtime: &ContainerRuntime,
    name: &str,
    id: &str,
) -> Result<Vec<String>> {
    use super::engine::Engine;
    let engine = match runtime {
        ContainerRuntime::Docker => Engine::DOCKER,
        ContainerRuntime::Podman => Engine::PODMAN,
        _ => return Ok(Vec::new()),
    };
    match engine.nic_names(name, id).await {
        Ok(v) => {
            debug!("container {id}: host interfaces {v:?}");
            Ok(v)
        }
        Err(e) => {
            warn!("container {id}: could not name its interfaces: {e}");
            Ok(Vec::new())
        }
    }
}

/// LXD/Incus: set the NIC's host-side name before the container starts
/// (`host_name` on its eth0, overriding the profile's device if needed).
pub async fn set_instance_host_name(cli: &str, name: &str, id: &str) {
    let engine = match cli {
        "incus" => super::engine::Engine::INCUS,
        _ => super::engine::Engine::LXD,
    };
    let want = horcrux_common::ct_veth_name(id, 0);
    if let Err(e) = engine.instance_host_name(name, &want).await {
        debug!("container {id}: no eth0 NIC to name ({e})");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_links_are_parsed_in_interface_order() {
        let out = "1: lo: <LOOPBACK,UP,LOWER_UP> mtu 65536 qdisc noqueue state UNKNOWN\\    link/loopback 00:00:00:00:00:00\n\
                   14: eth1@if15: <BROADCAST,MULTICAST,UP,LOWER_UP> mtu 1500\\    link/ether 02:42:ac:11:00:03\n\
                   12: eth0@if13: <BROADCAST,MULTICAST,UP,LOWER_UP> mtu 1500\\    link/ether 02:42:ac:11:00:02\n";
        assert_eq!(
            parse_peer_links(out),
            vec![("eth0".to_string(), 13), ("eth1".to_string(), 15)]
        );
    }
}
