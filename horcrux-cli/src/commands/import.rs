//! registry-order: 240
//! Inspect, preview and import guests or disks.
use crate::api::ApiClient;
use horcrux_common::import_schema as schema;

use anyhow::{bail, Context, Result};
use clap::{Args, Subcommand};
use serde_json::{json, Map, Value};

// This area's top-level `horcrux` commands (registered by build.rs, see commands/mod.rs).
#[derive(clap::Subcommand)]
pub enum Cmd {
    /// Import Proxmox, OVA/OVF, ESXi, libvirt/KVM, Hyper-V or disk images
    Import {
        #[command(subcommand)]
        command: crate::commands::import::ImportCommands,
    },
}

impl crate::commands::Area for Cmd {
    async fn run(self, ctx: &mut crate::commands::Ctx<'_>) -> anyhow::Result<()> {
        match self {
            Cmd::Import { command } => execute(command, ctx.api, ctx.output).await,
        }
    }
}

#[derive(Subcommand)]
pub enum ImportCommands {
    /// Read an OVA or OVF appliance
    #[command(subcommand)]
    Ova(OvaCommands),
    /// Copy a VMware ESXi guest
    #[command(subcommand)]
    Esxi(EsxiCommands),
    /// Copy a libvirt/KVM domain
    #[command(subcommand)]
    Libvirt(LibvirtCommands),
    /// Read a Hyper-V export or VHDX disk
    #[command(subcommand, about=schema::HYPERV_DESCRIPTION)]
    Hyperv(DiskCommands),
    /// Convert qcow2, raw, VMDK, VHD or VHDX
    #[command(subcommand, about=schema::IMAGE_LABEL)]
    Image(DiskCommands),
    /// Proxmox VE VMs and containers (directory, SSH node, vzdump archive, or adopt in place)
    Proxmox {
        #[command(subcommand)]
        command: ProxmoxCommands,
    },
}

#[derive(Args, Clone)]
pub struct SourceArgs {
    /// Directory with the guest configs (qemu-server/, lxc/ or a copy of /etc/pve) and the volumes
    #[arg(long, conflicts_with_all = ["ssh", "vzdump", "adopt"])]
    pub dir: Option<String>,
    /// A Proxmox node over SSH ([user@]host), read only
    #[arg(long, conflicts_with_all = ["vzdump", "adopt"])]
    pub ssh: Option<String>,
    #[arg(long, requires = "ssh")]
    pub ssh_port: Option<u16>,
    /// SSH key file on the Horcrux node
    #[arg(long, requires = "ssh")]
    pub identity: Option<String>,
    /// A container vzdump archive
    #[arg(long, conflicts_with = "adopt")]
    pub vzdump: Option<String>,
    /// Adopt in place: the Proxmox root file system on this host's ZFS pool
    /// (mounted read only); its volumes become ZFS clones, nothing is copied
    #[arg(long, value_name = "PVE_ROOT")]
    pub adopt: Option<String>,
    /// Adopt: the snapshot the volumes are cloned from (name after @)
    #[arg(long, requires = "adopt")]
    pub snapshot: Option<String>,
    /// Adopt: dataset the clones go under (same pool)
    #[arg(long, requires = "adopt", value_name = "DATASET")]
    pub target: Option<String>,
    /// Adopt without a snapshot: rename the Proxmox datasets into place
    /// (the guests then write Proxmox's data; booting Proxmox again is no rollback)
    #[arg(long, requires = "adopt", help=schema::ALLOW_NO_SNAPSHOT_DESCRIPTION, default_value_t=schema::ALLOW_NO_SNAPSHOT_DEFAULT)]
    pub allow_no_snapshot: bool,
    /// Adopt: the Proxmox node (default: the root's hostname or the only node)
    #[arg(long, requires = "adopt")]
    pub node: Option<String>,
    /// Saved `qm showcmd` output (file or directory) for the QEMU diff
    #[arg(long, requires = "adopt")]
    pub showcmd: Option<String>,
    /// Where a Proxmox storage's volumes are now: STORAGE=zfs:DATASET or STORAGE=dir:PATH (repeat)
    #[arg(long = "storage-map", value_name = "ID=LOC")]
    pub storage_map: Vec<String>,
    /// Proxmox bridge -> Horcrux bridge: PVE=HX (repeat)
    #[arg(long = "bridge", value_name = "PVE=HX")]
    pub bridge: Vec<String>,
    /// Source block device of a container io limit: MAJ:MIN=/dev/... (repeat)
    #[arg(long = "io-device", value_name = "MAJ:MIN=PATH")]
    pub io_device: Vec<String>,
}

