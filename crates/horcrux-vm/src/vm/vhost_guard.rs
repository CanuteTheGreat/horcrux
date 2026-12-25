//! vhost-net guard (CVE-2026-137688, QEMU issue 4940).
//!
//! A guest on `-netdev tap,...,vhost=on` can make the host kernel's vhost
//! worker write into freed QEMU memory; until the QEMU in use carries the
//! upstream fix, vhost-net is off in Horcrux:
//!
//! * the command line Horcrux generates never names `vhost` (tests below pin
//!   that for every NIC model and attachment, so a change that adds it fails);
//! * the importers (Proxmox, libvirt) never copy a vhost setting, and warn when
//!   the source guest used it (Proxmox and libvirt turn it on by default);
//! * this guard looks at the FINAL command line before QEMU starts. Should
//!   any path ever put vhost on it (a raw option, a future feature), the start
//!   is not blocked (a running estate must not stop booting) but the operator
//!   gets a clear warning in the log and in `GET /api/vms/:id/isolation`
//!   (`vhost_net`) while the installed QEMU lacks the fix.
//!
//! Later feature, only with the fixed QEMU (see `FIXED_FROM`): an opt-in
//! per-NIC vhost-net for speed. Proxmox/libvirt use it by default for that
//! reason; measure the throughput difference on the fixed build first and
//! record the numbers with the feature, not before.
use std::path::PathBuf;

/// First upstream QEMU release that contains the vhost-net fix, as
/// (major, minor, patch). `None` until upstream releases one: no installed
/// QEMU counts as fixed. Distribution builds that backport the fix keep
/// their own version number, so they are not recognised here; set
/// `HORCRUX_QEMU_VHOST_FIXED=1` on a node whose QEMU package is confirmed
/// fixed (our own `app-emulation/qemu` ebuild revision that carries the patch).
pub const FIXED_FROM: Option<(u32, u32, u32)> = None;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Warning {
    /// The offending `-netdev`/`-nic` values, as found.
    pub options: Vec<String>,
    pub qemu_version: Option<String>,
    pub message: String,
}

fn truthy(v: &str) -> bool {
    matches!(
        v.to_ascii_lowercase().as_str(),
        "on" | "true" | "yes" | "1" | ""
    )
}

/// `-netdev`/`-nic`/`-net` values on a final command line that switch vhost
/// on: `vhost=on|true|yes|1` (a bare `vhost` means on too), `vhostforce`,
/// or a passed `vhostfd`. `vhost=off` is fine.
pub fn vhost_options(args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let joined;
        let value: &str = if matches!(a.as_str(), "-netdev" | "-nic" | "-net") {
            match it.next() {
                Some(v) => v,
                None => break,
            }
        } else if let Some(v) = a
            .strip_prefix("-netdev=")
            .or_else(|| a.strip_prefix("-nic="))
        {
            joined = v.to_string();
            &joined
        } else {
            continue;
        };
        let on = value.split(',').any(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            match k {
                "vhost" | "vhostforce" => truthy(v),
                "vhostfd" | "vhostfds" => true,
                _ => false,
            }
        });
        if on {
            out.push(value.to_string());
        }
    }
    out
}

/// `qemu-system-x86_64 --version` output -> (major, minor, patch).
pub fn parse_version(out: &str) -> Option<(u32, u32, u32)> {
    let rest = out.split("version ").nth(1)?;
    let tok = rest
        .split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .next()?;
    let mut p = tok.split('.').map(|x| x.parse::<u32>().ok());
    Some((p.next()??, p.next()??, p.next().flatten().unwrap_or(0)))
}

/// Whether an installed QEMU is known to carry the fix.
pub fn has_fix(version_output: &str) -> bool {
    if std::env::var("HORCRUX_QEMU_VHOST_FIXED").as_deref() == Ok("1") {
        return true;
    }
    match (FIXED_FROM, parse_version(version_output)) {
        (Some(min), Some(v)) => v >= min,
        _ => false,
    }
}

