//! Command line (`horcrux-measured`, also `horcrux measured ...`). Hand-parsed on purpose: the boot service must stay tiny.
use crate::attest;
use crate::runner::{Real, Runner};
use crate::seal::{self, EnableOpts, Reseal, Unlock};
use crate::state;
use crate::{err, Error, Result};
use std::io::Read;
use std::path::PathBuf;

pub const USAGE: &str = "horcrux measured: TPM-sealed unlock of an encrypted vault dataset, and attestation of the boot

  status [--json]                          what is enabled, whether the key still unseals, whether the vault is open
  preflight [--json]                       read-only: TPM, tools, ZFS, Secure Boot
  seal enable --dataset POOL/NAME [--mountpoint DIR] [--pcrs 7] [--accept-no-secureboot] [--no-service]
                                           create the encrypted vault dataset, seal its key to the TPM, print the recovery key ONCE
  seal disable                             remove the sealed copies and the boot service (the dataset stays; only the recovery key opens it after a reboot)
  unlock [--recovery-key-file FILE|-]      what the boot service runs; with a recovery key it opens the vault when the TPM refuses
  reseal [--pcrs 7,11] [--recovery-key-file FILE|-] [--force]
                                           seal again (new policy, or after Secure Boot keys changed on purpose)
  recovery-key                             print the recovery key again (needs the TPM to unseal it)
  pcr-events [--pcr 7] [--log FILE] [--diff FILE]
                                           the firmware's event log for one PCR in words, the value replayed from it (and the live PCR when it can be read);
                                           with --diff the events that only one of the two logs has (names the event a boot-loader rewrite moved)
  boot-files                               the files on the EFI partition, the SBAT levels a shim among them would write, and whether one of them is the SbatLevel
                                           event of this boot's log (a check that the prediction reads real shims right)
  prepare-reboot                           run before a reboot (the init system does at shutdown): when the boot files on the EFI partition changed since this
                                           boot, seal the vault key to what the next boot will measure, short-lived, so the vault still opens by itself
  hook post-update                         run after package updates: checks the unlock still works and says so when it will not; never fails
  attest quote [--nonce HEX] [--event-log] a signed quote of the boot PCRs as JSON (hand it to a verifier)
  attest verify FILE --nonce HEX [--pinned-ak HEX]
  attest status [--json]                   quote now, verify it here, compare with the baseline
  attest accept                            take the current boot as the new baseline
exit codes: 0 fine, 1 error, 2 needs your attention (vault locked, key will not unseal, boot chain differs, quote not verified)";

struct Args(Vec<String>);

impl Args {
    fn flag(&mut self, n: &str) -> bool {
        match self.0.iter().position(|a| a == n) {
            Some(i) => {
                self.0.remove(i);
                true
            }
            None => false,
        }
    }
    fn opt(&mut self, n: &str) -> Result<Option<String>> {
        match self.0.iter().position(|a| a == n) {
            Some(i) => {
                if i + 1 >= self.0.len() {
                    return err(format!("{n} needs a value"));
                }
                let v = self.0.remove(i + 1);
                self.0.remove(i);
                Ok(Some(v))
            }
            None => Ok(None),
        }
    }
    fn done(&self) -> Result<()> {
        if self.0.is_empty() {
            Ok(())
        } else {
            err(format!("unexpected: {}", self.0.join(" ")))
        }
    }
}

fn read_key_file(p: &str) -> Result<String> {
    let mut s = String::new();
    if p == "-" {
        std::io::stdin().take(4096).read_to_string(&mut s)?;
    } else {
        s = std::fs::read_to_string(p).map_err(|e| Error::Msg(format!("{p}: {e}")))?;
    }
    Ok(s.trim().to_string())
}

fn dir() -> PathBuf {
    state::dir()
}

pub fn main_with(args: Vec<String>) -> i32 {
    // the boot service wrapper asks for the rights to be cut (no external setpriv: old installs do not have one)
    if std::env::var_os(crate::harden::ENV).is_some() {
        std::env::remove_var(crate::harden::ENV);
        if let Err(e) = crate::harden::apply() {
            eprintln!("horcrux-measured: refused: {e}; the program is not run with full root rights (the vault stays as it is)");
            return 2;
        }
        if args.first().map(|s| s.as_str()) == Some("harden-status") {
            let c = crate::harden::read();
            println!("confined: bounding {:x} effective {:x} permitted {:x} inheritable {:x} ambient {:x} no_new_privs {}", c.bnd, c.eff, c.prm, c.inh, c.amb, c.no_new_privs);
            if let Some(p) = std::env::var_os("HORCRUX_MEASURED_PROBE") {
                println!(
                    "other user's file: {}",
                    if std::fs::read(p).is_ok() {
                        "READABLE"
                    } else {
                        "denied"
                    }
                );
            }
            return 0;
        }
    }
    match run(&Real, args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("horcrux measured: {e}");
            1
        }
    }
}

