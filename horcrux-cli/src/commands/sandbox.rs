//! registry-order: 110
use crate::{api::ApiClient, output};
use anyhow::Result;
use clap::{Subcommand, ValueEnum};
use horcrux_common::{
    sandbox::{Launch, Network, Options, Session},
    VmConfig,
};

// This area's top-level `horcrux` commands (registered by build.rs, see commands/mod.rs).
#[derive(clap::Subcommand)]
pub enum Cmd {
    /// Launch and manage disposable desktops
    Sandbox {
        #[command(subcommand)]
        command: crate::commands::sandbox::SandboxCommands,
    },
}

impl crate::commands::Area for Cmd {
    async fn run(self, ctx: &mut crate::commands::Ctx<'_>) -> anyhow::Result<()> {
        match self {
            Cmd::Sandbox { command } => run(command, ctx.api, ctx.output).await,
        }
    }
}


#[derive(Clone, ValueEnum)]
pub enum NetworkMode {
    Off,
    InternetOnly,
    Full,
}

impl From<NetworkMode> for Network {
    fn from(mode: NetworkMode) -> Self {
        match mode {
            NetworkMode::Off => Self::Off,
            NetworkMode::InternetOnly => Self::InternetOnly,
            NetworkMode::Full => Self::Full,
        }
    }
}

#[derive(Subcommand)]
pub enum SandboxCommands {
    /// Launch a fresh Linux desktop.
    Start {
        #[arg(long)]
        preset: Option<String>,
        #[arg(long)]
        memory_mb: Option<u64>,
        #[arg(long)]
        cpus: Option<u32>,
        #[arg(long, value_enum)]
        network: Option<NetworkMode>,
        #[arg(long, value_parser = clap::value_parser!(bool))]
        clipboard: Option<bool>,
        #[arg(long)]
        share: Option<String>,
        #[arg(long)]
        time_limit_secs: Option<u64>,
        #[arg(long)]
        startup_command: Option<String>,
    },
    /// List your running sandboxes.
    List,
    /// Make a running sandbox a persistent VM.
    Keep { id: String },
    /// Stop and discard a sandbox.
    Stop { id: String },
}

pub async fn run(command: SandboxCommands, api: &ApiClient, format: &str) -> Result<()> {
    let format = output::OutputFormat::from_str(format);
    match command {
        SandboxCommands::Start {
            preset,
            memory_mb,
            cpus,
            network,
            clipboard,
            share,
            time_limit_secs,
            startup_command,
        } => {
            let req = Launch {
                preset,
                options: Options {
                    memory_mb,
                    cpus,
                    network: network.map(Into::into),
                    clipboard,
                    share,
                    time_limit_secs,
                    startup_command,
                },
            };
            let session: Session = api.post("/api/sandbox", &req).await?;
            if matches!(format, output::OutputFormat::Table) {
                println!(
                    "{} in {} ms ({})",
                    session.id,
                    session.start_ms,
                    if session.resumed {
                        "resumed"
                    } else {
                        "cold boot"
                    }
                );
                println!("{}{}", api.public_url(), session.console_url);
            } else {
                output::print_single(&session, format)?;
            }
        }
        SandboxCommands::List => {
            let sessions: Vec<Session> = api.get("/api/sandbox").await?;
            if matches!(format, output::OutputFormat::Table) {
                for session in sessions {
                    println!(
                        "{}  {}{}",
                        session.id,
                        api.public_url(),
                        session.console_url
                    );
                }
            } else {
                output::print_single(&sessions, format)?;
            }
        }
        SandboxCommands::Keep { id } => {
            let vm: VmConfig = api.post(&format!("/api/sandbox/{id}/keep"), &()).await?;
            output::print_single(&vm, format)?;
        }
        SandboxCommands::Stop { id } => {
            api.delete(&format!("/api/sandbox/{id}")).await?;
            output::print_success(&format!("Discarded sandbox {id}"));
        }
    }
    Ok(())
}
