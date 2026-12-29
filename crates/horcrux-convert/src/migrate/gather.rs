//! Reads the inventory of THIS host: the node database (read-only), sysfs for bridges, and the container runtimes' own
//! listings. Needs the `live` feature (sqlx). Never writes: the database is opened with `mode=ro`.

use super::inventory::*;
use crate::probe::Probe;
use serde_json::Value;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions, Row};
use std::path::Path;

pub const DB_PATH: &str = "/var/lib/horcrux/horcrux.db";

/// Runs a database future to the end on a thread of its own with its own runtime. The CLI's `main` and the API's handlers are
/// already inside a tokio runtime, where `Runtime::block_on` panics ("Cannot start a runtime from within a runtime").
fn blocking<T: Send, F: std::future::Future<Output = Result<T, String>>>(
    mk: impl FnOnce() -> F + Send,
) -> Result<T, String> {
    std::thread::scope(|s| {
        s.spawn(move || rt()?.block_on(mk()))
            .join()
            .map_err(|_| "database thread panicked".to_string())?
    })
}

fn rt() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())
}

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}

/// Where the containers come from. There is deliberately no `Default`: a caller (and every test) says
/// whether the real Docker/Podman of this host is asked or a fixed list stands in for it.
#[derive(Clone, Debug)]
pub enum Runtimes {
    /// Ask `docker ps` / `podman ps` of this machine (production only).
    Host,
    /// Exactly these containers; no runtime is contacted (tests, previews).
    Fixed(Vec<Guest>),
}

impl Runtimes {
    pub fn list(&self) -> Vec<Guest> {
        match self {
            Runtimes::Host => host_containers(),
            Runtimes::Fixed(v) => v.clone(),
        }
    }
}

