//! registry-order: 120
//! VM management commands
use crate::api::ApiClient;
use crate::output::{self, OutputFormat};
use anyhow::Result;
use horcrux_common::VmConfig;
use serde::Serialize;
use tabled::Tabled;

#[derive(clap::Subcommand)]
pub enum VmCommands {
    /// Show guest tools status or request an immediate attempt
    GuestTools {
        id: String,
        #[arg(long)]
        try_now: bool,
    },
    /// List all VMs
    List,
    /// Show VM details
    Show { id: String },
    /// Create a new VM
    Create {
        /// VM name
        #[arg(short, long)]
        name: String,
        /// Memory in MB
        #[arg(short, long)]
        memory: u64,
        /// Number of CPUs
        #[arg(short, long)]
        cpus: u32,
        /// Disk size in GB
        #[arg(short, long)]
        disk: u64,
        /// Storage pool (id) for the first disk: a directory, NFS, CIFS,
        /// GlusterFS or Ceph RBD pool (default: the node's VM storage)
        #[arg(short, long)]
        storage: Option<String>,
    },
    /// Add a new empty disk to a stopped VM
    AddDisk {
        id: String,
        /// Disk size in GB
        #[arg(long)]
        size_gb: u64,
        /// Storage pool (id); an RBD pool creates an RBD image
        #[arg(short, long)]
        storage: Option<String>,
    },
    /// Grow a VM disk (shrinking is refused)
    ResizeDisk {
        id: String,
        /// Disk index (0 = first disk)
        index: usize,
        /// New size in GB
        #[arg(long)]
        size_gb: u64,
    },
    /// Show or change a VM disk's I/O limits (applied live to a running VM)
    SetDiskLimits {
        id: String,
        /// Disk index (0 = first disk)
        index: usize,
        /// Read limit in MiB/s (0 = unlimited)
        #[arg(long)]
        read_mib: Option<u64>,
        /// Write limit in MiB/s (0 = unlimited)
        #[arg(long)]
        write_mib: Option<u64>,
        /// Read limit in operations/s (0 = unlimited)
        #[arg(long)]
        read_iops: Option<u64>,
        /// Write limit in operations/s (0 = unlimited)
        #[arg(long)]
        write_iops: Option<u64>,
        /// Remove every limit of the disk
        #[arg(long, conflicts_with_all = ["read_mib", "write_mib", "read_iops", "write_iops"])]
        clear: bool,
    },
    /// Start a VM
    Start {
        id: String,
        /// The VM has a saved state that no longer resumes (its disks changed
        /// since): set that state aside (kept, not deleted) and start the VM
        /// normally ("discard and start")
        #[arg(long)]
        discard_state: bool,
    },
    /// Stop a VM (cold: for a resumable alternative use `power save`)
    Stop { id: String },
    /// Clean shutdown: press the VM's power button and wait until it has
    /// really powered off (fails after the timeout, VM still running)
    Shutdown {
        id: String,
        /// Seconds to wait for the guest to power off
        #[arg(long, default_value_t = 60)]
        timeout: u64,
        /// Force it off if the guest ignores the power button
        #[arg(long)]
        force: bool,
    },
    /// Reboot a VM: clean shutdown, then start (a guest that ignores the
    /// power button is left running and the command fails; --force kills it)
    #[command(alias = "reboot")]
    Restart {
        id: String,
        /// Seconds to wait for the guest to power off
        #[arg(long, default_value_t = 60)]
        timeout: u64,
        /// Force it off if the guest ignores the power button
        #[arg(long)]
        force: bool,
    },
    /// Hard reset a running VM (the virtual reset button: no guest
    /// shutdown, memory and devices are reinitialised)
    Reset { id: String },
    /// Run a command inside a VM through the QEMU guest agent. Prints the
    /// command's stdout and stderr and exits with its exit status (124 when
    /// it did not finish in time, 128+N when killed by signal N).
    Exec {
        /// VM id
        id: String,
        /// Seconds to wait for the command (the node's default and maximum
        /// apply)
        #[arg(short, long)]
        timeout: Option<u64>,
        /// Add NAME=value to the command's environment (repeatable)
        #[arg(short, long = "env")]
        env: Vec<String>,
        /// Feed this file to the command's standard input (`-` = this
        /// process's standard input)
        #[arg(long)]
        stdin: Option<String>,
        /// Program and arguments, after `--`
        #[arg(last = true, required = true, num_args = 1..)]
        command: Vec<String>,
    },
    /// Delete a VM
    Delete { id: String },
    /// Change a VM's name, CPUs or memory, or drop its passed-through PCI
    /// devices (`--remove-hostpci`) to recover a VM that a bad passthrough
    /// device keeps from booting. A stopped VM takes the change at once. A
    /// running VM takes what its hypervisor can add while it runs (a name, more
    /// memory or CPUs when it was started with room for them); every other
    /// change is saved as pending and applies at the next start (stop the VM and
    /// start it again; a reboot from inside the guest does not count).
    /// `horcrux vm pending ID` lists what is waiting.
    Set {
        id: String,
        /// New name
        #[arg(long)]
        name: Option<String>,
        /// Number of CPUs
        #[arg(long)]
        cpus: Option<u32>,
        /// Memory in MB
        #[arg(long)]
        memory: Option<u64>,
        /// Remove ALL passed-through PCI / mediated devices from the VM
        #[arg(long)]
        remove_hostpci: bool,
    },
    /// List the changes of a running VM that wait for its next start, or
    /// take them back (`--revert FIELD`, `--revert-all`)
    Pending {
        id: String,
        /// Take back one waiting change (a field such as memory, cpus or
        /// hardware.balloon, as the list shows it)
        #[arg(long, conflicts_with = "revert_all")]
        revert: Option<String>,
        /// Take back every waiting change
        #[arg(long)]
        revert_all: bool,
    },
    /// Clone a VM from template
    Clone {
        /// Template ID
        template_id: String,
        /// New VM name
        #[arg(short, long)]
        name: String,
    },
}

