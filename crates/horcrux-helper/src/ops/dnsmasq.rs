//! The DHCP/DNS server of a Horcrux network: one `dnsmasq` per network, its configuration written here from typed fields.
//!
//! * the files (`<id>.conf`, `.pid`, `.leases`) live in a directory below one of the policy's `dhcp_roots`, every directory from
//!   the root down closed to the API (not owned by it, not group or world writable): the API cannot swap the configuration;
//! * the program is `dnsmasq` found in the helper's own fixed `PATH`, started with exactly `--conf-file=<dir>/<id>.conf`;
//! * the configuration is rendered by [`render_conf`] from [`DnsmasqNet`], so it holds the lines this module writes and no other:
//!   no `conf-dir`, `conf-file`, `dhcp-script`, `user`, `dhcp-luascript`, `addn-hosts`; no field can end a line;
//! * the interface must be a bridge or a VLAN link, and the server address on it a pair the root policy lists
//!   (`interface_addresses = ["vmbr1 192.168.20.1/24"]`);
//! * a stop signals only the process of the pid record in that directory, and only if its command line is `dnsmasq` with this
//!   network's own `--conf-file`.
use super::{net, own, Ctx, OpError, OpResult};
use crate::proto::{AbsPath, DnsmasqNet, IfName};
use std::net::Ipv4Addr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// The configuration text of `n` for files in `dir` (pure).
pub fn render_conf(n: &DnsmasqNet, dir: &Path) -> String {
    let id = n.id.as_str();
    let server = n.address;
    let netmask = Ipv4Addr::from(u32::MAX << (32 - u32::from(n.prefix)));
    let mut c = vec![
        "# Managed by Horcrux - changes are overwritten".to_string(),
        format!("interface={}", n.iface.as_str()),
        "bind-interfaces".into(),
        "except-interface=lo".into(),
        format!("listen-address={server}"),
        "no-hosts".into(),
        format!("pid-file={}", dir.join(format!("{id}.pid")).display()),
        format!(
            "dhcp-leasefile={}",
            dir.join(format!("{id}.leases")).display()
        ),
        "dhcp-authoritative".into(),
        format!(
            "dhcp-range={},{},{},{}",
            n.range_start,
            n.range_end,
            netmask,
            n.lease_time.as_str()
        ),
    ];
    match &n.gateway {
        Some(g) => c.push(format!("dhcp-option=3,{g}")),
        None => c.push("dhcp-option=3".into()),
    }
    if !n.dns_enabled {
        c.push("port=0".into());
    }
    let dns: Vec<String> = if !n.dns_servers.is_empty() {
        n.dns_servers.iter().map(|d| d.to_string()).collect()
    } else if n.dns_enabled {
        vec![server.to_string()]
    } else {
        vec![]
    };
    if dns.is_empty() {
        c.push("dhcp-option=6".into());
    } else {
        c.push(format!("dhcp-option=6,{}", dns.join(",")));
    }
    if n.dns_enabled {
        if !n.upstream_dns.is_empty() {
            c.push("no-resolv".into());
            for u in &n.upstream_dns {
                c.push(format!("server={u}"));
            }
        }
        if let Some(d) = &n.domain {
            let d = d.as_str();
            c.push(format!("domain={d}"));
            c.push(format!("local=/{d}/"));
            c.push("expand-hosts".into());
        }
        for r in &n.dns_records {
            c.push(format!("host-record={},{}", r.name.as_str(), r.ip));
        }
    } else if let Some(d) = &n.domain {
        c.push(format!("dhcp-option=15,{}", d.as_str()));
    }
    for l in &n.static_leases {
        match &l.hostname {
            // `id:*`: match by MAC only. Clients that send a DUID client-id (dhcpcd's default) would otherwise not match.
            Some(h) => c.push(format!(
                "dhcp-host={},id:*,{},{}",
                l.mac.as_str(),
                l.ip,
                h.as_str()
            )),
            None => c.push(format!("dhcp-host={},id:*,{}", l.mac.as_str(), l.ip)),
        }
    }
    c.join("\n") + "\n"
}

