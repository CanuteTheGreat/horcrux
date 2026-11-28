//! VM management commands
use crate::api::ApiClient;
use crate::output::{self, OutputFormat};
use crate::VmCommands;
use anyhow::Result;
use horcrux_common::VmConfig;
use serde::Serialize;
use tabled::Tabled;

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

        VmCommands::Start { id } => {
            let vm: VmConfig = api
                .post(&format!("/api/vms/{}/start", id), &serde_json::json!({}))
                .await?;
            output::print_started("VM", &vm.name);
        }

        VmCommands::Stop { id } => {
            let vm: VmConfig = api
                .post(&format!("/api/vms/{}/stop", id), &serde_json::json!({}))
                .await?;
            output::print_stopped("VM", &vm.name);
        }

        VmCommands::Restart { id } => {
            // Stop then start
            api.post::<VmConfig, _>(&format!("/api/vms/{}/stop", id), &serde_json::json!({}))
                .await?;
            output::print_info(&format!("VM {} stopped, restarting...", id));

            tokio::time::sleep(tokio::time::Duration::from_secs(2)).await;

            let vm: VmConfig = api
                .post(&format!("/api/vms/{}/start", id), &serde_json::json!({}))
                .await?;
            output::print_success(&format!("VM '{}' restarted", vm.name));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_row_shows_memory_in_mb() {
        let vm: VmConfig = serde_json::from_str(
            r#"{"id":"v","name":"v","hypervisor":"qemu","memory":128,"cpus":1,"disk_size":1,"status":"stopped"}"#,
        )
        .unwrap();
        assert_eq!(VmRow::from(vm).memory_mb, 128);
    }
}