// This area's top-level `horcrux` commands (registered by build.rs, see commands/mod.rs).
#[derive(clap::Subcommand)]
pub enum Cmd {
    /// Manage virtual machines
    Vm {
        #[command(subcommand)]
        command: VmCommands,
    },
}

impl crate::commands::Area for Cmd {
    async fn run(self, ctx: &mut crate::commands::Ctx<'_>) -> anyhow::Result<()> {
        match self {
            Cmd::Vm { command } => handle_vm_command(command, ctx.api, ctx.output).await,
        }
    }
}


/// A value of a VM setting as a short text (`null` = off).
fn show_value(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::Null => "off".to_string(),
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// The unit a field is counted in, for the lines below.
fn unit(field: &str) -> &'static str {
    match field {
        "memory" | "hardware.adv.max_memory_mb" => " MB",
        _ => "",
    }
}

/// What `vm set` tells after the server answered: per field, "applied now" or "saved as pending, applies at the
/// next start". `apply` is the `apply` part of the answer of `PUT /api/vms/:id/config` (null for a stopped VM,
/// which has nothing pending).
pub fn describe_apply(id: &str, apply: &serde_json::Value) -> Vec<String> {
    let mut out = Vec::new();
    let mut waiting = false;
    for f in apply["fields"].as_array().into_iter().flatten() {
        let name = f["field"].as_str().unwrap_or("?");
        let u = unit(name);
        let change = format!(
            "{} -> {}",
            show_value(&f["current"]) + u,
            show_value(&f["new"]) + u
        );
        match f["result"].as_str().unwrap_or("") {
            "applied" => out.push(format!("{name}: {change}, applied now")),
            "pending" => {
                waiting = true;
                out.push(format!(
                    "{name}: {change}, saved as pending: it applies at the next start of the VM"
                ));
            }
            "blocked" => out.push(format!("{name}: {change}, refused: {}", f["reason"].as_str().unwrap_or(""))),
            _ => {}
        }
    }
    if waiting {
        out.push(format!(
            "the VM is running: stop it and start it again to apply what is pending (a reboot from inside the guest does not count). \
             `horcrux vm pending {id}` lists it, `horcrux vm pending {id} --revert-all` takes it back"
        ));
    }
    out
}