pub fn run(r: &dyn Runner, args: Vec<String>) -> Result<i32> {
    let mut a = Args(args);
    if a.0.is_empty() || a.flag("--help") || a.flag("-h") || a.0[0] == "help" {
        println!("{USAGE}");
        return Ok(if a.0.is_empty() { 1 } else { 0 });
    }
    let cmd = a.0.remove(0);
    let d = dir();
    match cmd.as_str() {
        "status" => {
            let json = a.flag("--json");
            let no_tpm = a.flag("--no-tpm");
            a.done()?;
            let s = seal::status(r, &d, !no_tpm)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&s)?);
            } else if !s.enabled {
                println!(
                    "measured unlock: not enabled (nothing was changed by installing the package)"
                );
            } else {
                println!(
                    "measured unlock: enabled for {} (policy {}), vault {}, key {}",
                    s.dataset,
                    s.pcr,
                    if s.mounted { "open" } else { "locked" },
                    match s.unseals_now {
                        Some(true) => "unseals now",
                        Some(false) => "does NOT unseal now",
                        None => "not checked",
                    }
                );
                if !s.secureboot_bound {
                    println!("  disk-theft protection only: {}", s.weak_reason);
                }
            }
            Ok(if s.enabled && s.unseals_now == Some(false) {
                2
            } else {
                0
            })
        }
        "preflight" => {
            let json = a.flag("--json");
            a.done()?;
            let p = seal::preflight(r);
            if json {
                println!("{}", serde_json::to_string_pretty(&p)?);
            } else {
                println!(
                    "TPM 2.0: {}\ntools missing: {}\nzfs: {}\nself-test: {}\nSecure Boot: {}",
                    p.tpm,
                    if p.tools_missing.is_empty() {
                        "none".into()
                    } else {
                        p.tools_missing.join(", ")
                    },
                    p.zfs,
                    p.selftest,
                    if p.secureboot.ok {
                        "active and measured".to_string()
                    } else {
                        p.secureboot.why.clone()
                    }
                );
                for i in &p.issues {
                    println!("PROBLEM: {i}");
                }
                for w in &p.warnings {
                    println!("note: {w}");
                }
            }
            Ok(if p.ok() { 0 } else { 2 })
        }
        "seal" => {
            let sub = if a.0.is_empty() {
                String::new()
            } else {
                a.0.remove(0)
            };
            match sub.as_str() {
                "enable" => {
                    let dataset = a
                        .opt("--dataset")?
                        .ok_or_else(|| Error::Msg("--dataset POOL/NAME is required".into()))?;
                    let mountpoint = a
                        .opt("--mountpoint")?
                        .unwrap_or_else(|| seal::DEFAULT_MOUNTPOINT.into());
                    let pcrs = a.opt("--pcrs")?.unwrap_or_else(|| "7".into());
                    let weak = a.flag("--accept-no-secureboot");
                    let nosvc = a.flag("--no-service");
                    let json = a.flag("--json");
                    a.done()?;
                    let e = seal::enable(
                        r,
                        &EnableOpts {
                            dir: &d,
                            dataset,
                            mountpoint,
                            pcrs,
                            accept_no_secureboot: weak,
                            enable_service: !nosvc,
                        },
                    )?;
                    if json {
                        println!("{}", serde_json::to_string_pretty(&e)?);
                    } else {
                        println!("RECOVERY KEY (shown once, write it down and keep it away from this machine):\n\n  {}\n", e.recovery_key);
                        for n in &e.notes {
                            println!("{n}");
                        }
                    }
                    Ok(0)
                }
                "disable" => {
                    a.done()?;
                    seal::disable(r, &d)?;
                    println!("sealed copies and boot service removed; the dataset stays and now opens only with the recovery key");
                    Ok(0)
                }
                _ => err("seal enable|disable"),
            }
        }
        "unlock" => {
            let rk = a.opt("--recovery-key-file")?;
            a.done()?;
            let o = match rk {
                Some(f) => seal::unlock_with_recovery(r, &d, &read_key_file(&f)?)?,
                None => seal::unlock(r, &d)?,
            };
            match &o {
                Unlock::NotEnabled => println!("measured unlock is not enabled"),
                Unlock::AlreadyUnlocked => println!("vault already open"),
                Unlock::Unlocked => println!("vault unlocked"),
                Unlock::Locked(why) => eprintln!("VAULT LOCKED: {why}"),
            }
            Ok(if matches!(o, Unlock::Locked(_)) { 2 } else { 0 })
        }
        "reseal" => {
            let pcrs = a.opt("--pcrs")?;
            let rk = a.opt("--recovery-key-file")?;
            let force = a.flag("--force");
            a.done()?;
            let k = match rk {
                Some(f) => Some(read_key_file(&f)?),
                None => None,
            };
            match seal::reseal(r, &d, pcrs.as_deref(), k.as_deref(), force)? {
                Reseal::NotNeeded => {
                    println!("nothing to do: the key still unseals under the current policy")
                }
                Reseal::Resealed { generation, pcr } => {
                    println!("sealed again (generation {generation}, policy {pcr})")
                }
            }
            Ok(0)
        }
        "recovery-key" => {
            a.done()?;
            println!("{}", seal::recovery_key(r, &d)?);
            Ok(0)
        }
        "pcr-events" => {
            let pcr: u32 = a
                .opt("--pcr")?
                .map(|v| v.parse().unwrap_or(99))
                .unwrap_or(7);
            let log = a
                .opt("--log")?
                .unwrap_or_else(|| attest::EVENT_LOG.to_string());
            let other = a.opt("--diff")?;
            a.done()?;
            if pcr > 23 {
                return err("--pcr is a number from 0 to 23");
            }
            let rd = |p: &str| -> Result<Vec<crate::eventlog::Event>> {
                let b = std::fs::read(p).map_err(|e| Error::Msg(format!("{p}: {e}")))?;
                crate::eventlog::parse(&b)
            };
            let ev = rd(&log)?;
            if let Some(o) = other {
                let ev2 = rd(&o)?;
                let d = crate::eventlog::diff(&ev, &ev2, pcr);
                if d.is_empty() {
                    println!("PCR {pcr}: the two logs have the same events");
                }
                for l in &d {
                    println!("{l}");
                }
                return Ok(if d.is_empty() { 0 } else { 2 });
            }
            for l in crate::eventlog::table(&ev, pcr) {
                println!("{l}");
            }
            let rp = hex::encode(crate::eventlog::replay(&ev, pcr)?);
            println!("PCR {pcr} replayed from the log: {rp}");
            if let Ok(live) = crate::tpm::Tpm::new(r).and_then(|t| t.pcr_values(&[pcr as u8])) {
                if let Some(v) = live.get(&(pcr as u8)) {
                    let same = v.eq_ignore_ascii_case(&rp);
                    println!(
                        "PCR {pcr} in the TPM now:          {v} ({})",
                        if same {
                            "same: this log is the log of this boot"
                        } else {
                            "DIFFERENT: the log is not this boot's"
                        }
                    );
                }
            }
            Ok(0)
        }
        "boot-files" => {
            a.done()?;
            let Some(esp) = crate::chain::esp() else {
                return err("no EFI system partition found");
            };
            let fp = crate::chain::fingerprint(&esp);
            for (f, h) in &fp {
                println!("{} {f}", &h[..16]);
            }
            let levels = crate::chain::loader_levels(&esp, &fp);
            for l in &levels {
                println!(
                    "sbat level a loader here carries: {:?}",
                    String::from_utf8_lossy(l)
                );
            }
            let log = std::env::var("HORCRUX_MEASURED_EVENTLOG")
                .unwrap_or_else(|_| attest::EVENT_LOG.to_string());
            if let Ok(ev) = std::fs::read(&log)
                .map_err(Error::from)
                .and_then(|b| crate::eventlog::parse(&b))
            {
                match ev.iter().find(|e| e.pcr == 7 && e.is_sbat_level()) {
                    Some(e) => {
                        let same = levels.iter().any(|l| {
                            e.sha256() == Some(&crate::eventlog::sbat_level_digest(l)[..])
                        });
                        println!(
                            "this boot's log has a shim SbatLevel event: {}",
                            if same {
                                "it IS one of the levels read from the files above (prediction reads this shim right)"
                            } else {
                                "it is NOT one of the levels read from the files above"
                            }
                        );
                    }
                    None => println!(
                        "this boot's log has no shim SbatLevel event (no shim measured into PCR 7)"
                    ),
                }
            }
            Ok(0)
        }
        "prepare-reboot" => {
            a.done()?;
            for l in seal::prepare_reboot(r, &d)? {
                println!("horcrux-measured: {l}");
            }
            Ok(0)
        }
        "hook" => {
            if a.0.first().map(|s| s.as_str()) != Some("post-update") {
                return err("hook post-update");
            }
            // never fails an update. The boot files may have been rewritten by this very update: prepare the next boot BEFORE saying anything else
            match seal::prepare_reboot(r, &d) {
                Ok(v) => v.iter().for_each(|l| println!("horcrux-measured: {l}")),
                Err(e) => println!(
                    "horcrux-measured: WARNING: could not check the boot files ({e}). {}",
                    seal::RECOVERY_WHERE
                ),
            }
            for l in seal::post_update(r, &d) {
                println!("horcrux-measured: {l}");
            }
            Ok(0)
        }
        "attest" => {
            let sub = if a.0.is_empty() {
                String::new()
            } else {
                a.0.remove(0)
            };
            let st = state::load(&d)?;
            match sub.as_str() {
                "quote" => {
                    let nonce = match a.opt("--nonce")? {
                        Some(n) => {
                            hex::decode(&n).map_err(|_| Error::Msg("--nonce is hex".into()))?
                        }
                        None => attest::new_nonce()?,
                    };
                    let log = a.flag("--event-log");
                    a.done()?;
                    let tpm = crate::tpm::Tpm::new(r)?;
                    println!(
                        "{}",
                        serde_json::to_string(&attest::collect(&tpm, &nonce, log)?)?
                    );
                    Ok(0)
                }
                "verify" => {
                    let nonce = a.opt("--nonce")?.ok_or_else(|| {
                        Error::Msg("--nonce HEX is required (the one you asked for)".into())
                    })?;
                    let pin = a.opt("--pinned-ak")?;
                    if a.0.len() != 1 {
                        return err("attest verify FILE --nonce HEX");
                    }
                    let b: attest::Bundle = serde_json::from_slice(&std::fs::read(&a.0[0])?)?;
                    let mut st2 = st.clone();
                    if let (Some(p), Some(s)) = (pin, st2.as_mut()) {
                        s.golden.get_or_insert_with(Default::default).ak_pub = p;
                    }
                    let rep = attest::report(&b, &nonce, st2.as_ref());
                    println!("{}", serde_json::to_string_pretty(&rep)?);
                    Ok(if rep.verified { 0 } else { 2 })
                }
                "status" => {
                    let json = a.flag("--json");
                    a.done()?;
                    let (_, rep) = attest::quote_now(r, st.as_ref(), false)?;
                    if json {
                        println!("{}", serde_json::to_string_pretty(&rep)?);
                    } else {
                        println!("{}", rep.headline);
                        for p in &rep.pcrs {
                            println!(
                                "  PCR {:>2} {} {}{}{}",
                                p.pcr,
                                &p.value[..16.min(p.value.len())],
                                p.meaning,
                                if p.changed { "  CHANGED" } else { "" },
                                if p.in_policy {
                                    "  [unlock depends on this]"
                                } else {
                                    ""
                                }
                            );
                        }
                        for n in &rep.notes {
                            println!("note: {n}");
                        }
                    }
                    Ok(if rep.verdict == "ok" || rep.verdict == "no-baseline" {
                        0
                    } else {
                        2
                    })
                }
                "accept" => {
                    a.done()?;
                    let mut s = st.ok_or_else(|| {
                        Error::Msg(
                            "measured unlock is not enabled: there is no baseline to replace"
                                .into(),
                        )
                    })?;
                    let tpm = crate::tpm::Tpm::new(r)?;
                    let b = attest::collect(&tpm, &attest::new_nonce()?, false)?;
                    let old_ak = s.golden.as_ref().map(|g| g.ak_pub.clone());
                    if let Some(o) = old_ak {
                        if !o.is_empty() && o != b.ak_pub {
                            return err("the attestation key changed (another TPM, or it was cleared): refusing to pin a new key silently; run `seal disable` and enable again");
                        }
                    }
                    s.golden = Some(attest::golden_from(&b));
                    state::save(&d, &s)?;
                    println!("baseline updated to the current boot");
                    Ok(0)
                }
                _ => err("attest quote|verify|status|accept"),
            }
        }
        _ => {
            eprintln!("{USAGE}");
            Ok(1)
        }
    }
}
