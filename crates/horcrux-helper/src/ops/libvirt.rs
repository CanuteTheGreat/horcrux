//! libvirt: the one state change of the import cleanup, removing the definition of a domain that is shut off.

use super::{own, Ctx, OpError, OpResult};
use crate::proto::LibvirtName;

const URI: &str = "qemu:///system";

pub fn undefine(ctx: &Ctx, domain: &LibvirtName) -> OpResult {
    if ctx.enforce && !ctx.policy.libvirt_cleanup {
        return Err(OpError::refused(
            "libvirt_cleanup is off in the helper policy",
        ));
    }
    let tool = own::san_tool(ctx, "virsh");
    // the domain must be shut off: the helper looks itself, not the caller's word
    let state = own::run(&tool, &["-c", URI, "domstate", domain.as_str()])?;
    if state.trim() != "shut off" {
        return Err(OpError::refused(format!(
            "domain {} is not shut off ({})",
            domain.as_str(),
            state.trim()
        )));
    }
    let full = [
        "-c",
        URI,
        "undefine",
        domain.as_str(),
        "--keep-nvram",
        "--keep-tpm",
    ];
    if own::run(&tool, &full).is_err() {
        // older libvirt without --keep-tpm
        own::run(
            &tool,
            &["-c", URI, "undefine", domain.as_str(), "--keep-nvram"],
        )?;
    }
    Ok(serde_json::json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::Ctx;
    use crate::policy::Policy;
    use std::os::unix::fs::PermissionsExt;

    /// A fake `virsh` in `san_tool_dir` that logs its arguments and answers `domstate` with `state`.
    fn lab(state: &str, cleanup: bool) -> (tempfile::TempDir, Ctx, std::path::PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let log = d.path().join("virsh.log");
        let tool = d.path().join("virsh");
        std::fs::write(
            &tool,
            format!(
                "#!/bin/sh\necho \"$*\" >> {}\ncase \"$3\" in domstate) echo '{state}';; esac\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut p = Policy::builtin();
        p.libvirt_cleanup = cleanup;
        let mut ctx = Ctx::new(p);
        ctx.store.san_tool_dir = Some(d.path().to_path_buf());
        (d, ctx, log)
    }

    fn name(s: &str) -> LibvirtName {
        LibvirtName::new(s).unwrap()
    }

    #[test]
    fn a_domain_that_is_not_shut_off_is_refused_and_never_undefined() {
        let (_d, ctx, log) = lab("running", true);
        assert!(undefine(&ctx, &name("vm1")).is_err());
        let l = std::fs::read_to_string(&log).unwrap();
        assert!(l.contains("domstate vm1") && !l.contains("undefine"), "{l}");
    }

    #[test]
    fn with_the_policy_off_nothing_runs() {
        let (_d, ctx, log) = lab("shut off", false);
        assert!(undefine(&ctx, &name("vm1")).is_err());
        assert!(std::fs::read_to_string(&log).unwrap_or_default().is_empty());
    }

    #[test]
    fn a_shut_off_domain_is_undefined_with_the_fixed_flags() {
        let (_d, ctx, log) = lab("shut off", true);
        undefine(&ctx, &name("vm1")).unwrap();
        let l = std::fs::read_to_string(&log).unwrap();
        assert!(
            l.contains("-c qemu:///system undefine vm1 --keep-nvram --keep-tpm"),
            "{l}"
        );
    }

    #[test]
    fn names_that_could_be_options_or_paths_are_not_domain_names() {
        for bad in ["", "-x", "a/b", "a\nb"] {
            assert!(LibvirtName::new(bad).is_err(), "{bad:?}");
        }
        assert!(LibvirtName::new("win11-test").is_ok());
    }
}
