//! `horcrux` subcommands, one file per area.
//!
//! Every `*.rs` file in this directory is a module, and build.rs generates
//! (into OUT_DIR) the `mod` list and the `Commands` enum from them, so a new
//! command area is ONE new file here and no edit to this file or to main.rs.
//! A file is a command area when it defines
//!
//!   pub enum Cmd { ... }                  // #[derive(clap::Subcommand)]: its top-level commands
//!   impl crate::commands::Area for Cmd    // how they run
//!
//! and carries a line `//! registry-order: N` at the top of the file: areas
//! are listed in `--help` by N, then by file name (an area without the line
//! comes last). Adding a command to an existing area edits only its file.

use crate::api::ApiClient;
use anyhow::Result;

/// What a command needs once the API client exists.
pub struct Ctx<'a> {
    pub api: &'a ApiClient,
    pub output: &'a str,
    pub config: &'a mut crate::config::Config,
}

/// An area's commands (the `Cmd` enum of an area file).
#[allow(async_fn_in_trait)]
pub trait Area: Sized {
    /// Host-local commands run here, before any config or API client exists
    /// (they must work with the manager down); `None` = not one of those.
    fn local(&self, _output: &str) -> Option<Result<()>> {
        None
    }
    /// False for the commands that are about the login itself and so always
    /// use HTTPS, never the root-only local socket.
    fn uses_local_socket(&self) -> bool {
        true
    }
    async fn run(self, ctx: &mut Ctx<'_>) -> Result<()>;
}

include!(concat!(env!("OUT_DIR"), "/commands_registry.rs"));