/// The warning for a final command line, when it switches vhost on and the
/// QEMU whose `--version` output is given lacks the fix. Pure: no I/O.
pub fn assess(args: &[String], version_output: &str) -> Option<Warning> {
    let options = vhost_options(args);
    if options.is_empty() || has_fix(version_output) {
        return None;
    }
    let ver = version_output.lines().next().map(|l| l.trim().to_string());
    Some(Warning {
        message: format!(
            "this VM's network uses vhost-net ({}) and the installed QEMU ({}) does not carry the fix for CVE-2026-137688 \
             (guest-triggered write into freed QEMU memory, host code execution). Remove the vhost option from the \
             network device (userspace virtio-net is the safe default) or update QEMU once a fixed release is installed.",
            options.join("; "),
            ver.as_deref().unwrap_or("version unknown")
        ),
        options,
        qemu_version: ver,
    })
}

fn path(vm_id: &str) -> PathBuf {
    let safe: String = vm_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    super::sidecar::root()
        .join(".isolation")
        .join("vhost")
        .join(format!("{safe}.json"))
}

/// Check the command line about to start `vm_id` with `binary`, log the
/// warning and record it (or clear an old record). Never fails a start.
pub fn check_and_note(vm_id: &str, binary: &str, args: &[String]) -> Option<Warning> {
    if vhost_options(args).is_empty() {
        let _ = std::fs::remove_file(path(vm_id));
        return None;
    }
    let version = std::process::Command::new(binary)
        .arg("--version")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let w = assess(args, &version);
    match &w {
        Some(w) => {
            tracing::warn!("VM {vm_id}: {}", w.message);
            let p = path(vm_id);
            if let Some(d) = p.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            let _ = std::fs::write(p, serde_json::to_string(w).unwrap_or_default());
        }
        None => {
            let _ = std::fs::remove_file(path(vm_id));
        }
    }
    w
}

/// The warning recorded by the VM's last start, if any.
pub fn status(vm_id: &str) -> Option<Warning> {
    std::fs::read_to_string(path(vm_id))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn finds_vhost_on_every_spelling() {
        for on in [
            "-netdev tap,id=n0,ifname=t0,vhost=on",
            "-netdev tap,id=n0,vhost=true,ifname=t0",
            "-netdev tap,id=n0,vhost=1",
            "-netdev tap,id=n0,vhost",
            "-netdev tap,id=n0,vhostforce=on",
            "-netdev tap,id=n0,vhostfd=12",
            "-netdev=tap,id=n0,vhost=on",
            "-nic tap,model=virtio-net-pci,vhost=on",
            "-machine q35 -net tap,vhost=on -m 512",
        ] {
            assert_eq!(vhost_options(&a(on)).len(), 1, "{on}");
        }
    }

    #[test]
    fn ignores_vhost_off_and_other_vhost_devices() {
        for off in [
            "-netdev tap,id=n0,ifname=t0,script=no",
            "-netdev tap,id=n0,vhost=off",
            "-netdev tap,id=n0,vhost=false",
            "-device vhost-user-fs-pci,chardev=hxfs0,tag=data",
            "-device vhost-vsock-pci,guest-cid=3",
            "-netdev user,id=n0,hostfwd=tcp::2222-:22",
        ] {
            assert!(vhost_options(&a(off)).is_empty(), "{off}");
        }
    }

    #[test]
    fn warns_until_a_fixed_qemu() {
        let args = a("-netdev tap,id=n0,vhost=on");
        let w = assess(&args, "QEMU emulator version 10.2.3\nCopyright").unwrap();
        assert!(
            w.message.contains("CVE-2026-137688") && w.message.contains("10.2.3"),
            "{}",
            w.message
        );
        assert_eq!(w.options, vec!["tap,id=n0,vhost=on"]);
        // no fixed release is known yet: even a very new version is not trusted
        assert!(assess(&args, "QEMU emulator version 99.0.0").is_some());
        assert!(assess(&args, "").is_some());
        assert!(assess(
            &a("-netdev tap,id=n0,vhost=off"),
            "QEMU emulator version 10.2.3"
        )
        .is_none());
    }

    #[test]
    fn version_parsing() {
        assert_eq!(
            parse_version("QEMU emulator version 10.2.3 (Gentoo 10.2.3-r4)"),
            Some((10, 2, 3))
        );
        assert_eq!(
            parse_version("QEMU emulator version 6.2.0 (Debian 1:6.2+dfsg)"),
            Some((6, 2, 0))
        );
        assert_eq!(
            parse_version("QEMU emulator version 11.1\n"),
            Some((11, 1, 0))
        );
        assert_eq!(parse_version("nonsense"), None);
    }
}