/// `horcrux vm pending ID`: the answer of `GET /api/vms/:id/pending` in words.
pub fn describe_pending(id: &str, view: &serde_json::Value) -> Vec<String> {
    let list = view["pending"].as_array().cloned().unwrap_or_default();
    if list.is_empty() {
        return vec![format!("VM {id}: nothing is waiting for the next start")];
    }
    let mut out = vec![format!(
        "VM {id}: {} change(s) wait for the next start{}",
        list.len(),
        if view["running"].as_bool().unwrap_or(false) {
            " (stop the VM and start it again; a reboot from inside the guest does not count)"
        } else {
            ""
        }
    )];
    for e in &list {
        let name = e["field"].as_str().unwrap_or("?");
        let u = unit(name);
        out.push(format!(
            "  {name}: now {}, after the next start {}{}",
            show_value(&e["current"]) + u,
            show_value(&e["pending"]) + u,
            e["reason"]
                .as_str()
                .filter(|r| !r.is_empty())
                .map(|r| format!(" ({r})"))
                .unwrap_or_default()
        ));
    }
    out
}

#[derive(Tabled, Serialize)]
struct VmRow {
    id: String,
    name: String,
    status: String,
    cpus: u32,
    memory_mb: u64,
    architecture: String,
}

impl From<VmConfig> for VmRow {
    fn from(vm: VmConfig) -> Self {
        Self {
            id: vm.id,
            name: vm.name,
            status: format!("{:?}", vm.status),
            cpus: vm.cpus,
            // VmConfig.memory is already MB (it was divided by 1024*1024
            // again, so every VM showed 0).
            memory_mb: vm.memory,
            architecture: format!("{:?}", vm.architecture),
        }
    }
}

fn guest_tools_text(status: &serde_json::Value) -> Result<&str> {
    status["summary"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("Missing guest tools status"))
}

#[test]
fn guest_tools_uses_node_wording() {
    for text in ["Waiting for the guest · retrying automatically", "Installing the Horcrux guest tools (auto)...", "Guest tools installed · Windows (agent 1.2)", "Guest tools install failed: no space. Try now"] {
        assert_eq!(guest_tools_text(&serde_json::json!({"summary":text})).unwrap(), text);
    }
}

