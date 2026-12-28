//! Which PCRs the unlock may depend on, what every PCR means, and what Secure Boot state PCR 7 stands for.
use crate::{err, Result};

/// PCRs that change with firmware / boot-loader updates: a seal on them would break at the next normal update.
pub const REFUSED: [u8; 3] = [0, 2, 4];
/// The default policy: PCR 7 only (Secure Boot state and keys).
pub const DEFAULT_SPEC: &str = "sha256:7";
/// PCRs recorded for attestation (read, never sealed against, except 7 and 11).
pub const ATTEST_PCRS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 11, 14];

/// `sha256:7` / `sha256:7,11` from a comma list; 7 must be in it, 0/2/4 are refused, 0..=23 only.
pub fn spec(list: &str) -> Result<String> {
    let mut n: Vec<u8> = Vec::new();
    for x in list.split(',').map(str::trim).filter(|x| !x.is_empty()) {
        n.push(x.parse::<u8>().map_err(|_| {
            crate::Error::Msg(format!("PCR list {list:?}: comma separated PCR numbers"))
        })?);
    }
    n.sort_unstable();
    n.dedup();
    if !n.contains(&7) {
        return err("the PCR list must include 7 (Secure Boot state)");
    }
    let bad: Vec<u8> = n
        .iter()
        .copied()
        .filter(|x| REFUSED.contains(x) || *x > 23)
        .collect();
    if !bad.is_empty() {
        return err(format!("PCR {bad:?} change with firmware or boot-loader updates (or do not exist): the key would stop unsealing after a normal update"));
    }
    Ok(format!(
        "sha256:{}",
        n.iter()
            .map(|x| x.to_string())
            .collect::<Vec<_>>()
            .join(",")
    ))
}

/// numbers of a `sha256:7,11` spec
pub fn numbers(spec: &str) -> Vec<u8> {
    spec.split(':')
        .nth(1)
        .unwrap_or("")
        .split(',')
        .filter_map(|x| x.trim().parse().ok())
        .collect()
}

pub fn meaning(pcr: u8) -> &'static str {
    match pcr {
        0 => "firmware code (UEFI)",
        1 => "firmware configuration",
        2 => "option ROMs and extended firmware",
        3 => "option ROM configuration",
        4 => "boot loader and the programs it started",
        5 => "boot loader configuration, GPT partition table",
        6 => "platform-specific (resume from sleep)",
        7 => "Secure Boot state and the keys that decide what may boot",
        8 => "kernel command line and boot-loader files (GRUB)",
        9 => "kernel and initramfs read by the boot loader (GRUB)",
        11 => "unified kernel image (systemd-stub), when used",
        14 => "shim: MOK keys and certificates",
        _ => "other",
    }
}

/// Does the policy PCR move with a normal update of this machine? (documentation, shown on the attestation page)
pub fn moves_with_update(pcr: u8) -> bool {
    matches!(pcr, 0 | 1 | 2 | 3 | 4 | 5 | 8 | 9 | 11 | 14)
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct Secureboot {
    pub efi: bool,
    pub enabled: bool,
    pub user_mode: bool,
    pub measured: bool,
    pub ok: bool,
    pub why: String,
}

/// Decide from the raw facts (pure). `sb` and `setup` are the last byte of the EFI variables (None = unreadable); `pcr7_zero` None = unreadable.
pub fn evaluate_secureboot(
    efi: bool,
    sb: Option<u8>,
    setup: Option<u8>,
    pcr7_zero: Option<bool>,
) -> Secureboot {
    let mut s = Secureboot {
        efi,
        ..Default::default()
    };
    if !efi {
        s.why = "this machine booted in BIOS/legacy mode (no UEFI, no Secure Boot)".into();
        return s;
    }
    s.enabled = sb == Some(1);
    s.user_mode = setup == Some(0);
    if sb.is_none() {
        s.why = "the firmware does not report a Secure Boot state".into();
    } else if !s.enabled {
        s.why = "Secure Boot is OFF in the firmware".into();
    } else if !s.user_mode {
        s.why =
            "Secure Boot is enabled but the firmware is in setup mode (no platform key enrolled)"
                .into();
    } else {
        s.measured = pcr7_zero == Some(false);
        if !s.measured {
            s.why = if pcr7_zero == Some(true) {
                "PCR 7 is not measured by the firmware".into()
            } else {
                "PCR 7 could not be read".into()
            };
        }
    }
    s.ok = s.enabled && s.user_mode && s.measured;
    s
}

/// last byte of an EFI global variable (4 attribute bytes first), None when unreadable
pub fn efivar(dir: &str, name: &str) -> Option<u8> {
    let p = format!("{dir}/{name}-8be4df61-93ca-11d2-aa0d-00a0c9c1b2a3");
    let d = std::fs::read(p).ok()?;
    if d.len() > 4 {
        d.last().copied()
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_rules() {
        assert_eq!(spec("7").unwrap(), "sha256:7");
        assert_eq!(spec("11, 7,7").unwrap(), "sha256:7,11");
        assert!(spec("11").is_err(), "7 is mandatory");
        for bad in ["0,7", "2,7", "4,7", "7,24", "7,x"] {
            assert!(spec(bad).is_err(), "{bad}");
        }
        assert_eq!(numbers("sha256:7,11"), vec![7, 11]);
    }

    #[test]
    fn secureboot_cases() {
        assert!(!evaluate_secureboot(false, None, None, None).ok);
        assert!(evaluate_secureboot(true, Some(1), Some(0), Some(false)).ok);
        let off = evaluate_secureboot(true, Some(0), Some(0), Some(false));
        assert!(!off.ok && off.why.contains("OFF"));
        let setup = evaluate_secureboot(true, Some(1), Some(1), Some(false));
        assert!(!setup.ok && setup.why.contains("setup mode"));
        let z = evaluate_secureboot(true, Some(1), Some(0), Some(true));
        assert!(!z.ok && z.why.contains("not measured"));
        assert!(!evaluate_secureboot(true, None, None, None).ok);
    }

    #[test]
    fn kernel_pcrs_are_not_in_the_policy_default() {
        for p in numbers(DEFAULT_SPEC) {
            assert!(
                !moves_with_update(p),
                "default policy PCR {p} must not move with a normal update"
            );
        }
    }
}