#[derive(Subcommand)]
pub enum ProxmoxCommands {
    /// List guests without importing
    List(SourceArgs),
    /// Review old files, remove only with --confirm
    Cleanup(Cleanup),
    /// What each guest becomes, every setting carried / changed / not carried, the QEMU command-line diff (read only)
    Plan {
        #[command(flatten)]
        source: SourceArgs,
        /// Only these Proxmox ids (repeat; default every guest)
        #[arg(long = "guest")]
        guest: Vec<u32>,
        /// Print every row and the QEMU diff
        #[arg(long)]
        details: bool,
    },
    /// Import guests (copies their data into Horcrux storage)
    Run {
        #[command(flatten)]
        source: SourceArgs,
        /// Proxmox ids to import (repeat)
        #[arg(long = "guest", required = true)]
        guest: Vec<u32>,
        /// Horcrux id for a guest: VMID=ID (repeat)
        #[arg(long = "id", value_name = "VMID=ID")]
        id: Vec<String>,
        /// Storage pool for VM disks (default: the VM storage directory)
        #[arg(long, help=schema::STORAGE_DESCRIPTION)]
        storage: Option<String>,
        /// Start the guests the source started at boot, in its start order
        #[arg(long, help=schema::START_ONBOOT_DESCRIPTION, default_value_t=schema::START_ONBOOT_DEFAULT)]
        start_onboot: bool,
        /// Return after starting the job
        #[arg(long)]
        no_wait: bool,
    },
    /// State of an import job
    Status { job: String },
}

fn pairs(items: &[String], what: &str) -> Result<Vec<(String, String)>> {
    items
        .iter()
        .map(|s| {
            s.split_once('=')
                .map(|(a, b)| (a.trim().to_string(), b.trim().to_string()))
                .filter(|(a, b)| !a.is_empty() && !b.is_empty())
                .with_context(|| format!("{what} {s:?}: expected A=B"))
        })
        .collect()
}

pub fn body(s: &SourceArgs) -> Result<Value> {
    let source = if let Some(d) = &s.dir {
        let mut m = Map::new();
        for (id, loc) in pairs(&s.storage_map, "--storage-map")? {
            let v = match loc.split_once(':') {
                Some(("zfs", ds)) => json!({ "zfs": ds }),
                Some(("dir", p)) => json!({ "dir": p }),
                _ => bail!("--storage-map {id}={loc}: use zfs:DATASET or dir:PATH"),
            };
            m.insert(id, v);
        }
        json!({"type": "dir", "path": d, "storage_map": m})
    } else if let Some(h) = &s.ssh {
        json!({"type": "ssh", "host": h, "port": s.ssh_port, "identity": s.identity})
    } else if let Some(f) = &s.vzdump {
        json!({"type": "vzdump", "path": f})
    } else if let Some(root) = &s.adopt {
        let Some(target) = &s.target else {
            bail!("--adopt needs --target DATASET (where the clones go, e.g. tank/horcrux/guests)");
        };
        if s.snapshot.is_none() && !s.allow_no_snapshot {
            bail!("--adopt needs --snapshot NAME (zfs snapshot -r <pool>/data@NAME once the guests are stopped), or --allow-no-snapshot");
        }
        let mut m = Map::new();
        for (id, loc) in pairs(&s.storage_map, "--storage-map")? {
            let ds = loc.strip_prefix("zfs:").unwrap_or(&loc).to_string();
            m.insert(id, Value::String(ds));
        }
        json!({
            "type": "adopt",
            "pve_root": root,
            "snapshot": s.snapshot,
            "target_parent_dataset": target,
            "storage_map": m,
            "allow_no_snapshot": s.allow_no_snapshot,
            "node": s.node,
            "showcmd": s.showcmd,
        })
    } else {
        bail!("give a source: --dir, --ssh, --vzdump or --adopt");
    };
    let to_map = |v: Vec<(String, String)>| -> Map<String, Value> {
        v.into_iter().map(|(a, b)| (a, Value::String(b))).collect()
    };
    Ok(json!({
        "source": source,
        "bridge_map": to_map(pairs(&s.bridge, "--bridge")?),
        "io_devices": to_map(pairs(&s.io_device, "--io-device")?),
    }))
}