/// The directory of a request, checked against the policy: below a `dhcp_roots` entry, no link on the way, closed to the API.
/// Created (root-owned, 0755) when it is missing. Direct mode (a root API) uses the directory it names.
fn run_dir(ctx: &Ctx, dir: &AbsPath) -> Result<PathBuf, OpError> {
    let dir = dir.as_path();
    if !ctx.enforce {
        std::fs::create_dir_all(dir)
            .map_err(|e| OpError::failed(format!("{}: {e}", dir.display())))?;
        return Ok(dir.to_path_buf());
    }
    let Some(root) = ctx.policy.dhcp_roots.iter().find(|r| dir.starts_with(r)) else {
        return Err(OpError::refused(format!(
            "{} is not below a DHCP directory of the policy",
            dir.display()
        )));
    };
    let closed = |p: &Path| -> Result<(), OpError> {
        let m = std::fs::symlink_metadata(p)
            .map_err(|e| OpError::failed(format!("{}: {e}", p.display())))?;
        if m.file_type().is_symlink() || !m.is_dir() || ctx.policy.open_to_api(&m) {
            return Err(OpError::refused(format!(
                "{} is not a directory closed to the API",
                p.display()
            )));
        }
        Ok(())
    };
    if !root.exists() {
        std::fs::create_dir_all(root)
            .map_err(|e| OpError::failed(format!("{}: {e}", root.display())))?;
        let _ = std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o755));
    }
    closed(root)?;
    let mut cur = root.clone();
    for c in dir.strip_prefix(root).unwrap_or(Path::new("")).components() {
        cur.push(c);
        if !cur.exists() {
            std::fs::create_dir(&cur)
                .map_err(|e| OpError::failed(format!("{}: {e}", cur.display())))?;
            let _ = std::fs::set_permissions(&cur, std::fs::Permissions::from_mode(0o755));
        }
        closed(&cur)?;
    }
    Ok(cur)
}

/// `dnsmasq` from the helper's own fixed search path (a test names a directory instead).
fn dnsmasq_bin(ctx: &Ctx) -> Result<PathBuf, OpError> {
    if let Some(d) = &ctx.store.san_tool_dir {
        return Ok(d.join("dnsmasq"));
    }
    own::tool_path()
        .split(':')
        .map(|d| Path::new(d).join("dnsmasq"))
        .find(|p| p.is_file())
        .ok_or_else(|| OpError::failed("dnsmasq is not installed on this node"))
}

/// The process of a pid record, if it is the `dnsmasq` of this very configuration file.
fn owned_pid(dir: &Path, id: &IfName) -> Option<u32> {
    let pid: u32 = std::fs::read_to_string(dir.join(format!("{}.pid", id.as_str())))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    if pid < 2 {
        return None;
    }
    let cmd = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let args: Vec<&[u8]> = cmd.split(|b| *b == 0).filter(|a| !a.is_empty()).collect();
    let conf = format!(
        "--conf-file={}",
        dir.join(format!("{}.conf", id.as_str())).display()
    );
    let base = args.first()?.rsplit(|b| *b == b'/').next()?;
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    let zombie = stat.rsplit(") ").next().is_some_and(|r| r.starts_with('Z'));
    (base == b"dnsmasq" && args.contains(&conf.as_bytes()) && !zombie).then_some(pid)
}

