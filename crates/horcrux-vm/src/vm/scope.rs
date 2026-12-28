//! Every process a VM needs (QEMU, its swtpm, virtiofsd) runs in a cgroup of its own, outside the one of `horcrux-api`.
//!
//! Without this a guest lives in the manager's cgroup (`0::/openrc.horcrux-api` on OpenRC, the service cgroup on systemd): stopping or
//! restarting the manager (a package upgrade, autoupdate) could end every running VM, and an encrypted guest that needs a console passphrase
//! would not come back by itself. The manager only ever *adopts* running guests (pidfile + QMP socket), so a restart must leave them alone.
//!
//! * systemd: a transient scope per process (`systemd-run --scope`), in `horcrux-vms.slice`: `horcrux-vm-<id>-<role>.scope`.
//! * OpenRC (any cgroup v2 host without systemd): the child moves itself into `/sys/fs/cgroup/horcrux-vms/<id>` before it execs, so QEMU
//!   and everything it starts are born there.
//! * Neither available (cgroup v1, a container): unchanged behaviour, nothing breaks.
use std::ffi::{CString, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use tokio::process::Command;

/// Root of the per-VM cgroups on a non-systemd host (cgroup v2).
pub const CGROUP_DIR: &str = "horcrux-vms";
/// The slice the transient scopes live in on a systemd host.
pub const SLICE: &str = "horcrux-vms.slice";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    /// `systemd-run --scope` wrapper.
    Systemd,
    /// Move into a directory below this one (the `horcrux-vms` root under the mounted cgroup2 hierarchy).
    Cgroup2(PathBuf),
    None,
}

fn in_path(bin: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(bin).is_file()))
        .unwrap_or(false)
}

/// Pure decision: what a host with these properties gets.
pub fn mode_for(systemd_running: bool, has_systemd_run: bool, cgroup2_root: Option<&Path>) -> Mode {
    if systemd_running && has_systemd_run {
        Mode::Systemd
    } else if let Some(r) = cgroup2_root {
        Mode::Cgroup2(r.join(CGROUP_DIR))
    } else {
        Mode::None
    }
}

/// The mode of this host (tests pin it through `HORCRUX_VM_SCOPE`: `systemd`, `cgroup:<dir>`, `none`).
pub fn detect() -> Mode {
    if let Ok(v) = std::env::var("HORCRUX_VM_SCOPE") {
        return match v.as_str() {
            "systemd" => Mode::Systemd,
            "none" => Mode::None,
            c => c
                .strip_prefix("cgroup:")
                .map(|d| Mode::Cgroup2(PathBuf::from(d)))
                .unwrap_or(Mode::None),
        };
    }
    let root = Path::new("/sys/fs/cgroup");
    let v2 = root.join("cgroup.controllers").exists();
    mode_for(
        Path::new("/run/systemd/system").is_dir(),
        in_path("systemd-run"),
        v2.then_some(root),
    )
}

/// `[A-Za-z0-9_.-]` only: VM ids are validated elsewhere, this is a second line of defence for unit and directory names.
pub fn safe(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The command that starts `program` for VM `vm_id` (`role`: qemu, swtpm, virtiofsd0...) outside the manager's cgroup. Add the program's
/// arguments to the returned command as usual.
pub fn command(vm_id: &str, role: &str, program: impl AsRef<OsStr>) -> Command {
    command_in(&detect(), vm_id, role, program)
}

/// The name a VM's scope or cgroup directory is given. A DISPOSABLE domain must not leave its id in the system log (the journal records
/// every unit start and stop), so its unit gets a name that only this process can map back to it: a hash of the id with a salt that
/// is made once per process. (Everything else, and every other VM, keeps `<id>`.)
fn unit_id(vm_id: &str) -> (String, bool) {
    use sha2::{Digest, Sha256};
    use std::sync::OnceLock;
    if !horcrux_common::redact::contains(vm_id) {
        return (safe(vm_id), false);
    }
    static SALT: OnceLock<[u8; 16]> = OnceLock::new();
    let salt = SALT.get_or_init(|| {
        let mut b = [0u8; 16];
        if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
            let _ = std::io::Read::read_exact(&mut f, &mut b);
        }
        b
    });
    let mut h = Sha256::new();
    h.update(salt);
    h.update(vm_id.as_bytes());
    (format!("x{}", &hex::encode(h.finalize())[..12]), true)
}