fn print_plan(p: &Value, details: bool) {
    println!("{:<24} {:<24} {:<12} DETAILS", "SOURCE", "TARGET", "STATE");
    for g in p["guests"].as_array().cloned().unwrap_or_default() {
        let rows = g["rows"].as_array().cloned().unwrap_or_default();
        let n = |c: &str| rows.iter().filter(|r| r["carry"] == c).count();
        let state = if let Some(a) = g["imported_as"].as_str() {
            format!("already imported as {a}")
        } else if g["exists"].as_bool() == Some(true) {
            "a guest with this id exists (use --id)".into()
        } else if g["blockers"].as_array().is_some_and(|b| !b.is_empty()) {
            "BLOCKED".into()
        } else {
            "ready".into()
        };
        println!(
            "{:<24} {:<24} {:<12} {} {} · carried {} / changed {} / not carried {}",
            g["name"].as_str().unwrap_or(""),
            g["target_id"].as_str().unwrap_or(""),
            state,
            g["kind"].as_str().unwrap_or("?"),
            g["vmid"],
            n("carried"),
            n("changed"),
            n("not-carried")
        );
        for b in g["blockers"].as_array().cloned().unwrap_or_default() {
            println!("    blocker: {}", b.as_str().unwrap_or(""));
        }
        for v in g["adopt"].as_array().cloned().unwrap_or_default() {
            println!(
                "    adopt {:<10} {} -> {}{}",
                v["key"].as_str().unwrap_or(""),
                v["from_snapshot"]
                    .as_str()
                    .or(v["source_dataset"].as_str())
                    .unwrap_or(""),
                v["dataset"].as_str().unwrap_or(""),
                if v["kept"].as_bool() == Some(true) {
                    ""
                } else {
                    " (read, then dropped)"
                }
            );
        }
        if details {
            for r in &rows {
                println!(
                    "    {:<12} {:<11} {:<28} {}",
                    r["key"].as_str().unwrap_or(""),
                    r["carry"].as_str().unwrap_or(""),
                    r["horcrux"].as_str().unwrap_or(""),
                    r["note"].as_str().unwrap_or("")
                );
            }
            for d in g["qemu_diff"].as_array().cloned().unwrap_or_default() {
                if d["same"].as_bool() != Some(true) {
                    println!(
                        "    qemu {:<18} proxmox={} horcrux={} {}",
                        d["fact"].as_str().unwrap_or(""),
                        d["proxmox"].as_str().unwrap_or(""),
                        d["horcrux"].as_str().unwrap_or(""),
                        d["note"].as_str().unwrap_or("UNEXPLAINED")
                    );
                }
            }
        }
    }
}

fn print_job(j: &Value) {
    println!(
        "{:<24} {:<24} {:<12} {:.0}% {}",
        j["source"].as_str().unwrap_or("job"),
        j["id"].as_str().unwrap_or(""),
        j["state"].as_str().unwrap_or(""),
        j["percent"].as_f64().unwrap_or(0.0),
        j["message"].as_str().unwrap_or("")
    );
    for g in j["guests"].as_array().cloned().unwrap_or_default() {
        println!(
            "  {} {}: {} {}{}{}",
            g["kind"].as_str().unwrap_or(""),
            g["vmid"],
            g["state"].as_str().unwrap_or(""),
            g["id"]
                .as_str()
                .map(|i| format!("-> {i}"))
                .or_else(|| g["error"].as_str().map(String::from))
                .unwrap_or_default(),
            g["secs"]
                .as_f64()
                .map(|s| format!(" ({s:.1} s)"))
                .unwrap_or_default(),
            g["started_after_secs"]
                .as_f64()
                .map(|s| format!(", started at +{s:.1} s"))
                .unwrap_or_default()
        );
        for w in g["warnings"].as_array().cloned().unwrap_or_default() {
            println!("      note: {}", w.as_str().unwrap_or(""));
        }
    }
}