/// Build the inventory from the node database file plus sysfs under `p`.
pub fn from_db(p: &Probe, db: &Path, rt: &Runtimes) -> Result<Inventory, String> {
    let rt = rt.clone();
    let meta = std::fs::metadata(db).map_err(|e| format!("{}: {e}", db.display()))?;
    blocking(move || async move {
        let mut c = SqliteConnectOptions::new()
            .filename(db)
            .read_only(true)
            .create_if_missing(false)
            .disable_statement_logging()
            .connect()
            .await
            .map_err(|e| format!("open {}: {e}", db.display()))?;
        let mut inv = Inventory {
            db_bytes: meta.len(),
            ..Inventory::default()
        };
        let rows =
            sqlx::query("SELECT id, name, hypervisor, status, memory, disks, hardware FROM vms")
                .fetch_all(&mut c)
                .await
                .map_err(|e| format!("vms: {e}"))?;
        for r in rows {
            let hv: String = r.get("hypervisor");
            let disks: Value =
                serde_json::from_str(&r.get::<String, _>("disks")).unwrap_or(Value::Null);
            let hw: Value = r
                .try_get::<String, _>("hardware")
                .ok()
                .and_then(|t| serde_json::from_str(&t).ok())
                .unwrap_or(Value::Null);
            let nics = hw["nets"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|n| GuestNic {
                            bridge: s(n, "bridge"),
                            macvtap: s(n, "attach") == "macvtap",
                            mac: n.get("mac").and_then(Value::as_str).map(String::from),
                            vlan: n.get("vlan").and_then(Value::as_u64).map(|x| x as u16),
                        })
                        .collect()
                })
                .unwrap_or_default();
            inv.guests.push(Guest {
                id: r.get("id"),
                name: r.get("name"),
                kind: if hv == "qemu" {
                    GuestKind::Vm
                } else {
                    GuestKind::Container
                },
                runtime: hv.clone(),
                running: r.get::<String, _>("status") == "running",
                nics,
                hostpci: hw["hostpci"]
                    .as_array()
                    .map(|a| a.iter().map(|d| s(d, "device")).collect())
                    .unwrap_or_default(),
                usb: hw["usb"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|d| format!("{}:{}", s(d, "vendor_id"), s(d, "product_id")))
                            .collect()
                    })
                    .unwrap_or_default(),
                disks: disks
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|d| GuestDisk {
                                path: s(d, "path"),
                                size_bytes: d.get("size_gb").and_then(Value::as_u64).unwrap_or(0)
                                    << 30,
                                pool: d.get("storage").and_then(Value::as_str).map(String::from),
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
                snapshots: 0,
                host_ports: vec![],
                ha: false,
                memory_mb: r.get::<i64, _>("memory") as u64,
            });
        }
        for (kind, slot) in [
            ("backup_job", 0usize),
            ("snapshot_schedule", 1),
            ("firewall_rule", 2),
            ("ha_resource", 3),
        ] {
            let n: i64 = sqlx::query("SELECT COUNT(*) FROM config_objects WHERE kind = ?")
                .bind(kind)
                .fetch_one(&mut c)
                .await
                .map(|r| r.get(0))
                .unwrap_or(0);
            match slot {
                0 => inv.backup_jobs = n as u32,
                1 => inv.snapshot_schedules = n as u32,
                2 => inv.firewall_rules = n as u32,
                _ => {
                    // HA resources are keyed by guest id
                    let ids =
                        sqlx::query("SELECT id FROM config_objects WHERE kind = 'ha_resource'")
                            .fetch_all(&mut c)
                            .await
                            .unwrap_or_default();
                    for r in ids {
                        let id: String = r.get(0);
                        for g in inv.guests.iter_mut().filter(|g| id.contains(&g.id)) {
                            g.ha = true;
                        }
                    }
                }
            }
        }
        inv.users = sqlx::query("SELECT COUNT(*) FROM users")
            .fetch_one(&mut c)
            .await
            .map(|r| r.get::<i64, _>(0) as u32)
            .unwrap_or(0);
        for r in sqlx::query("SELECT data FROM config_objects WHERE kind = 'storage_pool'")
            .fetch_all(&mut c)
            .await
            .unwrap_or_default()
        {
            let v: Value = serde_json::from_str(&r.get::<String, _>(0)).unwrap_or(Value::Null);
            // the type is a plain string ("Zfs"), a one-key object, or under another key in older records; a pool that lives in a
            // local directory and says nothing network-like is a directory pool
            let raw = ["pool_type", "type", "storage_type"]
                .iter()
                .find_map(|k| match v.get(*k) {
                    Some(Value::String(t)) => Some(t.to_lowercase()),
                    Some(Value::Object(o)) => o.keys().next().map(|k| k.to_lowercase()),
                    _ => None,
                })
                .unwrap_or_default();
            let path = s(&v, "path");
            let kind = match raw.as_str() {
                "directory" | "dir" | "local" | ""
                    if path.starts_with('/') && !path.contains(':') =>
                {
                    "dir".to_string()
                }
                "directory" | "dir" | "local" => "dir".to_string(),
                "" => "other".to_string(),
                o => o.to_string(),
            };
            inv.pools.push(Pool {
                id: s(&v, "id"),
                kind: if kind == "directory" {
                    "dir".into()
                } else {
                    kind
                },
                path: s(&v, "path"),
            });
        }
        let members = sqlx::query_scalar::<_, String>(
            "SELECT id FROM config_objects WHERE kind = 'cluster_node'",
        )
        .fetch_all(&mut c)
        .await
        .map_err(|e| e.to_string())?;
        if !members.is_empty() {
            // A joined cluster persists this host too. A peer-only registry also needs the local vote.
            let live = live_nodes(p);
            let margin = live
                .as_deref()
                .and_then(|nodes| quorum_margin(&members, nodes));
            inv.cluster = Some(Cluster {
                nodes: margin.map_or(members.len() as u32 + 1, |(count, _)| count),
                quorum_margin: margin.map(|(_, votes)| votes),
                ..Cluster::default()
            });
        }
        inv.bridges = bridges(p);
        inv.guests.extend(rt.list());
        Ok(inv)
    })
}

