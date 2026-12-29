//! registry-order: 260
//! VM snapshot management commands
use crate::api::ApiClient;
use crate::output::{self, format_bytes, OutputFormat};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use tabled::Tabled;

#[derive(clap::Subcommand)]
pub enum SnapshotCommands {
    /// List snapshots for a VM
    List {
        /// VM ID
        vm_id: String,
    },
    /// Show snapshot details
    Show {
        /// VM ID
        vm_id: String,
        /// Snapshot ID
        snapshot_id: String,
    },
    /// Create a snapshot
    Create {
        /// VM ID
        vm_id: String,
        /// Snapshot name
        #[arg(short, long)]
        name: String,
        /// Description
        #[arg(short, long)]
        description: Option<String>,
        /// Include memory (for running VMs)
        #[arg(short = 'm', long)]
        include_memory: bool,
    },
    /// Restore a snapshot
    Restore {
        /// VM ID
        vm_id: String,
        /// Snapshot ID
        snapshot_id: String,
    },
    /// Delete a snapshot
    Delete {
        /// VM ID
        vm_id: String,
        /// Snapshot ID
        snapshot_id: String,
    },
    /// Show snapshot tree
    Tree {
        /// VM ID
        vm_id: String,
    },
}

// This area's top-level `horcrux` commands (registered by build.rs, see commands/mod.rs).
#[derive(clap::Subcommand)]
pub enum Cmd {
    /// Manage VM snapshots
    Snapshot {
        #[command(subcommand)]
        command: SnapshotCommands,
    },
}

impl crate::commands::Area for Cmd {
    async fn run(self, ctx: &mut crate::commands::Ctx<'_>) -> anyhow::Result<()> {
        match self {
            Cmd::Snapshot { command } => handle_snapshot_command(command, ctx.api, ctx.output).await,
        }
    }
}


#[derive(Debug, Serialize, Deserialize)]
pub struct Snapshot {
    pub id: String,
    pub vm_id: String,
    pub name: String,
    pub description: Option<String>,
    pub created_at: String,
    pub size_bytes: u64,
    pub include_memory: bool,
    pub parent_snapshot: Option<String>,
}

#[derive(Tabled, Serialize)]
struct SnapshotRow {
    id: String,
    name: String,
    created_at: String,
    size: String,
    memory: String,
}

impl From<Snapshot> for SnapshotRow {
    fn from(s: Snapshot) -> Self {
        Self {
            id: s.id,
            name: s.name,
            created_at: s.created_at,
            size: format_bytes(s.size_bytes),
            memory: if s.include_memory { "Yes" } else { "No" }.to_string(),
        }
    }
}