#[derive(Args)]
pub struct FileSource {
    /// Path on the node (or an OVF/OVA URL)
    #[arg(long,help=schema::SOURCE_DESCRIPTION)]
    source: String,
}
#[derive(Args)]
pub struct Connection {
    #[arg(long,help=schema::HOST_DESCRIPTION)]
    host: String,
    #[arg(long, help=schema::PORT_DESCRIPTION, value_parser=clap::value_parser!(u16).range(1..))]
    port: Option<u16>,
    #[arg(long,default_value=schema::USERNAME_DEFAULT,help=schema::USERNAME_DESCRIPTION)]
    username: String,
    /// Read the ESXi password here instead of prompting
    #[arg(long)]
    password_file: Option<std::path::PathBuf>,
    /// Allow an untrusted ESXi TLS certificate
    #[arg(long,default_value_t=!schema::VERIFY_TLS_DEFAULT)]
    insecure_esxi: bool,
}
impl Connection {
    fn body(self) -> Result<Value> {
        let password = match self.password_file {
            Some(path) => std::fs::read_to_string(&path)
                .with_context(|| format!("read --password-file {}", path.display()))?
                .trim_end_matches(['\r', '\n'])
                .to_owned(),
            None => rpassword::prompt_password("ESXi password: ")
                .context("use --password-file without a terminal")?,
        };
        if password.is_empty() {
            bail!("supply a non-empty ESXi password");
        }
        Ok(
            json!({"host":self.host,"port":self.port,"username":self.username,"password":password,"verify_tls":!self.insecure_esxi}),
        )
    }
}
#[derive(Args)]
pub struct EsxiTarget {
    #[command(flatten)]
    conn: Connection,
    #[arg(long, help=schema::DATASTORE_DESCRIPTION)]
    datastore: String,
    #[arg(long, help=schema::FOLDER_DESCRIPTION)]
    folder: String,
}
impl EsxiTarget {
    fn body(self) -> Result<Value> {
        let mut b = self.conn.body()?;
        b["datastore"] = json!(self.datastore);
        b["folder"] = json!(self.folder);
        Ok(b)
    }
}
#[derive(Args, serde::Serialize)]
pub struct Target {
    #[arg(long, help=schema::ID_DESCRIPTION)]
    id: Option<String>,
    #[arg(long, help=schema::NAME_DESCRIPTION)]
    name: Option<String>,
    #[arg(long, help=schema::STORAGE_DESCRIPTION)]
    storage: Option<String>,
    #[arg(long, help=schema::BRIDGE_DESCRIPTION)]
    bridge: Option<String>,
}
impl Target {
    fn apply(self, mut b: Value) -> Value {
        b.as_object_mut().unwrap().extend(
            serde_json::to_value(self)
                .unwrap()
                .as_object()
                .unwrap()
                .clone(),
        );
        b
    }
}
#[derive(Args)]
pub struct Cleanup {
    /// Imported VM id. Omit to list pending offers
    vm_id: Option<String>,
    /// Remove the source files shown by preview
    #[arg(long, requires = "vm_id")]
    confirm: bool,
    /// Accept a stale source that cannot be verified
    #[arg(long, requires = "confirm")]
    confirm_stale: bool,
}
#[derive(Subcommand)]
pub enum OvaCommands {
    /// Inspect one appliance
    List(FileSource),
    /// Preview hardware and warnings without importing
    Plan(FileSource),
    /// Create a VM and copy its disks
    Run {
        #[command(flatten)]
        file: FileSource,
        #[command(flatten)]
        target: Target,
    },
    /// Show the imported VM (run completes synchronously)
    Status { id: String },
    /// Review old files, remove only with --confirm
    Cleanup(Cleanup),
}
#[derive(Subcommand)]
pub enum EsxiCommands {
    /// List datastore folders
    List(Connection),
    /// Preview hardware and warnings without importing
    Plan(EsxiTarget),
    /// Copy a powered-off VM
    Run {
        #[command(flatten)]
        source: EsxiTarget,
        #[command(flatten)]
        target: Target,
    },
    /// Show the imported VM (run completes synchronously)
    Status { id: String },
}
#[derive(Subcommand)]
pub enum LibvirtCommands {
    /// List local domains or all nodes
    List {
        #[arg(long)]
        cluster: bool,
    },
    /// Preview hardware and warnings without importing
    Plan {
        #[arg(long, help=schema::DOMAIN_DESCRIPTION)]
        domain: String,
    },
    /// Copy a stopped domain
    Run {
        #[arg(long, help=schema::DOMAIN_DESCRIPTION)]
        domain: String,
        #[command(flatten)]
        target: Target,
        /// Accept losing keys in the original TPM
        #[arg(long, help=schema::ACCEPT_NEW_TPM_DESCRIPTION, default_value_t=schema::ACCEPT_NEW_TPM_DEFAULT)]
        accept_new_tpm: bool,
        #[arg(long)]
        no_wait: bool,
    },
    /// Show an import job
    Status { job: String },
    /// Review old files, remove only with --confirm
    Cleanup(Cleanup),
}
#[derive(Subcommand)]
pub enum DiskCommands {
    /// Inspect the disk or export on this node
    List(FileSource),
    /// Check format and size without replacing a disk
    Plan(FileSource),
    /// Replace disk zero of a stopped QEMU VM
    Run {
        #[command(flatten)]
        file: FileSource,
        #[arg(long, help=schema::ID_DESCRIPTION)]
        id: String,
        /// Required acknowledgement that disk zero will be overwritten
        #[arg(long, required = true)]
        replace_disk: bool,
    },
    /// Show the target VM (run completes synchronously)
    Status { id: String },
}

