//! registry-order: 40
//! `horcrux doctor`: the node's own network self-check, run locally (no login, no API).
//!
//! It hands over to `/usr/sbin/horcrux-netguard doctor` (package sys-apps/horcrux-netguard), which prints
//! PASS / FAIL / WARN per check with the exact fix, repairs with `--repair` and writes a support bundle with
//! `--bundle` (format: docs/SUPPORT-BUNDLE.md). It must work when the API is down, which is when it is needed.
use std::ffi::OsString;
use std::process::Command;

// This area's top-level `horcrux` commands (registered by build.rs, see commands/mod.rs).
#[derive(clap::Subcommand)]
pub enum Cmd {
    /// Check this node's management network and web UI (PASS/FAIL with the exact fix); --repair fixes it, --bundle writes a support bundle
    Doctor {
        /// Flags for the check: --repair, --bundle [DIR], --json
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

impl crate::commands::Area for Cmd {
    fn local(&self, output: &str) -> Option<anyhow::Result<()>> {
        let _ = output;
        match self {
            Cmd::Doctor { args } => std::process::exit(run(args)),
        }
    }
    async fn run(self, _ctx: &mut crate::commands::Ctx<'_>) -> anyhow::Result<()> {
        unreachable!("handled by `local`, before the API client is built")
    }
}


const DEFAULT_TOOL: &str = "/usr/sbin/horcrux-netguard";

/// The command that runs the check: the tool, `doctor`, then the user's flags untouched.
pub fn command(tool: &str, args: &[String]) -> Command {
    let mut c = Command::new(tool);
    c.arg("doctor").args(args);
    c
}

pub fn tool_path() -> OsString {
    std::env::var_os("HORCRUX_NETGUARD_TOOL").unwrap_or_else(|| DEFAULT_TOOL.into())
}

/// Runs the check and returns the exit status for `horcrux doctor` (0 healthy, 1 a check failed, 2 not available).
pub fn run(args: &[String]) -> i32 {
    run_tool(&tool_path(), args)
}

/// `run` with the tool named by the caller: the tests use this one, because the environment is shared by all test
/// threads (two tests that set HORCRUX_NETGUARD_TOOL at the same time read each other's value).
fn run_tool(tool: &std::ffi::OsStr, args: &[String]) -> i32 {
    if !std::path::Path::new(tool).exists() {
        eprintln!(
            "horcrux doctor needs the horcrux-netguard package. Install it with: emerge --ask sys-apps/horcrux-netguard"
        );
        return 2;
    }
    match command(&tool.to_string_lossy(), args).status() {
        Ok(s) => s.code().unwrap_or(1),
        Err(e) => {
            eprintln!(
                "horcrux doctor could not start {}: {e}",
                tool.to_string_lossy()
            );
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_are_passed_through_untouched() {
        let c = command(
            "/x/tool",
            &["--repair".into(), "--bundle".into(), "/root".into()],
        );
        let args: Vec<_> = c
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args, ["doctor", "--repair", "--bundle", "/root"]);
    }

    #[test]
    fn missing_tool_says_how_to_install_it_and_exits_2() {
        assert_eq!(run_tool("/nonexistent/horcrux-netguard".as_ref(), &[]), 2);
    }

    #[test]
    fn exit_status_of_the_tool_is_the_exit_status_of_doctor() {
        assert_eq!(run_tool("/bin/false".as_ref(), &[]), 1);
        assert_eq!(run_tool("/bin/true".as_ref(), &[]), 0);
    }
}