pub async fn handle_vm_command(
    command: VmCommands,
    api: &ApiClient,
    output_format: &str,
) -> Result<()> {
    match command {
        VmCommands::GuestTools { id, try_now } => {
            let path = format!("/api/vms/{}/console/guest-tools", urlencoding::encode(&id));
            let status: serde_json::Value = if try_now {
                api.post(&format!("/api/vms/{}/console/guest-tools/install", urlencoding::encode(&id)), &serde_json::json!({}))
                    .await?
            } else {
                api.get(&path).await?
            };
            match OutputFormat::from_str(output_format) {
                OutputFormat::Table => println!("{}", guest_tools_text(&status)?),
                format => output::print_single(&status, format)?,
            }
        }
        VmCommands::List => {
            let vms: Vec<VmConfig> = api.get("/api/vms").await?;
            let format = OutputFormat::from_str(output_format);
            let rows: Vec<VmRow> = vms.into_iter().map(VmRow::from).collect();
            output::print_output(rows, format)?;
        }

        VmCommands::Show { id } => {
            let vm: VmConfig = api.get(&format!("/api/vms/{}", id)).await?;
            let format = OutputFormat::from_str(output_format);
            output::print_single(&vm, format)?;
        }

        VmCommands::Create {
            name,
            memory,
            cpus,
            disk,
            storage,
        } => {
            use horcrux_common::{VmArchitecture, VmHypervisor, VmStatus};

            // A pool chosen for the first disk: the API places the image there
            // (file in a pool directory, or an RBD image on a Ceph pool).
            let first_disk: Vec<horcrux_common::VmDisk> = match storage {
                Some(pool) => vec![horcrux_common::VmDisk {
                    path: String::new(),
                    size_gb: disk,
                    disk_type: "virtio".to_string(),
                    cache: String::new(),
                    discard: false,
                    ssd: false,
                    iothread: false,
                    storage: Some(pool),
                    throttle: Default::default(),
                    pci_slot: None,
                    pci_bus: None,
                    luks_key_file: None,
                }],
                None => Vec::new(),
            };
            let vm_config = VmConfig {
                id: format!("vm-{}", chrono::Utc::now().timestamp()),
                name: name.clone(),
                hypervisor: VmHypervisor::Qemu,
                memory,
                cpus,
                disk_size: disk,
                architecture: VmArchitecture::X86_64,
                status: VmStatus::Stopped,
                disks: first_disk, // empty = the API populates it
                display: Default::default(),
                hardware: Default::default(),
            };

            let vm: VmConfig = api.post("/api/vms", &vm_config).await?;
            output::print_created("VM", &vm.name, &vm.id);
        }

        VmCommands::AddDisk {
            id,
            size_gb,
            storage,
        } => {
            let vm: VmConfig = api
                .post(
                    &format!("/api/vms/{}/disks", id),
                    &serde_json::json!({ "size_gb": size_gb, "storage": storage }),
                )
                .await?;
            output::print_success(&format!(
                "VM '{}' now has {} disk(s)",
                vm.name,
                vm.disks.len()
            ));
        }

        VmCommands::ResizeDisk { id, index, size_gb } => {
            api.put::<VmConfig, _>(
                &format!("/api/vms/{}/disks/{}", id, index),
                &serde_json::json!({ "size_gb": size_gb }),
            )
            .await?;
            output::print_success(&format!(
                "disk {} of VM {} resized to {} GB",
                index, id, size_gb
            ));
        }

        VmCommands::SetDiskLimits {
            id,
            index,
            read_mib,
            write_mib,
            read_iops,
            write_iops,
            clear,
        } => {
            let vm: VmConfig = api.get(&format!("/api/vms/{}", id)).await?;
            let cur = vm
                .disks
                .get(index)
                .map(|d| d.throttle)
                .ok_or_else(|| anyhow::anyhow!("VM {id} has no disk{index}"))?;
            let change = (read_mib, write_mib, read_iops, write_iops);
            if clear || change != (None, None, None, None) {
                let next = if clear {
                    Default::default()
                } else {
                    merge_throttle(cur, change)
                };
                let vm: VmConfig = api
                    .put(
                        &format!("/api/vms/{}/disks/{}", id, index),
                        &serde_json::json!({ "throttle": next }),
                    )
                    .await?;
                output::print_success(&format!(
                    "disk {} of VM {}: {}",
                    index,
                    id,
                    describe_throttle(&vm.disks[index].throttle)
                ));
            } else {
                println!("disk {}: {}", index, describe_throttle(&cur));
            }
        }

        VmCommands::Start { id, discard_state } => {
            let q = if discard_state {
                "?discard_state=true"
            } else {
                ""
            };
            let vm: VmConfig = api
                .post(
                    &format!("/api/vms/{}/start{}", id, q),
                    &serde_json::json!({}),
                )
                .await?;
            output::print_started("VM", &vm.name);
        }

        VmCommands::Stop { id } => {
            let vm: VmConfig = api
                .post(&format!("/api/vms/{}/stop", id), &serde_json::json!({}))
                .await?;
            output::print_stopped("VM", &vm.name);
            output::print_info(&format!(
                "tip: `horcrux power save vm {}` saves state instead of a cold stop — \
                 resumes where it left off next time, no boot (or disk passphrase) needed",
                id
            ));
        }

        VmCommands::Shutdown { id, timeout, force } => {
            // Returns only when the VM really is off (or says why not).
            let vm: VmConfig = api
                .post(
                    &format!("/api/vms/{}/shutdown", id),
                    &serde_json::json!({"timeout": timeout, "force_stop": force}),
                )
                .await?;
            output::print_stopped("VM", &vm.name);
        }

        VmCommands::Restart { id, timeout, force } => {
            // Clean shutdown, then start; no stop-then-start race.
            let vm: VmConfig = api
                .post(
                    &format!("/api/vms/{}/reboot", id),
                    &serde_json::json!({"timeout": timeout, "force_stop": force}),
                )
                .await?;
            output::print_success(&format!("VM '{}' rebooted", vm.name));
        }

        VmCommands::Reset { id } => {
            let vm: VmConfig = api
                .post(&format!("/api/vms/{}/reset", id), &serde_json::json!({}))
                .await?;
            output::print_success(&format!("VM '{}' reset", vm.name));
        }

        VmCommands::Exec {
            id,
            timeout,
            env,
            stdin,
            command,
        } => {
            let stdin = match stdin.as_deref() {
                None => None,
                Some("-") => {
                    let mut buf = Vec::new();
                    std::io::Read::read_to_end(&mut std::io::stdin(), &mut buf)?;
                    Some(buf)
                }
                Some(path) => Some(std::fs::read(path)?),
            };
            let body = exec_body(&command, &env, timeout, stdin.as_deref());
            let r: serde_json::Value = api
                .post(&format!("/api/vms/{}/guest-exec", id), &body)
                .await?;
            let code = exec_report(&r, output_format)?;
            if code != 0 {
                std::process::exit(code);
            }
        }

        VmCommands::Delete { id } => {
            use dialoguer::Confirm;

            let confirm = Confirm::new()
                .with_prompt(format!("Are you sure you want to delete VM {}?", id))
                .interact()?;

            if confirm {
                api.delete(&format!("/api/vms/{}", id)).await?;
                output::print_deleted("VM", &id);
            } else {
                output::print_info("Deletion cancelled");
            }
        }

        VmCommands::Set {
            id,
            name,
            cpus,
            memory,
            remove_hostpci,
        } => {
            // Start from the VM's current config so a targeted change (e.g.
            // dropping the passthrough) keeps everything else intact, then
            // send the update.
            let vm: VmConfig = api.get(&format!("/api/vms/{}", id)).await?;
            let mut body = serde_json::Map::new();
            if let Some(n) = name {
                body.insert("name".to_string(), serde_json::json!(n));
            }
            if let Some(c) = cpus {
                body.insert("cpus".to_string(), serde_json::json!(c));
            }
            if let Some(m) = memory {
                body.insert("memory".to_string(), serde_json::json!(m));
            }
            if remove_hostpci {
                let mut hardware = vm.hardware.clone();
                hardware.hostpci.clear();
                body.insert("hardware".to_string(), serde_json::to_value(&hardware)?);
            }
            if body.is_empty() {
                anyhow::bail!(
                    "nothing to change: pass --name, --cpus, --memory or --remove-hostpci"
                );
            }
            let answer: serde_json::Value = api
                .put(
                    &format!("/api/vms/{}/config", id),
                    &serde_json::Value::Object(body),
                )
                .await?;
            let format = OutputFormat::from_str(output_format);
            let updated: VmConfig = serde_json::from_value(answer.clone())?;
            output::print_single(&updated, format)?;
            if output_format == "table" {
                for line in describe_apply(&id, &answer["apply"]) {
                    output::print_info(&line);
                }
            }
        }

        VmCommands::Pending {
            id,
            revert,
            revert_all,
        } => {
            let path = format!("/api/vms/{}/pending", id);
            let view: serde_json::Value = if let Some(field) = revert {
                api.delete(&format!("{}/{}", path, urlencoding::encode(&field)))
                    .await?;
                api.get(&path).await?
            } else if revert_all {
                api.delete(&path).await?;
                api.get(&path).await?
            } else {
                api.get(&path).await?
            };
            if output_format != "table" {
                println!("{}", serde_json::to_string_pretty(&view)?);
            } else {
                for line in describe_pending(&id, &view) {
                    println!("{line}");
                }
            }
        }

        VmCommands::Clone { template_id, name } => {
            #[derive(serde::Serialize)]
            struct CloneRequest {
                name: String,
                target_storage: String,
            }

            let request = CloneRequest {
                name,
                target_storage: "local".to_string(),
            };

            #[derive(serde::Deserialize)]
            struct CloneResponse {
                new_vm_id: String,
            }

            let response: CloneResponse = api
                .post(&format!("/api/templates/{}/clone", template_id), &request)
                .await?;

            output::print_success(&format!(
                "VM cloned from template {}: {}",
                template_id, response.new_vm_id
            ));
        }
    }

    Ok(())
}

