//! Least privilege of the boot service, done by the program itself (no external `setpriv`: the old installs do not have one, and a service that refuses to run
//! leaves the vault LOCKED after a normal update, which is the worst outcome of a hardening step).
//!
//! The unlock runs as root only because mount(2) of the vault dataset needs CAP_SYS_ADMIN. Everything else is cut: `no_new_privs`, the capability bounding set is
//! CAP_SYS_ADMIN alone (no CAP_DAC_OVERRIDE: the TPM device is opened through the group `tss`), the permitted/effective sets are CAP_SYS_ADMIN, nothing inheritable
//! or ambient, supplementary groups are `root` and `tss`. systemd's unit already starts with that bounding set; then only the cheap parts are repeated.
//! Fails closed: when a step cannot be done the program says so and does not run (exit 2: the vault stays as it is, the recovery key opens it).
use crate::{err, Result};

pub const CAP_SYS_ADMIN: u32 = 21;
pub const ENV: &str = "HORCRUX_MEASURED_HARDEN";
const ONLY_SYS_ADMIN: u64 = 1 << CAP_SYS_ADMIN;

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Caps {
    pub inh: u64,
    pub prm: u64,
    pub eff: u64,
    pub bnd: u64,
    pub amb: u64,
    pub no_new_privs: bool,
}

pub fn parse_status(t: &str) -> Caps {
    let hex = |k: &str| {
        t.lines()
            .find_map(|l| l.strip_prefix(k))
            .and_then(|v| u64::from_str_radix(v.trim(), 16).ok())
            .unwrap_or(u64::MAX)
    };
    Caps {
        inh: hex("CapInh:"),
        prm: hex("CapPrm:"),
        eff: hex("CapEff:"),
        bnd: hex("CapBnd:"),
        amb: hex("CapAmb:"),
        no_new_privs: t
            .lines()
            .find_map(|l| l.strip_prefix("NoNewPrivs:"))
            .map(|v| v.trim() == "1")
            .unwrap_or(false),
    }
}

/// What must hold once the service is confined.
pub fn check(c: &Caps) -> Result<()> {
    let mut bad = vec![];
    if c.bnd & !ONLY_SYS_ADMIN != 0 {
        bad.push(format!(
            "capability bounding set is {:x}, not CAP_SYS_ADMIN alone",
            c.bnd
        ));
    }
    if c.eff & !ONLY_SYS_ADMIN != 0 || c.prm & !ONLY_SYS_ADMIN != 0 {
        bad.push("rights other than CAP_SYS_ADMIN are still held".into());
    }
    if c.inh != 0 || c.amb != 0 {
        bad.push("inheritable or ambient rights are still set".into());
    }
    if !c.no_new_privs {
        bad.push("no_new_privs is not set".into());
    }
    if bad.is_empty() {
        Ok(())
    } else {
        err(format!("not confined: {}", bad.join("; ")))
    }
}

pub fn read() -> Caps {
    parse_status(&std::fs::read_to_string("/proc/self/status").unwrap_or_default())
}

pub fn group_gid(group_file: &str, name: &str) -> Option<u32> {
    group_file.lines().find_map(|l| {
        let mut f = l.split(':');
        (f.next()? == name).then(|| f.nth(1)?.parse().ok())?
    })
}