pub async fn handle_snapshot_command(
    command: SnapshotCommands,
    api: &ApiClient,
    output_format: &str,
) -> Result<()> {
    match command {
        SnapshotCommands::List { vm_id } => {
            let snapshots: Vec<Snapshot> =
                api.get(&format!("/api/vms/{}/snapshots", vm_id)).await?;
            let format = OutputFormat::from_str(output_format);
            let rows: Vec<SnapshotRow> = snapshots.into_iter().map(SnapshotRow::from).collect();
            output::print_output(rows, format)?;
        }

        SnapshotCommands::Show { vm_id, snapshot_id } => {
            let snapshot: Snapshot = api
                .get(&format!("/api/vms/{}/snapshots/{}", vm_id, snapshot_id))
                .await?;
            let format = OutputFormat::from_str(output_format);
            output::print_single(&snapshot, format)?;
        }

        SnapshotCommands::Create {
            vm_id,
            name,
            description,
            include_memory,
        } => {
            #[derive(Serialize)]
            struct CreateRequest {
                name: String,
                description: Option<String>,
                include_memory: bool,
            }

            let request = CreateRequest {
                name: name.clone(),
                description,
                include_memory,
            };

            use indicatif::{ProgressBar, ProgressStyle};
            let spinner = ProgressBar::new_spinner();
            spinner.set_style(
                ProgressStyle::default_spinner()
                    .template("{spinner:.green} {msg}")
                    .unwrap(),
            );
            spinner.set_message(format!("Creating snapshot '{}'...", name));
            spinner.enable_steady_tick(std::time::Duration::from_millis(100));

            let snapshot: Snapshot = api
                .post(&format!("/api/vms/{}/snapshots", vm_id), &request)
                .await?;

            spinner.finish_and_clear();
            output::print_created("Snapshot", &snapshot.name, &snapshot.id);
        }

        SnapshotCommands::Restore { vm_id, snapshot_id } => {
            use dialoguer::Confirm;

            let confirm = Confirm::new()
                .with_prompt(format!(
                    "Are you sure you want to restore VM {} to snapshot {}? Current state will be lost.",
                    vm_id, snapshot_id
                ))
                .interact()?;

            if !confirm {
                output::print_info("Restore cancelled");
                return Ok(());
            }

            use indicatif::{ProgressBar, ProgressStyle};
            let spinner = ProgressBar::new_spinner();
            spinner.set_style(
                ProgressStyle::default_spinner()
                    .template("{spinner:.green} {msg}")
                    .unwrap(),
            );
            spinner.set_message("Restoring snapshot...");
            spinner.enable_steady_tick(std::time::Duration::from_millis(100));

            api.post::<serde_json::Value, _>(
                &format!("/api/vms/{}/snapshots/{}/restore", vm_id, snapshot_id),
                &serde_json::json!({}),
            )
            .await?;

            spinner.finish_with_message("Snapshot restored successfully");
        }

        SnapshotCommands::Delete { vm_id, snapshot_id } => {
            use dialoguer::Confirm;

            let confirm = Confirm::new()
                .with_prompt(format!(
                    "Are you sure you want to delete snapshot {}?",
                    snapshot_id
                ))
                .interact()?;

            if confirm {
                api.delete(&format!("/api/vms/{}/snapshots/{}", vm_id, snapshot_id))
                    .await?;
                output::print_deleted("Snapshot", &snapshot_id);
            } else {
                output::print_info("Deletion cancelled");
            }
        }

        SnapshotCommands::Tree { vm_id } => {
            let snapshots: Vec<Snapshot> =
                api.get(&format!("/api/vms/{}/snapshots", vm_id)).await?;

            if snapshots.is_empty() {
                output::print_info("No snapshots found for this VM");
                return Ok(());
            }

            // Build a simple tree representation
            println!("Snapshot Tree for VM {}:", vm_id);
            println!();

            // Find root snapshots (no parent)
            let roots: Vec<&Snapshot> = snapshots
                .iter()
                .filter(|s| s.parent_snapshot.is_none())
                .collect();

            fn print_snapshot_tree(
                snapshot: &Snapshot,
                all_snapshots: &[Snapshot],
                prefix: &str,
                is_last: bool,
            ) {
                let connector = if is_last { "└── " } else { "├── " };
                println!(
                    "{}{}{} ({}) - {} MB",
                    prefix,
                    connector,
                    snapshot.name,
                    snapshot.id,
                    snapshot.size_bytes / 1024 / 1024
                );

                // Find children
                let children: Vec<&Snapshot> = all_snapshots
                    .iter()
                    .filter(|s| s.parent_snapshot.as_ref() == Some(&snapshot.id))
                    .collect();

                let new_prefix = format!("{}{}   ", prefix, if is_last { " " } else { "│" });
                for (i, child) in children.iter().enumerate() {
                    let is_last_child = i == children.len() - 1;
                    print_snapshot_tree(child, all_snapshots, &new_prefix, is_last_child);
                }
            }

            for (i, root) in roots.iter().enumerate() {
                let is_last = i == roots.len() - 1;
                print_snapshot_tree(root, &snapshots, "", is_last);
            }
        }
    }

    Ok(())
}