fn table(v: &Value) {
    println!("{:<24} {:<24} {:<12} DETAILS", "SOURCE", "TARGET", "STATE");
    let row = |a: &str, b: &str, c: &str, d: &str| println!("{a:<24} {b:<24} {c:<12} {d}");
    let s = |k: &str| v[k].as_str().unwrap_or("-");
    if let Some(ds) = v["domains"].as_array() {
        for d in ds {
            row(
                d["domain"].as_str().unwrap_or("-"),
                d["imported_as"].as_str().unwrap_or("-"),
                d["state"].as_str().unwrap_or("-"),
                d["problem"].as_str().unwrap_or(""),
            );
        }
    } else if let Some(groups) = v
        .as_array()
        .filter(|a| a.iter().all(|d| d["vms"].is_array()))
    {
        for g in groups {
            for vm in g["vms"].as_array().unwrap() {
                row(
                    g["name"].as_str().unwrap_or("-"),
                    vm["folder"].as_str().unwrap_or("-"),
                    "available",
                    vm["vmx"].as_str().unwrap_or(""),
                );
            }
        }
    } else if let Some(p) = v.get("plan") {
        row(
            p["name"].as_str().unwrap_or("-"),
            v["vm"]["id"].as_str().unwrap_or(s("id")),
            if v["vm"].is_object() {
                "done"
            } else {
                "preview"
            },
            &format!(
                "{} CPUs, {} MiB, {} disks",
                p["cpus"],
                p["memory_mb"],
                p["disks"].as_array().map_or(0, Vec::len)
            ),
        );
        for key in ["warnings", "tpm_blocker", "blockers", "disks", "nics"] {
            if !p[key].is_null() {
                println!("  {key}: {}", p[key]);
            }
        }
        if !v["warnings"].is_null() {
            println!("  warnings: {}", v["warnings"]);
        }
    } else if let Some(nodes) = v["nodes"].as_array() {
        for node in nodes {
            row(
                node["node"].as_str().unwrap_or("-"),
                "-",
                if node["available"] == true {
                    "available"
                } else {
                    "unavailable"
                },
                node["error"].as_str().unwrap_or(""),
            );
            table(node);
        }
    } else if let Some(job) = v["job"].as_str() {
        row("job", job, "started", "Use status with this job ID");
    } else if v.get("percent").is_some() {
        print_job(v);
        if let Some(result) = v.get("result").filter(|r| r.is_object()) {
            table(result);
        }
    } else if v["format"].is_string() {
        row(
            s("source"),
            "-",
            "preview",
            &format!("{} · {} bytes", s("format"), v["virtual_size"]),
        );
        println!("{}", s("warning"));
    } else if v["id"].is_string() {
        row(
            s("name"),
            s("id"),
            s("status"),
            &format!("{} CPUs, {} MiB", v["cpus"], v["memory"]),
        );
    } else {
        println!("{v:#}");
    }
}