// The registry persists identity, not heartbeat transitions. Ask the running manager.
fn live_nodes(p: &Probe) -> Option<Vec<Value>> {
    if p.root() != Path::new("/") {
        return None;
    }
    // Plain HTTP/1.0 over the root-only admin socket: no login there, and no program to start.
    use std::io::{Read, Write};
    let mut sock = std::os::unix::net::UnixStream::connect("/run/horcrux-incus-admin.sock").ok()?;
    let limit = Some(std::time::Duration::from_secs(5));
    sock.set_read_timeout(limit).ok()?;
    sock.set_write_timeout(limit).ok()?;
    sock.write_all(
        b"GET /api/cluster/nodes HTTP/1.0\r\nHost: localhost\r\nAccept: application/json\r\n\r\n",
    )
    .ok()?;
    let mut raw = Vec::new();
    sock.take(4 << 20).read_to_end(&mut raw).ok()?;
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&raw[..split]).ok()?;
    if !head.starts_with("HTTP/1.0 200") && !head.starts_with("HTTP/1.1 200") {
        return None;
    }
    serde_json::from_slice(&raw[split + 4..]).ok()
}

fn quorum_margin(members: &[String], nodes: &[Value]) -> Option<(u32, i32)> {
    let mut remaining: std::collections::HashSet<_> = members.iter().map(String::as_str).collect();
    let mut total = 0;
    let mut peers = 0;
    let mut local = None;
    for n in nodes {
        let name = n["name"].as_str()?;
        let votes = match &n["caps"]["quorum_votes"] {
            Value::Null => 1,
            v => i32::try_from(v.as_u64()?).ok().filter(|v| *v <= 10)?,
        };
        total += votes;
        if n["is_local"].as_bool()? {
            if local.replace(name).is_some() {
                return None;
            }
            remaining.remove(name);
        } else {
            if !remaining.remove(name) {
                return None;
            }
            if n["status"] == "online" {
                peers += votes;
            }
        }
    }
    // check() requires >= 1: the first vote above half preserves a strict majority.
    (remaining.is_empty() && local.is_some()).then_some((nodes.len() as u32, peers - total / 2))
}

/// Linux bridges from sysfs with their physical ports and whether the host has an address on them.
pub fn bridges(p: &Probe) -> Vec<Bridge> {
    let routes = p.read("/proc/net/route").unwrap_or_default();
    let mut v = vec![];
    for n in p.list("/sys/class/net") {
        if !p.exists(&format!("/sys/class/net/{n}/bridge")) {
            continue;
        }
        let ports = p
            .list(&format!("/sys/class/net/{n}/brif"))
            .into_iter()
            .filter(|x| p.exists(&format!("/sys/class/net/{x}/device")))
            .collect();
        let host_ip = routes
            .lines()
            .skip(1)
            .any(|l| l.split_whitespace().next() == Some(n.as_str()));
        v.push(Bridge {
            name: n,
            ports,
            host_ip,
        });
    }
    v
}

/// Docker and Podman containers, as the runtimes list them (absent runtime = none).
fn host_containers() -> Vec<Guest> {
    let mut v = vec![];
    for rt in ["docker", "podman"] {
        let Ok(o) = std::process::Command::new(rt)
            .args([
                "ps",
                "-a",
                "--format",
                "{{.ID}}\t{{.Names}}\t{{.State}}\t{{.Ports}}",
            ])
            .output()
        else {
            continue;
        };
        if !o.status.success() {
            continue;
        }
        for l in String::from_utf8_lossy(&o.stdout).lines() {
            let f: Vec<&str> = l.split('\t').collect();
            if f.len() < 3 {
                continue;
            }
            let ports = f.get(3).copied().unwrap_or("");
            let host_ports = ports
                .split(',')
                .filter_map(|x| x.split("->").next()?.rsplit(':').next()?.parse().ok())
                .collect();
            v.push(Guest {
                id: f[0].into(),
                name: f[1].into(),
                kind: GuestKind::Container,
                runtime: rt.into(),
                running: f[2] == "running",
                nics: vec![],
                hostpci: vec![],
                usb: vec![],
                disks: vec![],
                snapshots: 0,
                host_ports,
                ha: false,
                memory_mb: 0,
            });
        }
    }
    v
}

/// The node database file, opened per call (the API keeps its own connections; sqlite serialises writers).
pub struct SqliteDb {
    pub path: std::path::PathBuf,
    pub probe: Probe,
    pub runtimes: Runtimes,
}