fn stop_pid(dir: &Path, id: &IfName) {
    use nix::sys::signal::{kill, Signal};
    use nix::unistd::Pid;
    if let Some(pid) = owned_pid(dir, id) {
        let p = Pid::from_raw(pid as i32);
        let _ = kill(p, Signal::SIGTERM);
        for _ in 0..50 {
            if owned_pid(dir, id).is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        if owned_pid(dir, id).is_some() {
            let _ = kill(p, Signal::SIGKILL);
        }
    }
    let _ = std::fs::remove_file(dir.join(format!("{}.pid", id.as_str())));
}

pub fn run(ctx: &Ctx, dir: &AbsPath, n: &DnsmasqNet) -> OpResult {
    n.check().map_err(OpError::refused)?;
    if ctx.enforce {
        match net::kind(ctx, n.iface.as_str()) {
            Some(net::LinkKind::Bridge | net::LinkKind::Vlan) => {}
            Some(_) => {
                return Err(OpError::refused(format!(
                    "{} is not a bridge or VLAN link: no DHCP server there",
                    n.iface.as_str()
                )))
            }
            None => {
                return Err(OpError::failed(format!(
                    "{} does not exist on this node",
                    n.iface.as_str()
                )))
            }
        }
        let pair = format!("{} {}/{}", n.iface.as_str(), n.address, n.prefix);
        if !ctx.policy.interface_addresses.contains(&pair) {
            return Err(OpError::refused(
                "the server address on this interface is absent from the policy",
            ));
        }
    }
    let dir = run_dir(ctx, dir)?;
    let bin = dnsmasq_bin(ctx)?;
    let id = n.id.as_str();
    let conf_path = dir.join(format!("{id}.conf"));
    stop_pid(&dir, &n.id);
    let conf = render_conf(n, &dir);
    // root-owned, replaced as a whole: never written through a path the API could have turned into a link
    let tmp = dir.join(format!(".{id}.conf.new"));
    let _ = std::fs::remove_file(&tmp);
    std::fs::write(&tmp, &conf).map_err(|e| OpError::failed(format!("{}: {e}", tmp.display())))?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644))
        .and_then(|_| std::fs::rename(&tmp, &conf_path))
        .map_err(|e| OpError::failed(format!("{}: {e}", conf_path.display())))?;
    // the API reads the leases and the pid record: readable by all, whatever the daemon's umask is
    let leases = dir.join(format!("{id}.leases"));
    if !leases.exists() {
        let _ = std::fs::write(&leases, b"");
        let _ = std::fs::set_permissions(&leases, std::fs::Permissions::from_mode(0o644));
    }
    let out = std::process::Command::new(&bin)
        .arg(format!("--conf-file={}", conf_path.display()))
        .env_clear()
        .env("PATH", own::tool_path())
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| OpError::failed(format!("dnsmasq: {e}")))?;
    if !out.status.success() {
        return Err(OpError::failed(format!(
            "dnsmasq failed to start for {id}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    for _ in 0..30 {
        if let Some(pid) = owned_pid(&dir, &n.id) {
            let _ = std::fs::set_permissions(
                dir.join(format!("{id}.pid")),
                std::fs::Permissions::from_mode(0o644),
            );
            return Ok(serde_json::json!({"pid": pid}));
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    Err(OpError::failed(format!("dnsmasq for {id} did not stay up")))
}

pub fn stop(ctx: &Ctx, dir: &AbsPath, id: &IfName, purge: bool) -> OpResult {
    let dir = run_dir(ctx, dir)?;
    stop_pid(&dir, id);
    if purge {
        let _ = std::fs::remove_file(dir.join(format!("{}.conf", id.as_str())));
        let _ = std::fs::remove_file(dir.join(format!("{}.leases", id.as_str())));
    }
    Ok(serde_json::Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::{DnsRecordWire, LeaseTime, StaticLeaseWire};

    pub(crate) fn net() -> DnsmasqNet {
        serde_json::from_value(serde_json::json!({
            "id": "vmbr1.20", "iface": "vmbr1.20", "address": "192.168.20.1", "prefix": 24,
            "range_start": "192.168.20.100", "range_end": "192.168.20.150",
            "gateway": "192.168.20.1", "lease_time": "12h", "dns_enabled": true,
            "domain": "lab.example",
            "static_leases": [{"mac": "52:54:00:aa:bb:cc", "ip": "192.168.20.10", "hostname": "web1"}],
            "dns_records": [{"name": "git.lab.example", "ip": "192.168.20.5"}],
        }))
        .unwrap()
    }

    #[test]
    fn dnsmasq_conf_lists_the_expected_options() {
        let c = render_conf(&net(), Path::new("/var/lib/horcrux/dhcp"));
        let lines: Vec<&str> = c.lines().collect();
        for want in [
            "interface=vmbr1.20",
            "bind-interfaces",
            "listen-address=192.168.20.1",
            "dhcp-range=192.168.20.100,192.168.20.150,255.255.255.0,12h",
            "dhcp-option=3,192.168.20.1",
            "dhcp-option=6,192.168.20.1",
            "domain=lab.example",
            "local=/lab.example/",
            "expand-hosts",
            "host-record=git.lab.example,192.168.20.5",
            "dhcp-host=52:54:00:aa:bb:cc,id:*,192.168.20.10,web1",
            "pid-file=/var/lib/horcrux/dhcp/vmbr1.20.pid",
            "dhcp-leasefile=/var/lib/horcrux/dhcp/vmbr1.20.leases",
        ] {
            assert!(lines.contains(&want), "{want} missing in\n{c}");
        }
        let mut n = net();
        n.dns_enabled = false;
        n.dns_servers = vec!["9.9.9.9".parse().unwrap(), "8.8.8.8".parse().unwrap()];
        n.gateway = None;
        n.lease_time = LeaseTime::new("infinite").unwrap();
        n.static_leases = vec![StaticLeaseWire {
            mac: crate::proto::MacAddr::new("52:54:00:aa:bb:dd").unwrap(),
            ip: "192.168.20.11".parse().unwrap(),
            hostname: None,
        }];
        n.dns_records = vec![DnsRecordWire {
            name: crate::proto::DnsName::new("x.lab.example").unwrap(),
            ip: "192.168.20.6".parse().unwrap(),
        }];
        let c = render_conf(&n, Path::new("/d"));
        let lines: Vec<&str> = c.lines().collect();
        assert!(lines.contains(&"port=0"));
        assert!(lines.contains(&"dhcp-option=3"));
        assert!(lines.contains(&"dhcp-option=6,9.9.9.9,8.8.8.8"));
        assert!(lines.contains(&"dhcp-option=15,lab.example"));
        assert!(lines.contains(&"dhcp-host=52:54:00:aa:bb:dd,id:*,192.168.20.11"));
        assert!(!c.contains("host-record"));
    }
}