/// The request body of `POST /api/vms/:id/guest-exec` for a CLI invocation
/// (output always comes back base64, so binary output survives).
pub fn exec_body(
    command: &[String],
    env: &[String],
    timeout: Option<u64>,
    stdin: Option<&[u8]>,
) -> serde_json::Value {
    use base64::Engine as _;
    let mut b = serde_json::json!({
        "path": command[0],
        "args": &command[1..],
        "env": env,
        "encoding": "base64",
    });
    if let Some(t) = timeout {
        b["timeout_secs"] = t.into();
    }
    if let Some(s) = stdin {
        b["stdin_base64"] = base64::engine::general_purpose::STANDARD.encode(s).into();
    }
    b
}

/// The process exit status that stands for a guest command's result.
pub fn exec_exit_code(r: &serde_json::Value) -> i32 {
    if r["timed_out"].as_bool() == Some(true) {
        124
    } else if let Some(sig) = r["signal"].as_i64() {
        128 + sig as i32
    } else {
        r["exit_code"].as_i64().unwrap_or(1) as i32
    }
}

/// Print a guest command's output (raw on stdout/stderr; the whole answer
/// for `-o json|yaml`) and return the status to exit with.
fn exec_report(r: &serde_json::Value, output_format: &str) -> Result<i32> {
    use base64::Engine as _;
    use std::io::Write as _;
    let code = exec_exit_code(r);
    if output_format != "table" {
        println!("{}", serde_json::to_string_pretty(r)?);
        return Ok(code);
    }
    let dec = |k: &str| {
        base64::engine::general_purpose::STANDARD
            .decode(r[k].as_str().unwrap_or(""))
            .unwrap_or_default()
    };
    std::io::stdout().write_all(&dec("stdout"))?;
    std::io::stderr().write_all(&dec("stderr"))?;
    if r["timed_out"].as_bool() == Some(true) {
        eprintln!("timed out waiting for the command (it may still be running in the guest)");
    }
    Ok(code)
}

