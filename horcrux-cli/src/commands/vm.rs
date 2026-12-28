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
    /// Change a stopped VM's settings, or drop its passed-through PCI
    /// devices (`--remove-hostpci`) to recover a VM that a bad passthrough
    /// device keeps from booting.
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

pub async fn handle_vm_command(
    command: VmCommands,
    api: &ApiClient,
    output_format: &str,
) -> Result<()> {
    match command {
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
            let updated: VmConfig = api
                .put(
                    &format!("/api/vms/{}/config", id),
                    &serde_json::Value::Object(body),
                )
                .await?;
            let format = OutputFormat::from_str(output_format);
            output::print_single(&updated, format)?;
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
}
