//! registry-order: 320
//! `horcrux completions`: shell completion scripts.

// This area's top-level `horcrux` commands (registered by build.rs, see commands/mod.rs).
#[derive(clap::Subcommand)]
pub enum Cmd {
    /// Generate shell completions
    Completions {
        /// Shell type
        #[arg(value_enum)]
        shell: clap_complete::Shell,
    },
}

impl crate::commands::Area for Cmd {
    async fn run(self, _ctx: &mut crate::commands::Ctx<'_>) -> anyhow::Result<()> {
        match self {
            Cmd::Completions { shell } => {
                generate_completions(shell);
                Ok(())
            },
        }
    }
}


/// Generate shell completions
fn generate_completions(shell: clap_complete::Shell) {
    use clap_complete::generate;
    use std::io;

    // The tree people see (new names; the old names are hidden, so they are not
    // offered but still work), registered for the command people type.
    let mut cmd = crate::layout::tree();
    generate(shell, &mut cmd, "horcrux", &mut io::stdout());
}