#[repr(C)]
struct Header {
    version: u32,
    pid: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Data {
    effective: u32,
    permitted: u32,
    inheritable: u32,
}

fn prctl(opt: libc::c_int, a: libc::c_ulong, b: libc::c_ulong) -> std::io::Result<()> {
    // SAFETY: plain prctl(2) calls with integer arguments
    let r = unsafe { libc::prctl(opt, a, b, 0, 0) };
    if r < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Cut the rights of this process (and everything it starts). Linux only; a no-op error elsewhere.
pub fn apply() -> Result<()> {
    let cur = read();
    let io = |what: &str, e: std::io::Error| crate::Error::Msg(format!("cannot {what}: {e}"));
    if cur.bnd & !ONLY_SYS_ADMIN != 0 {
        // supplementary groups first (needs CAP_SETGID, which is still there at this point): root and tss
        let tss = group_gid(
            &std::fs::read_to_string("/etc/group").unwrap_or_default(),
            "tss",
        );
        let mut g: Vec<libc::gid_t> = vec![0];
        g.extend(tss);
        // SAFETY: setgroups(2) with a valid array
        if unsafe { libc::setgroups(g.len(), g.as_ptr()) } != 0 {
            return Err(io(
                "set the groups (root, tss)",
                std::io::Error::last_os_error(),
            ));
        }
    }
    prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0).map_err(|e| io("set no_new_privs", e))?;
    if cur.bnd & !ONLY_SYS_ADMIN != 0 {
        let last: u64 = std::fs::read_to_string("/proc/sys/kernel/cap_last_cap")
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(40);
        for c in 0..=last.min(63) {
            if c as u32 == CAP_SYS_ADMIN {
                continue;
            }
            prctl(libc::PR_CAPBSET_DROP, c, 0)
                .map_err(|e| io(&format!("drop capability {c} from the bounding set"), e))?;
        }
    }
    // ambient set: cleared (an old kernel without it answers EINVAL: then there is none)
    let _ = prctl(47, 4, 0); // PR_CAP_AMBIENT, PR_CAP_AMBIENT_CLEAR_ALL
    let hdr = Header {
        version: 0x2008_0522,
        pid: 0,
    };
    // CAP_SYS_ADMIN when the process has it (a root service does); without it the vault could not be mounted anyway, and nothing is ever raised
    let keep: u32 = if cur.prm & ONLY_SYS_ADMIN != 0 {
        1 << CAP_SYS_ADMIN
    } else {
        0
    };
    let d = [
        Data {
            effective: keep,
            permitted: keep,
            inheritable: 0,
        },
        Data {
            effective: 0,
            permitted: 0,
            inheritable: 0,
        },
    ];
    // SAFETY: capset(2) with a version-3 header and two data words, both valid for the call
    if unsafe { libc::syscall(libc::SYS_capset, &hdr as *const Header, d.as_ptr()) } != 0 {
        return Err(io(
            "lower the permitted rights",
            std::io::Error::last_os_error(),
        ));
    }
    check(&read())
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFINED: &str = "Name:\tx\nCapInh:\t0000000000000000\nCapPrm:\t0000000000200000\nCapEff:\t0000000000200000\nCapBnd:\t0000000000200000\nCapAmb:\t0000000000000000\nNoNewPrivs:\t1\n";

    #[test]
    fn a_confined_process_passes() {
        let c = parse_status(CONFINED);
        assert_eq!(c.bnd, ONLY_SYS_ADMIN);
        assert!(check(&c).is_ok());
    }

    #[test]
    fn every_leftover_right_is_named() {
        let full = CONFINED.replace("CapBnd:\t0000000000200000", "CapBnd:\t000001ffffffffff");
        assert!(check(&parse_status(&full))
            .unwrap_err()
            .to_string()
            .contains("bounding set"));
        let dac = CONFINED.replace("CapEff:\t0000000000200000", "CapEff:\t0000000000200002");
        assert!(check(&parse_status(&dac))
            .unwrap_err()
            .to_string()
            .contains("other than CAP_SYS_ADMIN"));
        let inh = CONFINED.replace("CapInh:\t0000000000000000", "CapInh:\t0000000000000001");
        assert!(check(&parse_status(&inh)).is_err());
        let nnp = CONFINED.replace("NoNewPrivs:\t1", "NoNewPrivs:\t0");
        assert!(check(&parse_status(&nnp))
            .unwrap_err()
            .to_string()
            .contains("no_new_privs"));
        // unreadable status = everything set = refused
        assert!(check(&parse_status("")).is_err());
    }

    #[test]
    fn tss_group_is_found() {
        let g = "root:x:0:\ntss:x:159:\ntsstest:x:1:\n";
        assert_eq!(group_gid(g, "tss"), Some(159));
        assert_eq!(group_gid(g, "nope"), None);
        assert_eq!(group_gid("tss:x:abc:", "tss"), None);
    }
}
