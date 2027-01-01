//! Root API without the helper (`HORCRUX_HELPER` off): the fence operation reads only the root-owned fence inventory,
//! so this API, which is root itself, renders that inventory from its device records before it calls the operation.
//! The request still carries nothing but node, agent and verb. With the helper switch on the administrator writes
//! `fence.toml` (docs/HORCRUX-PRIVILEGES.md, "Fencing and role changes") and nothing here runs.
//!
//! Only devices whose record maps exactly onto what the operation can do are rendered (IPMI with the standard LAN
//! interface and port, SNMP with the default value layout, libvirt on the local system socket). A file written by an
//! administrator (no marker line) is never overwritten.
use super::fencing::{FencingAgentType, FencingDevice};
use std::collections::BTreeMap;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const MARKER: &str =
    "# rendered by horcrux-api from the fencing device records; edit the records, not this file";
pub const DIR: &str = "/etc/horcrux/helper";
static LOCK: Mutex<()> = Mutex::new(());

fn plain(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 253
        && s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

fn int_value(v: &str) -> Option<i32> {
    v.trim().strip_prefix("i ")?.trim().parse().ok()
}

struct Entry {
    toml: String,
    files: Vec<(&'static str, String)>,
}

fn render_one(d: &FencingDevice) -> Option<Entry> {
    if !plain(&d.node) || !plain(&d.address) && d.agent_type != FencingAgentType::Libvirt {
        return None;
    }
    let o = &d.options;
    match d.agent_type {
        FencingAgentType::Ipmi | FencingAgentType::Ilo | FencingAgentType::Drac => {
            let user = d.username.as_deref().filter(|u| plain(u))?;
            let pass = d
                .password
                .as_deref()
                .filter(|p| !p.is_empty() && !p.contains(['\n', '\r', '\0']))?;
            if d.port.is_some() || o.get("interface").is_some_and(|i| i != "lanplus") {
                return None;
            }
            Some(Entry {
                toml: format!(
                    "[{n}]\nagent = \"ipmi\"\naddress = \"{a}\"\nuser = \"{user}\"\n",
                    n = q(&d.node),
                    a = d.address
                ),
                files: vec![("password", format!("{pass}\n"))],
            })
        }
        FencingAgentType::SnmpPdu => {
            let oid = o
                .get("outlet_oid")
                .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit() || b == b'.'))?;
            if o.get("off_value").is_some_and(|v| int_value(v) != Some(2))
                || o.get("on_value").is_some_and(|v| int_value(v) != Some(1))
            {
                return None;
            }
            let reboot = match o.get("reboot_value") {
                Some(v) => format!("reboot_value = {}\n", int_value(v)?),
                None => String::new(),
            };
            let community = o.get("community").map(String::as_str).unwrap_or("private");
            if community.is_empty()
                || community
                    .chars()
                    .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '#' | '"' | '\\'))
            {
                return None;
            }
            Some(Entry {
                toml: format!(
                    "[{n}]\nagent = \"snmp\"\naddress = \"{a}\"\noid = \"{oid}\"\n{reboot}",
                    n = q(&d.node),
                    a = d.address
                ),
                files: vec![("snmp.conf", format!("defCommunity {community}\n"))],
            })
        }
        FencingAgentType::Libvirt => {
            if !d.address.is_empty() && d.address != "qemu:///system" {
                return None;
            }
            let domain = o.get("domain").map(String::as_str).unwrap_or(&d.node);
            plain(domain).then(|| Entry {
                toml: format!(
                    "[{n}]\nagent = \"libvirt\"\naddress = \"{domain}\"\n",
                    n = q(&d.node)
                ),
                files: vec![],
            })
        }
        _ => None,
    }
}

fn q(node: &str) -> String {
    format!("\"{node}\"")
}

fn write_private(path: &Path, body: &str) -> std::io::Result<()> {
    // new private file of its own name in the same folder (no shared "<file>.tmp<pid>": two threads of this process
    // wrote the SAME temporary file), fsync, rename
    horcrux_private_tmp::write_atomic(path, body.as_bytes(), Some(0o600))
}