impl SqliteDb {
    async fn conn(&self, ro: bool) -> Result<sqlx::SqliteConnection, String> {
        let mut o = SqliteConnectOptions::new()
            .filename(&self.path)
            .read_only(ro)
            .create_if_missing(false)
            .busy_timeout(std::time::Duration::from_secs(30))
            .disable_statement_logging();
        if !ro {
            o = o.journal_mode(sqlx::sqlite::SqliteJournalMode::Wal);
        }
        o.connect()
            .await
            .map_err(|e| format!("open {}: {e}", self.path.display()))
    }
}

impl super::db::Db for SqliteDb {
    fn snapshot(&self, dst: &Path) -> Result<(), String> {
        let _ = std::fs::remove_file(dst);
        if let Some(d) = dst.parent() {
            std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
        }
        let q = format!(
            "VACUUM INTO '{}'",
            dst.display().to_string().replace('\'', "''")
        );
        blocking(move || async move {
            let mut c = self.conn(true).await?;
            sqlx::query(sqlx::AssertSqlSafe(q.to_string()))
                .execute(&mut c)
                .await
                .map_err(|e| format!("snapshot: {e}"))?;
            Ok(())
        })
    }
    fn nets(&self, vm: &str) -> Result<Value, String> {
        blocking(move || async move {
            let mut c = self.conn(true).await?;
            let r = sqlx::query("SELECT hardware FROM vms WHERE id = ?")
                .bind(vm)
                .fetch_optional(&mut c)
                .await
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("guest {vm} is gone"))?;
            let hw: Value = serde_json::from_str(&r.get::<String, _>(0)).unwrap_or(Value::Null);
            Ok(hw.get("nets").cloned().unwrap_or(Value::Array(vec![])))
        })
    }
    fn set_nets(&self, vm: &str, nets: &Value) -> Result<(), String> {
        blocking(move || async move {
            let mut c = self.conn(false).await?;
            let r = sqlx::query(
                "UPDATE vms SET hardware = json_set(hardware, '$.nets', json(?)) WHERE id = ?",
            )
            .bind(nets.to_string())
            .bind(vm)
            .execute(&mut c)
            .await
            .map_err(|e| e.to_string())?;
            if r.rows_affected() == 0 {
                return Err(format!("guest {vm} is gone"));
            }
            Ok(())
        })
    }
    fn guest_digest(&self) -> Result<String, String> {
        use sha2::{Digest, Sha256};
        blocking(move || async move {
            let mut c = self.conn(true).await?;
            let rows = sqlx::query("SELECT id, name, memory, cpus, disks FROM vms ORDER BY id")
                .fetch_all(&mut c)
                .await
                .map_err(|e| e.to_string())?;
            let mut h = Sha256::new();
            for r in rows {
                h.update(format!(
                    "{}|{}|{}|{}|{}\n",
                    r.get::<String, _>(0),
                    r.get::<String, _>(1),
                    r.get::<i64, _>(2),
                    r.get::<i64, _>(3),
                    r.get::<String, _>(4)
                ));
            }
            Ok(hex::encode(h.finalize()))
        })
    }
    fn inventory(&self) -> Result<Inventory, String> {
        from_db(&self.probe, &self.path, &self.runtimes)
    }
}

#[cfg(test)]
mod quorum_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn live_membership_and_local_vote() {
        let members = ["a", "b", "c"].map(String::from);
        let mut nodes = members
            .each_ref()
            .map(|name| json!({"name": name, "is_local": name == "a", "status":"online"}));
        assert_eq!(quorum_margin(&members, &nodes), Some((3, 1)));
        assert_eq!(quorum_margin(&members[1..], &nodes), Some((3, 1)));
        assert_eq!(quorum_margin(&members, &nodes[..2]), None);
        nodes[0]["caps"] = json!({"quorum_votes":2});
        assert_eq!(quorum_margin(&members, &nodes), Some((3, 0)));
        nodes[0]["caps"] = Value::Null;
        nodes[2]["status"] = json!("offline");
        assert_eq!(quorum_margin(&members, &nodes), Some((3, 0)));
    }
}