const MIB: u64 = 1024 * 1024;

/// The disk's current limits with the given changes applied
/// (`(read MiB/s, write MiB/s, read IOPS, write IOPS)`; 0 clears one).
fn merge_throttle(
    cur: horcrux_common::DiskThrottle,
    (read_mib, write_mib, read_iops, write_iops): (
        Option<u64>,
        Option<u64>,
        Option<u64>,
        Option<u64>,
    ),
) -> horcrux_common::DiskThrottle {
    let mib = |v: u64| v.saturating_mul(MIB);
    horcrux_common::DiskThrottle {
        bps_rd: read_mib.map(mib).or(cur.bps_rd),
        bps_wr: write_mib.map(mib).or(cur.bps_wr),
        iops_rd: read_iops.or(cur.iops_rd),
        iops_wr: write_iops.or(cur.iops_wr),
    }
    .normalized()
}

fn describe_throttle(t: &horcrux_common::DiskThrottle) -> String {
    if t.is_none() {
        return "no I/O limits".into();
    }
    let bps = |v: Option<u64>| match v {
        Some(v) if v % MIB == 0 => format!("{} MiB/s", v / MIB),
        Some(v) => format!("{v} B/s"),
        None => "unlimited".into(),
    };
    let ops = |v: Option<u64>| v.map_or("unlimited".into(), |v| format!("{v} IOPS"));
    format!(
        "read {} / {}, write {} / {}",
        bps(t.bps_rd),
        ops(t.iops_rd),
        bps(t.bps_wr),
        ops(t.iops_wr)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use horcrux_common::DiskThrottle;

    #[test]
    fn exec_body_carries_args_env_timeout_and_binary_stdin() {
        let cmd = vec!["/bin/sh".to_string(), "-c".into(), "cat".into()];
        let b = exec_body(&cmd, &["A=1".to_string()], Some(5), Some(&[0, 255]));
        assert_eq!(b["path"], "/bin/sh");
        assert_eq!(b["args"], serde_json::json!(["-c", "cat"]));
        assert_eq!(b["env"], serde_json::json!(["A=1"]));
        assert_eq!(b["timeout_secs"], 5);
        assert_eq!(b["encoding"], "base64");
        assert_eq!(b["stdin_base64"], "AP8=");
        let b = exec_body(&cmd[..1], &[], None, None);
        assert!(b.get("timeout_secs").is_none() && b.get("stdin_base64").is_none());
    }

    #[test]
    fn exec_exit_status_maps_exit_signal_and_timeout() {
        use serde_json::json;
        assert_eq!(exec_exit_code(&json!({"exit_code": 0})), 0);
        assert_eq!(exec_exit_code(&json!({"exit_code": 7})), 7);
        assert_eq!(
            exec_exit_code(&json!({"signal": 9, "exit_code": null})),
            137
        );
        assert_eq!(exec_exit_code(&json!({"timed_out": true})), 124);
        assert_eq!(exec_exit_code(&json!({})), 1);
    }

    #[test]
    fn list_row_shows_memory_in_mb() {
        let vm: VmConfig = serde_json::from_str(
            r#"{"id":"v","name":"v","hypervisor":"qemu","memory":128,"cpus":1,"disk_size":1,"status":"stopped"}"#,
        )
        .unwrap();
        assert_eq!(VmRow::from(vm).memory_mb, 128);
    }

    #[test]
    fn merge_keeps_unset_members_and_zero_clears() {
        let cur = DiskThrottle {
            bps_rd: Some(100 * MIB),
            iops_wr: Some(500),
            ..Default::default()
        };
        let n = merge_throttle(cur, (None, Some(40), None, Some(0)));
        assert_eq!(n.bps_rd, Some(104_857_600));
        assert_eq!(n.bps_wr, Some(41_943_040));
        assert_eq!(n.iops_wr, None);
        assert!(merge_throttle(n, (Some(0), Some(0), None, None)).is_none());
    }

    #[test]
    fn describe_is_readable() {
        assert_eq!(describe_throttle(&Default::default()), "no I/O limits");
        let t = DiskThrottle {
            bps_rd: Some(100 * MIB),
            bps_wr: Some(1000),
            iops_rd: Some(2000),
            iops_wr: None,
        };
        assert_eq!(
            describe_throttle(&t),
            "read 100 MiB/s / 2000 IOPS, write 1000 B/s / unlimited"
        );
    }

    fn field(name: &str, current: u64, new: u64, result: &str) -> serde_json::Value {
        serde_json::json!({"field": name, "current": current, "new": new,
            "mode": if result == "applied" { "live" } else { "restart" }, "reason": "", "result": result})
    }

    #[test]
    fn pending_memory_change_down_says_it_applies_at_the_next_start() {
        // a running VM, memory 4096 -> 2048: the server saves it as pending
        let apply = serde_json::json!({"fields": [field("memory", 4096, 2048, "pending")],
            "applied": [], "pending_restart": ["memory"]});
        let l = describe_apply("117", &apply);
        assert_eq!(
            l[0],
            "memory: 4096 MB -> 2048 MB, saved as pending: it applies at the next start of the VM"
        );
        assert!(l[1].contains("stop it and start it again"), "{l:?}");
        assert!(l[1].contains("horcrux vm pending 117 --revert-all"), "{l:?}");
        assert!(!l.join(" ").contains("stopped VM"), "{l:?}");
    }

    #[test]
    fn pending_memory_change_up_is_pending_too_when_the_vm_has_no_room_to_grow() {
        // memory 2048 -> 8192 on a VM started without max_memory_mb: restart mode
        let apply = serde_json::json!({"fields": [field("memory", 2048, 8192, "pending")]});
        let l = describe_apply("5", &apply);
        assert!(l[0].starts_with("memory: 2048 MB -> 8192 MB, saved as pending"), "{l:?}");
        assert_eq!(l.len(), 2);
    }

    #[test]
    fn memory_up_that_the_hypervisor_took_is_applied_now_and_nothing_waits() {
        let apply = serde_json::json!({"fields": [field("memory", 2048, 4096, "applied")]});
        let l = describe_apply("5", &apply);
        assert_eq!(l, vec!["memory: 2048 MB -> 4096 MB, applied now"]);
    }

    #[test]
    fn a_stopped_vm_has_no_apply_part_and_no_extra_lines() {
        assert!(describe_apply("5", &serde_json::Value::Null).is_empty());
    }

    #[test]
    fn the_pending_list_names_each_waiting_change() {
        let view = serde_json::json!({"running": true, "restart_required": true, "pending": [
            {"field": "memory", "current": 4096, "pending": 2048, "reason": "memory shrinks after a restart"},
            {"field": "hardware.balloon", "current": null, "pending": true, "reason": ""}]});
        let l = describe_pending("117", &view);
        assert!(l[0].contains("2 change(s) wait for the next start"), "{l:?}");
        assert!(l[1].contains("memory: now 4096 MB, after the next start 2048 MB (memory shrinks"), "{l:?}");
        assert!(l[2].contains("hardware.balloon: now off, after the next start true"), "{l:?}");
        let none = serde_json::json!({"running": true, "pending": [], "restart_required": false});
        assert_eq!(describe_pending("117", &none), vec!["VM 117: nothing is waiting for the next start"]);
    }
}