/// Render `<root>/fence.toml` and the credential files below it from the device records. Returns the nodes written.
/// Devices are taken by priority; one entry per node (the inventory keys by node).
pub fn render(root: &Path, devices: &[FencingDevice]) -> std::io::Result<Vec<String>> {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let file = root.join("fence.toml");
    let old = match std::fs::read_to_string(&file) {
        Ok(t) if t.starts_with(MARKER) => Some(t),
        Ok(_) => return Ok(Vec::new()), // the administrator's own file
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let mut sorted: Vec<&FencingDevice> = devices.iter().collect();
    sorted.sort_by_key(|d| (d.priority, d.id.clone()));
    let mut nodes: BTreeMap<String, Entry> = BTreeMap::new();
    for d in sorted {
        if let Some(e) = render_one(d) {
            nodes.entry(d.node.clone()).or_insert(e);
        }
    }
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true).mode(0o755);
    builder.create(root)?;
    for (node, e) in &nodes {
        let dir = root.join(node);
        builder.create(&dir)?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755))?;
        for (name, body) in &e.files {
            write_private(&dir.join(name), body)?;
        }
    }
    let mut text = format!("{MARKER}\n");
    for e in nodes.values() {
        text.push_str(&e.toml);
    }
    write_private(&file, &text)?;
    // credentials of nodes this renderer wrote earlier and no longer renders
    for line in old.iter().flat_map(|t| t.lines()) {
        if let Some(n) = line.strip_prefix("[\"").and_then(|l| l.strip_suffix("\"]")) {
            if plain(n) && !nodes.contains_key(n) {
                let _ = std::fs::remove_dir_all(PathBuf::from(root).join(n));
            }
        }
    }
    Ok(nodes.into_keys().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn dev(id: &str, t: FencingAgentType, node: &str, addr: &str) -> FencingDevice {
        FencingDevice {
            id: id.into(),
            agent_type: t,
            node: node.into(),
            address: addr.into(),
            username: None,
            password: None,
            port: None,
            options: HashMap::new(),
            priority: 1,
        }
    }

    #[test]
    fn records_become_a_private_inventory_the_operation_accepts() {
        use horcrux_helper::{
            ops::{execute, Ctx},
            policy::Policy,
            proto::{Code, Op, Request, VERSION},
        };
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("etc/horcrux/helper");
        let mut bmc = dev("a", FencingAgentType::Ilo, "n1", "10.0.0.5");
        bmc.username = Some("admin".into());
        bmc.password = Some("hunter2".into());
        let mut pdu = dev("b", FencingAgentType::SnmpPdu, "n2", "10.0.0.6");
        pdu.options
            .insert("outlet_oid".into(), "1.3.6.1.4.1.1".into());
        pdu.options.insert("community".into(), "s3cret".into());
        pdu.options.insert("reboot_value".into(), "i 3".into());
        let vm = dev("c", FencingAgentType::Libvirt, "n3", "");
        // not expressible by the operation: custom port, URI, shell metacharacters, other value layout, no credentials
        let mut port = dev("d", FencingAgentType::Ipmi, "n4", "10.0.0.7");
        port.username = Some("u".into());
        port.password = Some("p".into());
        port.port = Some(1623);
        let uri = dev(
            "e",
            FencingAgentType::Libvirt,
            "n5",
            "qemu+ssh://evil/system",
        );
        let evil = dev("f", FencingAgentType::Ipmi, "n6;id", "10.0.0.8");
        let mut val = dev("g", FencingAgentType::SnmpPdu, "n7", "10.0.0.9");
        val.options.insert("outlet_oid".into(), "1.2".into());
        val.options.insert("off_value".into(), "s off".into());
        let nocred = dev("h", FencingAgentType::Ipmi, "n8", "10.0.0.10");
        let all = [bmc, pdu, vm, port, uri, evil, val, nocred];
        let nodes = render(&root, &all).unwrap();
        assert_eq!(nodes, ["n1", "n2", "n3"]);
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&root.join("fence.toml")), 0o600);
        assert_eq!(mode(&root.join("n1/password")), 0o600);
        assert_eq!(mode(&root.join("n2/snmp.conf")), 0o600);
        assert_eq!(
            std::fs::read_to_string(root.join("n1/password")).unwrap(),
            "hunter2\n"
        );
        assert!(!std::fs::read_to_string(root.join("fence.toml"))
            .unwrap()
            .contains("hunter2"));
        // the operation, with the tools replaced by loggers, accepts the rendered files
        let log = tmp.path().join("log");
        for t in ["virsh", "ipmitool", "snmpset", "snmpget"] {
            let f = tmp.path().join(t);
            std::fs::write(&f, format!("#!/bin/sh\necho \"{t} $@\" >> '{}'\n[ {t} = ipmitool ] && echo 'Chassis Power is on'\nexit 0\n", log.display())).unwrap();
            std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut ctx = Ctx::new(Policy::builtin());
        ctx.store.root = tmp.path().to_owned();
        ctx.store.san_tool_dir = Some(tmp.path().to_owned());
        let run = |agent: &str, target: &str, verb: &str| {
            let call: Op = serde_json::from_value(serde_json::json!({"op":"fence_action","agent":agent,"target":target,"verb":verb,"dry_run":false})).unwrap();
            execute(
                &ctx,
                Request {
                    v: VERSION,
                    id: 1,
                    call,
                },
            )
            .code
        };
        assert_eq!(run("ipmi", "n1", "reboot"), Code::Ok);
        assert_eq!(run("snmp", "n2", "reboot"), Code::Ok);
        assert_eq!(run("libvirt", "n3", "off"), Code::Ok);
        for (a, n) in [
            ("ipmi", "n4"),
            ("libvirt", "n5"),
            ("ipmi", "n8"),
            ("snmp", "n7"),
        ] {
            assert_eq!(run(a, n, "off"), Code::Refused, "{n}");
        }
        let calls = std::fs::read_to_string(&log).unwrap();
        assert_eq!(calls.lines().count(), 3);
        assert!(calls.contains("-f ") && calls.contains("power reset") && calls.contains(" i 3"));
        assert!(!calls.contains("hunter2") && !calls.contains("s3cret"));
        // a record that disappears loses its inventory entry and its credentials
        render(&root, &all[1..]).unwrap();
        assert!(!root.join("n1").exists());
        assert_eq!(run("ipmi", "n1", "off"), Code::Refused);
    }

    #[test]
    fn an_administrators_file_is_never_overwritten() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("h");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("fence.toml"),
            "[mine]\nagent='libvirt'\naddress='x'\n",
        )
        .unwrap();
        let nodes = render(&root, &[dev("c", FencingAgentType::Libvirt, "n3", "")]).unwrap();
        assert!(nodes.is_empty());
        assert!(std::fs::read_to_string(root.join("fence.toml"))
            .unwrap()
            .contains("[mine]"));
    }

    #[test]
    fn sixteen_threads_writing_one_file_leave_one_whole_private_file() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("fence.toml");
        let hs: Vec<_> = (0..16)
            .map(|t| {
                let f = f.clone();
                std::thread::spawn(move || {
                    let body = char::from(b'a' + t as u8).to_string().repeat(50_000);
                    for _ in 0..20 {
                        write_private(&f, &body).unwrap();
                    }
                })
            })
            .collect();
        for h in hs {
            h.join().unwrap();
        }
        let got = std::fs::read_to_string(&f).unwrap();
        assert_eq!(got.len(), 50_000);
        assert!(got.bytes().all(|b| b == got.as_bytes()[0]), "torn file");
        assert_eq!(
            std::fs::metadata(&f).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::read_dir(d.path()).unwrap().count(),
            1,
            "temporary files left"
        );
    }
}