async fn execute(command: ImportCommands, api: &ApiClient, format: &str) -> Result<()> {
    use ImportCommands::*;
    let hyperv = matches!(&command, Hyperv(_));
    let json_mode = format == "json";
    let mut wait = None;
    let mut details = None;
    let mut check_job = false;
    let v: Value = match command {
        Ova(OvaCommands::Cleanup(c))
        | Libvirt(LibvirtCommands::Cleanup(c))
        | Proxmox {
            command: ProxmoxCommands::Cleanup(c),
        } => {
            let path = match (&c.vm_id, c.confirm) {
                (None, _) => "/api/vms/import/cleanup/pending",
                (_, false) => "/api/vms/import/cleanup/preview",
                (_, true) => "/api/vms/import/cleanup",
            };
            api.post(
                path,
                &json!({"vm_id":c.vm_id,"confirm":c.confirm,"confirm_stale":c.confirm_stale}),
            )
            .await?
        }
        Ova(OvaCommands::Status { id })
        | Esxi(EsxiCommands::Status { id })
        | Image(DiskCommands::Status { id })
        | Hyperv(DiskCommands::Status { id }) => {
            api.get(&format!("/api/vms/{}", urlencoding::encode(&id)))
                .await?
        }
        Ova(OvaCommands::List(f) | OvaCommands::Plan(f)) => {
            api.post("/api/vms/import/ovf/preview", &json!({"source":f.source}))
                .await?
        }
        Ova(OvaCommands::Run { file, target }) => {
            api.post(
                "/api/vms/import/ovf",
                &target.apply(json!({"source":file.source})),
            )
            .await?
        }
        Esxi(EsxiCommands::List(c)) => api.post("/api/vms/import/esxi/list", &c.body()?).await?,
        Esxi(EsxiCommands::Plan(c)) => api.post("/api/vms/import/esxi/preview", &c.body()?).await?,
        Esxi(EsxiCommands::Run { source, target }) => {
            api.post("/api/vms/import/esxi", &target.apply(source.body()?))
                .await?
        }
        Libvirt(LibvirtCommands::List { cluster }) => {
            let list: Value = api
                .post(
                    if cluster {
                        "/api/vms/import/libvirt/list-cluster"
                    } else {
                        "/api/vms/import/libvirt/list"
                    },
                    &json!({}),
                )
                .await?;
            if list["available"] == false {
                bail!("install virsh on the node and enable libvirt");
            }
            list
        }
        Libvirt(LibvirtCommands::Plan { domain }) => {
            api.post("/api/vms/import/libvirt/preview", &json!({"domain":domain}))
                .await?
        }
        Libvirt(LibvirtCommands::Run {
            domain,
            target,
            no_wait,
            accept_new_tpm,
        }) => {
            if !no_wait {
                wait = Some("/api/vms/import/libvirt/status");
            }
            api.post(
                "/api/vms/import/libvirt",
                &target.apply(json!({"domain":domain,"accept_new_tpm":accept_new_tpm})),
            )
            .await?
        }
        Libvirt(LibvirtCommands::Status { job }) => {
            check_job = true;
            api.post("/api/vms/import/libvirt/status", &json!({"job":job}))
                .await?
        }
        Image(d) | Hyperv(d) => match d {
            DiskCommands::List(file) | DiskCommands::Plan(file) => {
                api.post(
                    "/api/vms/import/image/preview",
                    &json!({"source":file.source,"hyperv":hyperv}),
                )
                .await?
            }
            DiskCommands::Run { file, id, .. } => {
                api.post(
                    &format!("/api/vms/{}/import-disk", urlencoding::encode(&id)),
                    &json!({"source":file.source,"hyperv":hyperv}),
                )
                .await?
            }
            DiskCommands::Status { .. } => unreachable!(),
        },
        Proxmox {
            command: ProxmoxCommands::List(source),
        } => {
            details = Some(false);
            api.post("/api/import/proxmox/plan", &body(&source)?)
                .await?
        }
        Proxmox {
            command:
                ProxmoxCommands::Plan {
                    source,
                    guest,
                    details: full,
                },
        } => {
            let mut b = body(&source)?;
            b["guests"] = json!(guest);
            details = Some(full);
            api.post("/api/import/proxmox/plan", &b).await?
        }
        Proxmox {
            command:
                ProxmoxCommands::Run {
                    source,
                    guest,
                    id,
                    storage,
                    start_onboot,
                    no_wait,
                },
        } => {
            let mut b = body(&source)?;
            let mut ids = Map::new();
            for (k, v) in pairs(&id, "--id")? {
                k.parse::<u32>()
                    .context("use --id VMID=ID with a numeric VMID")?;
                ids.insert(k, Value::String(v));
            }
            b["guests"] = json!(guest);
            b["ids"] = Value::Object(ids);
            if let Some(s) = storage {
                b["storage"] = json!(s);
            }
            b["start_onboot"] = json!(start_onboot);
            if !no_wait {
                wait = Some("/api/import/proxmox/status");
            }
            api.post("/api/import/proxmox", &b).await?
        }
        Proxmox {
            command: ProxmoxCommands::Status { job },
        } => {
            check_job = true;
            api.post("/api/import/proxmox/status", &json!({"job":job}))
                .await?
        }
    };
    let v = if let Some(path) = wait {
        let job = v["job"]
            .as_str()
            .context("API did not return an import job id")?;
        if !json_mode {
            eprintln!("Import job {job} started");
        }
        check_job = true;
        loop {
            let mut j: Value = api
                .post(path, &json!({"job":job}))
                .await
                .with_context(|| format!("check import status for job {job}"))?;
            if j["state"] != "running" {
                j["id"] = json!(job);
                break j;
            }
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        }
    } else {
        v
    };
    if json_mode {
        println!("{v:#}");
    } else if let Some(full) = details {
        print_plan(&v, full);
    } else {
        table(&v);
    }
    if check_job && v["state"] != "done" && v["state"] != "running" {
        bail!(
            "import failed: {}",
            v["error"]
                .as_str()
                .or(v["message"].as_str())
                .unwrap_or("review the guest errors and retry")
        );
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_body() {
        let s = SourceArgs {
            dir: Some("/tank/pve".into()),
            ssh: None,
            ssh_port: None,
            identity: None,
            vzdump: None,
            adopt: None,
            snapshot: None,
            target: None,
            allow_no_snapshot: false,
            node: None,
            showcmd: None,
            storage_map: vec![
                "local-zfs=zfs:tank/pve/data".into(),
                "local=dir:/tank/vz".into(),
            ],
            bridge: vec!["vmbr0=br0".into()],
            io_device: vec!["259:0=/dev/nvme0n1".into()],
        };
        let b = body(&s).unwrap();
        assert_eq!(
            b["source"]["storage_map"]["local-zfs"]["zfs"],
            "tank/pve/data"
        );
        assert_eq!(b["source"]["storage_map"]["local"]["dir"], "/tank/vz");
        assert_eq!(b["bridge_map"]["vmbr0"], "br0");
        assert_eq!(b["io_devices"]["259:0"], "/dev/nvme0n1");
        let bad = SourceArgs {
            storage_map: vec!["x=nfs:y".into()],
            ..s.clone()
        };
        assert!(body(&bad).is_err());
        let none = SourceArgs {
            dir: None,
            ..s.clone()
        };
        assert!(body(&none).is_err());
        let adopt = SourceArgs {
            dir: None,
            adopt: Some("/mnt/pve-root".into()),
            snapshot: Some("hx-cutover".into()),
            target: Some("tank/horcrux".into()),
            storage_map: vec!["local-zfs=zfs:tank/data".into()],
            ..s.clone()
        };
        let b = body(&adopt).unwrap();
        assert_eq!(b["source"]["type"], "adopt");
        assert_eq!(b["source"]["pve_root"], "/mnt/pve-root");
        assert_eq!(b["source"]["snapshot"], "hx-cutover");
        assert_eq!(b["source"]["target_parent_dataset"], "tank/horcrux");
        assert_eq!(b["source"]["storage_map"]["local-zfs"], "tank/data");
        let nosnap = SourceArgs {
            snapshot: None,
            ..adopt.clone()
        };
        assert!(body(&nosnap).is_err());
        let waived = SourceArgs {
            allow_no_snapshot: true,
            ..nosnap
        };
        assert_eq!(body(&waived).unwrap()["source"]["allow_no_snapshot"], true);
        let notarget = SourceArgs {
            target: None,
            ..adopt
        };
        assert!(body(&notarget).is_err());
    }
}
