//! Attestation: collect a signed quote of the boot PCRs, verify it on the host and compare it with what was recorded at enrolment.
//!
//! What this proves: the PCR values in the bundle are the ones THIS TPM reported just now (fresh nonce, signature by the key pinned at enrolment).
//! What it does not prove: that the TPM is a genuine one (the key derives from the owner seed and is not EK-certified; the pin is trust on first use), or what the
//! machine does after boot. The page says both.
use crate::pcr::{self, Secureboot};
use crate::quote;
use crate::runner::Runner;
use crate::state::{Golden, State};
use crate::tpm::Tpm;
use crate::{err, Result};
use base64::Engine;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;
pub const EVENT_LOG: &str = "/sys/kernel/security/tpm0/binary_bios_measurements";
const EVENT_LOG_MAX: u64 = 4 << 20;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Bundle {
    pub schema_version: u32,
    pub nonce: String,
    pub ak_pub: String,
    pub message: String,
    pub signature: String,
    pub pcrs: BTreeMap<String, String>,
    pub secureboot: Secureboot,
    pub collected_at: i64,
    pub kernel: String,
    pub cmdline: String,
    /// the raw UEFI/TCG event log (base64), for a remote verifier that replays it; the host does not parse it
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_log: Option<String>,
}

pub fn new_nonce() -> Result<Vec<u8>> {
    use ring::rand::SecureRandom;
    let mut n = vec![0u8; 16];
    ring::rand::SystemRandom::new()
        .fill(&mut n)
        .map_err(|_| crate::Error::Msg("no randomness".into()))?;
    Ok(n)
}

pub fn secureboot_now(tpm: Option<&Tpm>) -> Secureboot {
    let dir = std::env::var("HORCRUX_MEASURED_EFIVARS")
        .unwrap_or_else(|_| "/sys/firmware/efi/efivars".into());
    let efi = std::path::Path::new(&dir).is_dir();
    let z = tpm
        .and_then(|t| t.pcr_values(&[7]).ok())
        .and_then(|m| m.get(&7).map(|h| h.chars().all(|c| c == '0')));
    pcr::evaluate_secureboot(
        efi,
        pcr::efivar(&dir, "SecureBoot"),
        pcr::efivar(&dir, "SetupMode"),
        z,
    )
}

pub fn collect(tpm: &Tpm, nonce: &[u8], with_log: bool) -> Result<Bundle> {
    let q = tpm.quote(nonce, &pcr::ATTEST_PCRS)?;
    let ak = tpm.ak_public()?;
    let log = if with_log {
        match std::fs::metadata(EVENT_LOG) {
            Ok(m) if m.len() <= EVENT_LOG_MAX => {
                std::fs::read(EVENT_LOG).ok().map(|b| B64.encode(b))
            }
            _ => None,
        }
    } else {
        None
    };
    Ok(Bundle {
        schema_version: 1,
        nonce: hex::encode(nonce),
        ak_pub: hex::encode(ak),
        message: B64.encode(&q.message),
        signature: B64.encode(&q.signature),
        pcrs: q
            .pcrs
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect(),
        secureboot: secureboot_now(Some(tpm)),
        collected_at: crate::state::unix_now(),
        kernel: std::fs::read_to_string("/proc/sys/kernel/osrelease")
            .unwrap_or_default()
            .trim()
            .to_string(),
        cmdline: std::fs::read_to_string("/proc/cmdline")
            .unwrap_or_default()
            .trim()
            .to_string(),
        event_log: log,
    })
}