pub fn command_in(mode: &Mode, vm_id: &str, role: &str, program: impl AsRef<OsStr>) -> Command {
    let (id, opaque) = unit_id(vm_id);
    match mode {
        Mode::Systemd => {
            let mut c = Command::new("systemd-run");
            c.args([
                "--scope",
                "--quiet",
                "--collect",
                &format!("--slice={SLICE}"),
                &format!("--unit=horcrux-vm-{id}-{role}"),
                &if opaque {
                    format!("--description=Horcrux VM (disposable, {role})")
                } else {
                    format!("--description=Horcrux VM {id} ({role})")
                },
                "--",
            ])
            .arg(program);
            c
        }
        Mode::Cgroup2(root) => {
            let mut c = Command::new(program);
            let dir = root.join(&id);
            // a failure here only costs the isolation, never the VM start
            if std::fs::create_dir_all(&dir).is_ok() {
                if let Ok(procs) = CString::new(dir.join("cgroup.procs").as_os_str().as_bytes()) {
                    // SAFETY: between fork and exec only open/write/close (async-signal-safe) on a path prepared before the fork run;
                    // "0" moves the calling process into the cgroup; every failure is ignored.
                    unsafe {
                        c.pre_exec(move || {
                            let fd = nix::libc::open(
                                procs.as_ptr(),
                                nix::libc::O_WRONLY | nix::libc::O_CLOEXEC,
                            );
                            if fd >= 0 {
                                let _ = nix::libc::write(fd, b"0".as_ptr().cast(), 1);
                                let _ = nix::libc::close(fd);
                            }
                            Ok(())
                        });
                    }
                }
            }
            c
        }
        Mode::None => Command::new(program),
    }
}

/// The cgroup path (`/proc/<pid>/cgroup`, the `0::` line) of a process.
pub fn cgroup_of(pid: u32) -> Option<String> {
    std::fs::read_to_string(format!("/proc/{pid}/cgroup"))
        .ok()?
        .lines()
        .find_map(|l| l.strip_prefix("0::").map(str::to_string))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_prefers_systemd_then_cgroup2_then_nothing() {
        let r = Path::new("/sys/fs/cgroup");
        assert_eq!(mode_for(true, true, Some(r)), Mode::Systemd);
        assert_eq!(
            mode_for(true, false, Some(r)),
            Mode::Cgroup2(r.join("horcrux-vms"))
        );
        assert_eq!(
            mode_for(false, true, Some(r)),
            Mode::Cgroup2(r.join("horcrux-vms"))
        );
        assert_eq!(mode_for(false, false, None), Mode::None);
    }

    #[test]
    fn names_are_made_safe() {
        assert_eq!(safe("vm-1_a.b"), "vm-1_a.b");
        assert_eq!(safe("a/b c;d"), "a_b_c_d");
    }

    #[test]
    fn systemd_wrapper_names_a_scope_per_role_outside_the_service() {
        let c = command_in(&Mode::Systemd, "vm-7", "qemu", "qemu-system-x86_64");
        let std = c.as_std();
        assert_eq!(std.get_program(), "systemd-run");
        let a: Vec<String> = std
            .get_args()
            .map(|x| x.to_string_lossy().to_string())
            .collect();
        assert!(a.contains(&"--scope".to_string()));
        assert!(a.contains(&"--unit=horcrux-vm-vm-7-qemu".to_string()));
        assert!(a.contains(&format!("--slice={SLICE}")));
        assert_eq!(a.last().map(String::as_str), Some("qemu-system-x86_64"));
    }

    #[test]
    fn a_disposable_domain_gets_an_opaque_unit_name() {
        horcrux_common::redact::register(["dom0123456789"]);
        let c = command_in(
            &Mode::Systemd,
            "dom0123456789",
            "qemu",
            "qemu-system-x86_64",
        );
        let a: Vec<String> = c
            .as_std()
            .get_args()
            .map(|x| x.to_string_lossy().to_string())
            .collect();
        assert!(
            a.iter().all(|x| !x.contains("dom0123456789")),
            "the id is in the scope's arguments: {a:?}"
        );
        let unit = a.iter().find(|x| x.starts_with("--unit=")).unwrap();
        assert!(
            unit.starts_with("--unit=horcrux-vm-x") && unit.ends_with("-qemu"),
            "{unit}"
        );
        // the same id gives the same name within the process (a restart of the VM's helper finds its scope)
        let b = command_in(
            &Mode::Systemd,
            "dom0123456789",
            "qemu",
            "qemu-system-x86_64",
        );
        assert!(b
            .as_std()
            .get_args()
            .any(|x| x.to_string_lossy() == unit.as_str()));
    }

    #[tokio::test]
    async fn cgroup_mode_creates_the_vm_directory_and_still_runs_the_program() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join(CGROUP_DIR);
        let mut c = command_in(&Mode::Cgroup2(root.clone()), "vm-9", "qemu", "true");
        assert!(root.join("vm-9").is_dir());
        // a plain directory has no cgroup.procs control file: the failed move must not fail the start
        assert!(c.status().await.unwrap().success());
    }

    #[test]
    fn cgroup_of_reads_its_own_process() {
        if Path::new("/proc/self/cgroup").exists() {
            assert!(cgroup_of(std::process::id()).is_some());
        }
    }
}
