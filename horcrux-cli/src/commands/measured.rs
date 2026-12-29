//! registry-order: 80
//! `horcrux measured`: TPM-sealed unlock and boot attestation (host-local, handled by horcrux-measured).

// This area's top-level `horcrux` commands (registered by build.rs, see commands/mod.rs).
#[derive(clap::Subcommand)]
pub enum Cmd {
    /// Occlumency measured boot: TPM-sealed unlock of an encrypted vault dataset, attestation of the boot (opt-in; docs/OCCLUMENCY-MEASURED.md)
    #[command(disable_help_flag = true)]
    Measured {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        args: Vec<String>,
    },
}

impl crate::commands::Area for Cmd {
    fn local(&self, output: &str) -> Option<anyhow::Result<()>> {
        let _ = output;
        match self {
            Cmd::Measured { args } => std::process::exit(horcrux_measured::cli::main_with(args.clone())),
        }
    }
    async fn run(self, _ctx: &mut crate::commands::Ctx<'_>) -> anyhow::Result<()> {
        unreachable!("handled by `local`, before the API client is built")
    }
}