/// Verify a bundle against the nonce that was asked for and (when given) the pinned key. Returns the verified PCR values.
pub fn verify(
    b: &Bundle,
    nonce_hex: &str,
    pinned_ak: Option<&str>,
) -> Result<BTreeMap<u8, String>> {
    if b.schema_version != 1 {
        return err(format!(
            "attestation bundle schema_version {} is not supported",
            b.schema_version
        ));
    }
    if !b.nonce.eq_ignore_ascii_case(nonce_hex) {
        return err("the bundle was made for another nonce");
    }
    if let Some(p) = pinned_ak {
        if !p.eq_ignore_ascii_case(&b.ak_pub) {
            return err("the attestation key is not the one pinned at enrolment (another TPM, or the TPM was cleared)");
        }
    }
    let nonce = hex::decode(nonce_hex).map_err(|_| crate::Error::Msg("nonce is not hex".into()))?;
    let ak = hex::decode(&b.ak_pub).map_err(|_| crate::Error::Msg("ak_pub is not hex".into()))?;
    let msg = B64
        .decode(&b.message)
        .map_err(|_| crate::Error::Msg("message is not base64".into()))?;
    let sig = B64
        .decode(&b.signature)
        .map_err(|_| crate::Error::Msg("signature is not base64".into()))?;
    let mut p = BTreeMap::new();
    for (k, v) in &b.pcrs {
        p.insert(
            k.parse::<u8>()
                .map_err(|_| crate::Error::Msg("PCR index".into()))?,
            v.to_ascii_lowercase(),
        );
    }
    Ok(quote::verify(&ak, &msg, &sig, &nonce, &p)?.pcrs)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PcrRow {
    pub pcr: u8,
    pub value: String,
    pub meaning: String,
    pub baseline: Option<String>,
    pub changed: bool,
    /// the unlock depends on this PCR
    pub in_policy: bool,
    pub moves_with_update: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Report {
    pub schema_version: u32,
    /// "ok" | "no-baseline" | "boot-chain-changed" | "unlock-policy-changed" | "failed"
    pub verdict: String,
    pub headline: String,
    pub verified: bool,
    pub nonce: String,
    pub ak_pub: String,
    pub secureboot: Secureboot,
    pub kernel: String,
    pub pcrs: Vec<PcrRow>,
    pub notes: Vec<String>,
    pub proves: Vec<String>,
    pub does_not_prove: Vec<String>,
}

pub fn proves() -> (Vec<String>, Vec<String>) {
    (
        vec![
            "the listed PCR values are what this machine's TPM held a moment ago (signed by the TPM, fresh random nonce)".into(),
            "the signing key is the one recorded when measured boot was enrolled on this machine".into(),
        ],
        vec![
            "that the TPM itself is genuine: the key comes from the TPM's owner seed and is not certified by the manufacturer (trust on first use)".into(),
            "what the machine runs after it booted, or that the software measured at boot is free of bugs".into(),
            "anything about a machine whose firmware or Secure Boot keys were replaced before enrolment".into(),
        ],
    )
}

pub fn failed(why: &str, nonce: &str) -> Report {
    let (p, n) = proves();
    Report {
        schema_version: 1,
        verdict: "failed".into(),
        headline: format!("not verified: {why}"),
        verified: false,
        nonce: nonce.into(),
        ak_pub: String::new(),
        secureboot: Secureboot::default(),
        kernel: String::new(),
        pcrs: vec![],
        notes: vec![],
        proves: p,
        does_not_prove: n,
    }
}

/// Build the report: verify, compare with the baseline, say in plain words what a change means.
pub fn report(b: &Bundle, nonce_hex: &str, st: Option<&State>) -> Report {
    let pinned = st
        .and_then(|s| s.golden.as_ref())
        .map(|g| g.ak_pub.as_str());
    let vals = match verify(b, nonce_hex, pinned) {
        Ok(v) => v,
        Err(e) => return failed(&e.to_string(), nonce_hex),
    };
    let policy: Vec<u8> = st.map(|s| pcr::numbers(&s.pcr)).unwrap_or_default();
    let golden = st.and_then(|s| s.golden.as_ref());
    let mut rows = vec![];
    let (mut policy_changed, mut other_changed) = (false, false);
    for (n, v) in &vals {
        let base = golden.and_then(|g| g.pcrs.get(&n.to_string())).cloned();
        let changed = base
            .as_ref()
            .map(|x| !x.eq_ignore_ascii_case(v))
            .unwrap_or(false);
        let inp = policy.contains(n);
        if changed {
            if inp {
                policy_changed = true
            } else {
                other_changed = true
            }
        }
        rows.push(PcrRow {
            pcr: *n,
            value: v.clone(),
            meaning: pcr::meaning(*n).into(),
            baseline: base,
            changed,
            in_policy: inp,
            moves_with_update: pcr::moves_with_update(*n),
        });
    }
    let mut notes = vec![];
    if !b.secureboot.ok {
        notes.push(format!("Secure Boot is not fully active ({}): PCR 7 then says little, and a sealed key protects against a stolen disk only", b.secureboot.why));
    }
    if golden.is_none() {
        notes.push("no baseline is recorded: run `horcrux measured attest accept` once you trust this boot".into());
    }
    if other_changed && !policy_changed {
        notes.push("the boot chain differs from the baseline. After a kernel, boot-loader or firmware update that is expected: check that you did that update, then accept the new baseline. The sealed unlock is unaffected, it depends only on the PCRs marked below".into());
    }
    let (verdict, headline) = if golden.is_none() {
        (
            "no-baseline",
            "quote verified; no baseline to compare with yet",
        )
    } else if policy_changed {
        ("unlock-policy-changed", "a PCR the disk unlock depends on has changed: the vault will not unlock by itself at the next boot")
    } else if other_changed {
        ("boot-chain-changed", "quote verified; the boot chain differs from the baseline (the disk unlock is not affected)")
    } else {
        (
            "ok",
            "quote verified; the boot chain is the one recorded at enrolment",
        )
    };
    let (p, n) = proves();
    Report {
        schema_version: 1,
        verdict: verdict.into(),
        headline: headline.into(),
        verified: true,
        nonce: nonce_hex.into(),
        ak_pub: b.ak_pub.clone(),
        secureboot: b.secureboot.clone(),
        kernel: b.kernel.clone(),
        pcrs: rows,
        notes,
        proves: p,
        does_not_prove: n,
    }
}

/// Take the current quote as the baseline (enrolment, or the owner accepting a changed boot chain).
pub fn golden_from(b: &Bundle) -> Golden {
    Golden {
        taken_at: b.collected_at,
        ak_pub: b.ak_pub.clone(),
        pcrs: b.pcrs.clone(),
    }
}

pub fn quote_now(r: &dyn Runner, st: Option<&State>, with_log: bool) -> Result<(Bundle, Report)> {
    let tpm = Tpm::new(r)?;
    let nonce = new_nonce()?;
    let b = collect(&tpm, &nonce, with_log)?;
    let rep = report(&b, &hex::encode(&nonce), st);
    Ok((b, rep))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quote::testutil::Ak;

    fn bundle(ak: &Ak, nonce: &[u8], pcrs: &BTreeMap<u8, String>, sb_ok: bool) -> Bundle {
        let (m, s) = ak.quote(nonce, pcrs);
        Bundle {
            schema_version: 1,
            nonce: hex::encode(nonce),
            ak_pub: hex::encode(ak.point()),
            message: B64.encode(m),
            signature: B64.encode(s),
            pcrs: pcrs
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect(),
            secureboot: Secureboot {
                efi: true,
                enabled: sb_ok,
                user_mode: sb_ok,
                measured: sb_ok,
                ok: sb_ok,
                why: if sb_ok {
                    "".into()
                } else {
                    "Secure Boot is OFF in the firmware".into()
                },
            },
            collected_at: 1,
            kernel: "6.12.0".into(),
            cmdline: String::new(),
            event_log: None,
        }
    }

    fn pcrs(a: &str, b: &str, c: &str) -> BTreeMap<u8, String> {
        [(4u8, a.repeat(32)), (7, b.repeat(32)), (9, c.repeat(32))]
            .into_iter()
            .collect()
    }

    fn state_for(b: &Bundle) -> State {
        State {
            enabled: true,
            pcr: "sha256:7".into(),
            golden: Some(golden_from(b)),
            ..Default::default()
        }
    }

    #[test]
    fn unchanged_boot_is_ok_and_a_kernel_update_is_not_an_unlock_problem() {
        let ak = Ak::new();
        let base = bundle(&ak, b"enrol", &pcrs("11", "22", "33"), true);
        let st = state_for(&base);
        let same = bundle(&ak, b"n1", &pcrs("11", "22", "33"), true);
        let r = report(&same, &hex::encode(b"n1"), Some(&st));
        assert_eq!(r.verdict, "ok");
        // normal update: loader (PCR 4) and kernel/initramfs (PCR 9) changed, PCR 7 did not
        let upd = bundle(&ak, b"n2", &pcrs("aa", "22", "bb"), true);
        let r = report(&upd, &hex::encode(b"n2"), Some(&st));
        assert_eq!(r.verdict, "boot-chain-changed");
        assert!(r.pcrs.iter().filter(|p| p.changed).all(|p| !p.in_policy));
        assert_eq!(r.pcrs.iter().filter(|p| p.changed).count(), 2);
    }

    #[test]
    fn policy_pcr_change_is_called_out() {
        let ak = Ak::new();
        let base = bundle(&ak, b"e", &pcrs("11", "22", "33"), true);
        let st = state_for(&base);
        let b = bundle(&ak, b"n", &pcrs("11", "99", "33"), true);
        let r = report(&b, &hex::encode(b"n"), Some(&st));
        assert_eq!(r.verdict, "unlock-policy-changed");
        assert!(r
            .pcrs
            .iter()
            .any(|p| p.pcr == 7 && p.changed && p.in_policy));
    }

    #[test]
    fn no_baseline_and_weak_secure_boot_are_said() {
        let ak = Ak::new();
        let b = bundle(&ak, b"n", &pcrs("11", "22", "33"), false);
        let r = report(&b, &hex::encode(b"n"), None);
        assert_eq!(r.verdict, "no-baseline");
        assert!(r
            .notes
            .iter()
            .any(|n| n.contains("Secure Boot is not fully active")));
        assert!(r.notes.iter().any(|n| n.contains("no baseline")));
        assert!(!r.does_not_prove.is_empty());
    }

    #[test]
    fn other_tpm_replayed_or_tampered_bundles_fail() {
        let ak = Ak::new();
        let base = bundle(&ak, b"e", &pcrs("11", "22", "33"), true);
        let st = state_for(&base);
        // a quote from another TPM (another key) with the right nonce
        let other = Ak::new();
        let b = bundle(&other, b"n", &pcrs("11", "22", "33"), true);
        let r = report(&b, &hex::encode(b"n"), Some(&st));
        assert_eq!(r.verdict, "failed");
        assert!(r.headline.contains("pinned at enrolment"), "{}", r.headline);
        // replay of an old good quote for a new nonce
        let old = bundle(&ak, b"old", &pcrs("11", "22", "33"), true);
        assert_eq!(
            report(&old, &hex::encode(b"new"), Some(&st)).verdict,
            "failed"
        );
        // PCR values edited after signing
        let mut t = bundle(&ak, b"n", &pcrs("11", "22", "33"), true);
        t.pcrs.insert("7".into(), "00".repeat(32));
        let r = report(&t, &hex::encode(b"n"), Some(&st));
        assert_eq!(r.verdict, "failed");
        assert!(r.headline.contains("digest"), "{}", r.headline);
    }

    #[test]
    fn bundle_json_roundtrip() {
        let ak = Ak::new();
        let b = bundle(&ak, b"n", &pcrs("11", "22", "33"), true);
        let j = serde_json::to_string(&b).unwrap();
        let b2: Bundle = serde_json::from_str(&j).unwrap();
        assert!(verify(&b2, &hex::encode(b"n"), None).is_ok());
    }
}
