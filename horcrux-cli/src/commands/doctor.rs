//! `horcrux doctor`: the node's own network self-check, run locally (no login, no API).
//!
//! It hands over to `/usr/sbin/horcrux-netguard doctor` (package sys-apps/horcrux-netguard), which prints
//! PASS / FAIL / WARN per check with the exact fix, repairs with `--repair` and writes a support bundle with
//! `--bundle` (format: docs/SUPPORT-BUNDLE.md). It must work when the API is down, which is when it is needed.
use std::ffi::OsString;
use std::process::Command;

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
    let tool = tool_path();
    if !std::path::Path::new(&tool).exists() {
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
        std::env::set_var("HORCRUX_NETGUARD_TOOL", "/nonexistent/horcrux-netguard");
        assert_eq!(run(&[]), 2);
        std::env::remove_var("HORCRUX_NETGUARD_TOOL");
    }

    #[test]
    fn exit_status_of_the_tool_is_the_exit_status_of_doctor() {
        std::env::set_var("HORCRUX_NETGUARD_TOOL", "/bin/false");
        assert_eq!(run(&[]), 1);
        std::env::set_var("HORCRUX_NETGUARD_TOOL", "/bin/true");
        assert_eq!(run(&[]), 0);
        std::env::remove_var("HORCRUX_NETGUARD_TOOL");
    }
}
