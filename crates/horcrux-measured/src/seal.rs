//! The sealed unlock of the vault dataset: enable, unlock at boot, re-seal, disable. Every program goes through the [`Runner`].
//!
//! Rules (each has a test): nothing happens unless the owner runs `enable`; an existing dataset is never taken over; the key is shown ONCE as the
//! recovery key and is never written to disk in the clear; a failed unseal leaves the vault locked (never an unlocked boot); a re-seal is a new
//! generation that is proven before the state flips to it, so a power cut keeps the old, working one.
use crate::attest;
use crate::chain;
use crate::eventlog;
use crate::pcr;
use crate::predict;
use crate::runner::{Out, Runner};
use crate::state::{self, State};
use crate::tpm::{self, Tpm};
use crate::{err, Error, Result};
use serde::Serialize;
use std::path::Path;

pub const DEFAULT_MOUNTPOINT: &str = "/var/lib/horcrux/occlumency/vault";
pub const SERVICE: &str = "horcrux-measured-unlock";
const TOOLS: [&str; 6] = [
    "tpm2_createprimary",
    "tpm2_create",
    "tpm2_load",
    "tpm2_unseal",
    "tpm2_createpolicy",
    "tpm2_pcrread",
];

fn zfs(r: &dyn Runner, args: &[&str], stdin: Option<&[u8]>) -> Result<Out> {
    let a: Vec<String> = args.iter().map(|x| x.to_string()).collect();
    r.run("zfs", &a, stdin, &[])
}

fn zfs_ok(r: &dyn Runner, args: &[&str], stdin: Option<&[u8]>) -> Result<Out> {
    let o = zfs(r, args, stdin)?;
    if !o.ok() {
        return err(format!(
            "zfs {} failed: {}",
            args.first().unwrap_or(&""),
            o.stderr.trim().lines().last().unwrap_or("no message")
        ));
    }
    Ok(o)
}

pub fn new_key() -> Result<String> {
    use ring::rand::SecureRandom;
    let mut k = [0u8; 32];
    ring::rand::SystemRandom::new()
        .fill(&mut k)
        .map_err(|_| Error::Msg("no randomness".into()))?;
    Ok(hex::encode(k)) // 64 hex digits = zfs keyformat=hex
}

#[derive(Debug, Clone, Serialize)]
pub struct Preflight {
    pub tpm: bool,
    pub tools_missing: Vec<String>,
    pub selftest: String,
    pub zfs: bool,
    pub secureboot: pcr::Secureboot,
    pub issues: Vec<String>,
    pub warnings: Vec<String>,
}

impl Preflight {
    pub fn ok(&self) -> bool {
        self.issues.is_empty()
    }
}

fn have(r: &dyn Runner, prog: &str) -> bool {
    r.run(
        "sh",
        &["-c".into(), format!("command -v {prog} >/dev/null 2>&1")],
        None,
        &[],
    )
    .map(|o| o.ok())
    .unwrap_or(false)
}

/// Read-only (the self-test seals and unseals a throw-away value in a temp dir; nothing persistent is created).
pub fn preflight(r: &dyn Runner) -> Preflight {
    let mut p = Preflight {
        tpm: tpm::present(),
        tools_missing: vec![],
        selftest: String::new(),
        zfs: false,
        secureboot: Default::default(),
        issues: vec![],
        warnings: vec![],
    };
    for t in TOOLS {
        if !have(r, t) {
            p.tools_missing.push(t.into());
        }
    }
    p.zfs = have(r, "zfs");
    if !p.tpm {
        p.issues.push(
            "no TPM 2.0 on this machine (no /dev/tpmrm0): there is nothing to seal the key to"
                .into(),
        );
    }
    if !p.tools_missing.is_empty() {
        p.issues.push(format!(
            "tpm2-tools are not installed ({}): emerge app-crypt/tpm2-tools",
            p.tools_missing.join(", ")
        ));
    }
    if !p.zfs {
        p.issues
            .push("zfs is not installed: the vault is an encrypted ZFS dataset".into());
    }
    if p.tpm && p.tools_missing.is_empty() {
        match Tpm::new(r).and_then(|t| {
            let d = tempfile::tempdir()?;
            let spec = pcr::DEFAULT_SPEC;
            t.seal(b"horcrux-selftest", spec, d.path())?;
            let back = t.unseal(spec, d.path())?;
            if back != b"horcrux-selftest" {
                return err("the TPM returned a different value than was sealed");
            }
            p.secureboot = attest::secureboot_now(Some(&t));
            Ok(())
        }) {
            Ok(()) => p.selftest = "a working TPM 2.0: sealed and unsealed a test value".into(),
            Err(e) => {
                p.selftest = format!("failed: {e}");
                p.issues.push(format!("the TPM self-test failed ({e})"));
            }
        }
    }
    if p.tpm && !p.secureboot.ok && p.issues.is_empty() {
        p.warnings.push(format!("Secure Boot is not fully active ({}): the sealed key then protects against a stolen DISK only; another operating system started on this machine would get the key. `enable` needs --accept-no-secureboot", p.secureboot.why));
    }
    p
}

pub struct EnableOpts<'a> {
    pub dir: &'a Path,
    pub dataset: String,
    pub mountpoint: String,
    pub pcrs: String,
    pub accept_no_secureboot: bool,
    pub enable_service: bool,
}

#[derive(Debug, Serialize)]
pub struct Enabled {
    pub recovery_key: String,
    pub dataset: String,
    pub mountpoint: String,
    pub pcr: String,
    pub weak: bool,
    pub notes: Vec<String>,
}

pub fn pool_of(dataset: &str) -> Option<&str> {
    let (p, rest) = dataset.split_once('/')?;
    if p.is_empty()
        || rest.is_empty()
        || dataset.contains("..")
        || !dataset
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/_-.:".contains(c))
    {
        return None;
    }
    Some(p)
}

pub fn enable(r: &dyn Runner, o: &EnableOpts) -> Result<Enabled> {
    let spec = pcr::spec(&o.pcrs)?;
    if pool_of(&o.dataset).is_none() {
        return err(format!(
            "{:?} is not a dataset name like rpool/horcrux-vault",
            o.dataset
        ));
    }
    if !o.mountpoint.starts_with('/') || o.mountpoint.contains("..") {
        return err("the mountpoint must be an absolute path");
    }
    let existing = state::load(o.dir)?;
    if let Some(s) = &existing {
        if s.enabled {
            return err(format!("already enabled for {} (use `reseal` to change the policy, `disable` to remove it)", s.dataset));
        }
    }
    let pf = preflight(r);
    if !pf.ok() {
        return err(format!("cannot enable: {}", pf.issues.join("; ")));
    }
    let weak = !pf.secureboot.ok;
    if weak && !o.accept_no_secureboot {
        return err(format!("refused: {}. A key sealed without Secure Boot is released to any operating system started on this machine, which would only look like protection. Enable Secure Boot (user mode, keys enrolled) and run this again, or accept disk-theft-only protection with --accept-no-secureboot", pf.secureboot.why));
    }
    let tpm = Tpm::new(r)?;
    let ds_exists = zfs(r, &["list", "-H", "-o", "name", &o.dataset], None)?.ok();
    // resume after a power cut: a pending state for the same dataset; otherwise the dataset must not exist (we never take one over)
    let resume = matches!(&existing, Some(s) if s.pending && s.dataset == o.dataset);
    let key;
    let mut st;
    if resume {
        st = existing.unwrap();
        key = String::from_utf8_lossy(&tpm.unseal(&st.pcr, &st.blob_dir(o.dir))?).into_owned();
    } else {
        if ds_exists {
            return err(format!("{} already exists: this will not take over a dataset that holds data (choose another name)", o.dataset));
        }
        key = new_key()?;
        st = State {
            enabled: false,
            pending: true,
            mode: "vault".into(),
            dataset: o.dataset.clone(),
            mountpoint: o.mountpoint.clone(),
            pcr: spec.clone(),
            secureboot_bound: !weak,
            weak_reason: if weak {
                pf.secureboot.why.clone()
            } else {
                String::new()
            },
            sealed_at: state::unix_now(),
            generation: 1,
            ..Default::default()
        };
        let bd = st.blob_dir(o.dir);
        std::fs::create_dir_all(&bd)?;
        tpm.seal(key.as_bytes(), &spec, &bd)?;
        for f in ["key.pub", "key.priv"] {
            let _ = std::fs::set_permissions(
                bd.join(f),
                std::os::unix::fs::PermissionsExt::from_mode(0o600),
            );
        }
        let back = tpm.unseal(&spec, &bd)?;
        if back != key.as_bytes() {
            return err("the TPM returned a different key than was sealed: nothing was created");
        }
        state::save(o.dir, &st)?; // pending: the key is recoverable from the TPM before the dataset exists
    }
    if !ds_exists {
        zfs_ok(
            r,
            &[
                "create",
                "-o",
                "encryption=aes-256-gcm",
                "-o",
                "keyformat=hex",
                "-o",
                "keylocation=prompt",
                "-o",
                "canmount=noauto",
                "-o",
                &format!("mountpoint={}", o.mountpoint),
                &o.dataset,
            ],
            Some(format!("{key}\n").as_bytes()),
        )?;
    }
    // prove the sealed key opens the dataset: lock it, load the key from the unsealed blob, mount
    let _ = zfs(r, &["unmount", &o.dataset], None);
    let _ = zfs(r, &["unload-key", &o.dataset], None);
    let k2 = tpm.unseal(&spec, &st.blob_dir(o.dir))?;
    zfs_ok(
        r,
        &["load-key", &o.dataset],
        Some(&[&k2[..], b"\n"].concat()),
    )?;
    zfs_ok(r, &["mount", &o.dataset], None)?;
    let b = attest::collect(&tpm, &attest::new_nonce()?, false)?;
    st.golden = Some(attest::golden_from(&b));
    st.enabled = true;
    st.pending = false;
    state::save(o.dir, &st)?;
    let mut notes = vec![format!(
        "dataset {} is encrypted, mounted at {}; its key is sealed to the TPM (policy {spec})",
        o.dataset, o.mountpoint
    )];
    if o.enable_service {
        match enable_service(r) {
            Ok(m) => notes.push(m),
            Err(e) => notes.push(format!("the unlock service was NOT enabled ({e}): enable it yourself, otherwise the vault stays locked after a reboot")),
        }
    }
    if weak {
        notes.push(format!(
            "disk-theft protection only (accepted by you): {}",
            pf.secureboot.why
        ));
    }
    Ok(Enabled {
        recovery_key: key,
        dataset: o.dataset.clone(),
        mountpoint: o.mountpoint.clone(),
        pcr: spec,
        weak,
        notes,
    })
}

pub fn enable_service(r: &dyn Runner) -> Result<String> {
    if have(r, "systemctl") && Path::new("/run/systemd/system").exists() {
        let o = r.run(
            "systemctl",
            &["enable".into(), format!("{SERVICE}.service")],
            None,
            &[],
        )?;
        return if o.ok() {
            Ok(format!("enabled {SERVICE}.service (systemd)"))
        } else {
            err(o.stderr.trim().to_string())
        };
    }
    if have(r, "rc-update") {
        let o = r.run(
            "rc-update",
            &["add".into(), SERVICE.into(), "default".into()],
            None,
            &[],
        )?;
        return if o.ok() || o.stderr.contains("already installed") {
            Ok(format!(
                "enabled {SERVICE} in the default runlevel (OpenRC)"
            ))
        } else {
            err(o.stderr.trim().to_string())
        };
    }
    err("neither systemctl nor rc-update found")
}

pub fn disable_service(r: &dyn Runner) {
    if have(r, "systemctl") && Path::new("/run/systemd/system").exists() {
        let _ = r.run(
            "systemctl",
            &["disable".into(), format!("{SERVICE}.service")],
            None,
            &[],
        );
    } else if have(r, "rc-update") {
        let _ = r.run(
            "rc-update",
            &["del".into(), SERVICE.into(), "default".into()],
            None,
            &[],
        );
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "outcome", content = "detail")]
pub enum Unlock {
    NotEnabled,
    AlreadyUnlocked,
    Unlocked,
    /// the vault stays locked: the reason in plain words; the recovery key unlocks it
    Locked(String),
}

fn keystatus(r: &dyn Runner, ds: &str) -> Result<String> {
    Ok(
        zfs_ok(r, &["get", "-H", "-o", "value", "keystatus", ds], None)?
            .text()
            .trim()
            .to_string(),
    )
}

fn mounted(r: &dyn Runner, ds: &str) -> bool {
    zfs(r, &["get", "-H", "-o", "value", "mounted", ds], None)
        .map(|o| o.ok() && o.text().trim() == "yes")
        .unwrap_or(false)
}

fn load_and_mount(r: &dyn Runner, ds: &str, key: &[u8]) -> Result<()> {
    zfs_ok(r, &["load-key", ds], Some(&[key, b"\n"].concat()))?;
    zfs_ok(r, &["mount", ds], None)?;
    Ok(())
}

/// What the boot service runs. Never prompts, never blocks the boot: a refusal returns `Locked`.
pub fn unlock(r: &dyn Runner, dir: &Path) -> Result<Unlock> {
    let mut st = match state::load(dir)? {
        Some(s) if s.enabled => s,
        _ => return Ok(Unlock::NotEnabled),
    };
    // what is on the EFI partition at THIS boot: `prepare-reboot` compares against it before the next one
    if let Some(esp) = chain::esp() {
        let _ = chain::record(dir, &chain::fingerprint(&esp));
    }
    let ks = match keystatus(r, &st.dataset) {
        Ok(k) => k,
        Err(e) => {
            return Ok(Unlock::Locked(format!(
                "cannot read the dataset {}: {e}",
                st.dataset
            )))
        }
    };
    if ks == "available" {
        if !mounted(r, &st.dataset) {
            if let Err(e) = zfs_ok(r, &["mount", &st.dataset], None) {
                return Ok(Unlock::Locked(e.to_string()));
            }
        }
        return Ok(Unlock::AlreadyUnlocked);
    }
    let tpm = Tpm::new(r)?;
    let mut via_next = None;
    let key = match tpm.unseal(&st.pcr, &st.blob_dir(dir)) {
        Ok(k) => k,
        Err(e) => match unseal_next_boot(&tpm, dir, &st) {
            Some((k, label)) => {
                via_next = Some(label);
                k
            }
            None => return Ok(Unlock::Locked(format!("{e}. The vault stays locked; unlock it with the recovery key: `horcrux measured unlock --recovery-key-file FILE`"))),
        },
    };
    match load_and_mount(r, &st.dataset, &key) {
        Ok(()) => {
            if let Some(label) = via_next {
                // the first good boot of the new boot files: seal to what the TPM holds now, drop the prepared copies
                let spec = st.pcr.clone();
                match commit_generation(&tpm, dir, &mut st, &spec, &key) {
                    Ok(()) => eprintln!("horcrux-measured: opened with the copy prepared for the new boot files ({label}); sealed again to this boot, the prepared copies are removed"),
                    Err(e) => eprintln!("horcrux-measured: opened with the prepared copy ({label}) but could not seal again: {e}; run `horcrux measured reseal`"),
                }
            } else if !st.next_boot.is_empty() {
                drop_next_boot(dir, &mut st);
            }
            Ok(Unlock::Unlocked)
        }
        Err(e) => Ok(Unlock::Locked(format!(
            "the unsealed key did not unlock {}: {e}",
            st.dataset
        ))),
    }
}

/// the first prepared copy (src/predict.rs) that unseals under the PCRs of this boot
fn unseal_next_boot(tpm: &Tpm, dir: &Path, st: &state::State) -> Option<(Vec<u8>, String)> {
    st.next_boot.iter().find_map(|nb| {
        tpm.unseal(&st.pcr, &dir.join("blobs").join(&nb.dir))
            .ok()
            .map(|k| (k, nb.label.clone()))
    })
}

fn drop_next_boot(dir: &Path, st: &mut state::State) {
    for nb in &st.next_boot {
        let _ = std::fs::remove_dir_all(dir.join("blobs").join(&nb.dir));
    }
    st.next_boot.clear();
    st.next_boot_for.clear();
    let _ = state::save(dir, st);
}

/// Where the recovery key is, in words: shown once at enrolment, printable again from the TPM while the system runs.
pub const RECOVERY_WHERE: &str = "The recovery key was shown ONCE when the vault was created (you were asked to keep it OFF this machine). While this system is running, `horcrux measured recovery-key` prints it again; do that before the reboot and keep it somewhere safe. After a reboot that leaves the vault locked, `horcrux measured unlock --recovery-key-file FILE` opens it.";

/// Runs before a reboot (at shutdown, after a kernel or boot-loader package, by hand): when the files on the EFI partition are not the ones that were measured at this boot, the
/// next boot will measure something else into PCR 7. Work out the value(s) it can have (src/predict.rs) and seal the vault key to them as short-lived second copies, so the
/// vault still opens by itself; say so, or say plainly that it may not. Never changes the sealed policy, never fails an update.
pub fn prepare_reboot(r: &dyn Runner, dir: &Path) -> Result<Vec<String>> {
    let mut st = match state::load(dir)? {
        Some(s) if s.enabled => s,
        _ => {
            return Ok(vec![
                "measured unlock is not enabled: nothing to prepare".into()
            ])
        }
    };
    let Some(esp) = chain::esp() else {
        return Ok(vec![
            "no EFI system partition found: the boot files cannot be checked".into(),
        ]);
    };
    let now = chain::fingerprint(&esp);
    let Some(was) = chain::recorded(dir) else {
        chain::record(dir, &now)?;
        return Ok(vec![
            "recorded the boot files of this boot (first check): nothing to compare yet".into(),
        ]);
    };
    let changed = chain::changed(&was, &now);
    if changed.is_empty() {
        return Ok(vec!["the boot files are the same as at this boot: the vault opens by itself at the next boot".into()]);
    }
    let tag = hex::encode(
        ring::digest::digest(
            &ring::digest::SHA256,
            serde_json::to_string(&now)?.as_bytes(),
        )
        .as_ref(),
    );
    if st.next_boot_for == tag && !st.next_boot.is_empty() {
        return Ok(vec![format!("the boot files changed ({}), and the vault key is already prepared for them: the vault opens by itself at the next boot", changed.join(", "))]);
    }
    let mut out = vec![format!(
        "the boot files on the EFI partition changed since this system started ({}). The TPM measures them at the next boot; the sealed vault key was sealed to the measurements of the old ones.",
        changed.join(", ")
    )];
    let cannot = |out: &mut Vec<String>, why: String| {
        out.push(format!(
            "WARNING: {why}. The vault may stay LOCKED after the next boot. {RECOVERY_WHERE}"
        ));
    };
    let tpm = Tpm::new(r)?;
    let key = match tpm.unseal(&st.pcr, &st.blob_dir(dir)) {
        Ok(k) => k,
        Err(e) => {
            cannot(
                &mut out,
                format!("the key does not unseal even now ({e}), so no copy can be prepared"),
            );
            return Ok(out);
        }
    };
    let log = std::env::var("HORCRUX_MEASURED_EVENTLOG")
        .unwrap_or_else(|_| attest::EVENT_LOG.to_string());
    let events = match std::fs::read(&log)
        .map_err(|e| e.to_string())
        .and_then(|b| eventlog::parse(&b).map_err(|e| e.to_string()))
    {
        Ok(e) => e,
        Err(e) => {
            cannot(&mut out, format!("the firmware event log cannot be read ({e}), so the next boot's measurements cannot be predicted"));
            return Ok(out);
        }
    };
    let live = match tpm.pcr_values(&[7]).ok().and_then(|m| m.get(&7).cloned()) {
        Some(v) => v,
        None => {
            cannot(&mut out, "PCR 7 cannot be read".into());
            return Ok(out);
        }
    };
    let levels = chain::loader_levels(&esp, &now);
    let cands = match predict::candidates(&events, &live, &levels) {
        Ok(c) => c,
        Err(e) => {
            cannot(&mut out, e.to_string());
            return Ok(out);
        }
    };
    drop_next_boot(dir, &mut st);
    let mut made = vec![];
    for (i, c) in cands.iter().enumerate() {
        let name = format!("next-{}-{}", st.generation, i);
        let nd = dir.join("blobs").join(&name);
        let _ = std::fs::remove_dir_all(&nd);
        std::fs::create_dir_all(&nd)?;
        match tpm.seal_with(&key, &st.pcr, Some(&c.pcr7), &nd) {
            Ok(()) => made.push(state::NextBoot {
                label: c.label.clone(),
                pcr7: c.pcr7.clone(),
                dir: name,
            }),
            Err(e) => {
                let _ = std::fs::remove_dir_all(&nd);
                out.push(format!("could not prepare one copy ({}): {e}", c.label));
            }
        }
    }
    if made.is_empty() {
        out.push(if cands.is_empty() {
            "PCR 7 is expected to stay the same, so the vault opens by itself at the next boot.".to_string()
        } else {
            format!("WARNING: no copy could be prepared. The vault may stay LOCKED after the next boot. {RECOVERY_WHERE}")
        });
        return Ok(out);
    }
    st.next_boot = made;
    st.next_boot_for = tag;
    state::save(dir, &st)?;
    out.push(format!(
        "prepared {} short-lived sealed cop{} of the vault key for the new boot files (Secure Boot keys unchanged): the vault opens by itself at the next boot, and the copies are removed after it. If the Secure Boot keys change, the vault stays locked as always. {RECOVERY_WHERE}",
        st.next_boot.len(),
        if st.next_boot.len() == 1 { "y" } else { "ies" }
    ));
    Ok(out)
}

pub fn unlock_with_recovery(r: &dyn Runner, dir: &Path, recovery: &str) -> Result<Unlock> {
    let st = match state::load(dir)? {
        Some(s) if s.enabled => s,
        _ => return Ok(Unlock::NotEnabled),
    };
    let k = recovery.trim();
    if k.len() != 64 || !k.chars().all(|c| c.is_ascii_hexdigit()) {
        return err("a recovery key is 64 hex digits");
    }
    if keystatus(r, &st.dataset)? == "available" {
        return Ok(Unlock::AlreadyUnlocked);
    }
    match load_and_mount(r, &st.dataset, k.as_bytes()) {
        Ok(()) => Ok(Unlock::Unlocked),
        Err(e) => Ok(Unlock::Locked(format!(
            "that key does not open {}: {e}",
            st.dataset
        ))),
    }
}

/// Seal `key` as the next generation under `spec`, prove it unseals to the same key, flip the state to it (one atomic rename), keep the previous generation.
fn commit_generation(
    tpm: &Tpm,
    dir: &Path,
    st: &mut state::State,
    spec: &str,
    key: &[u8],
) -> Result<()> {
    let ng = st.generation + 1;
    let nd = dir.join("blobs").join(ng.to_string());
    let _ = std::fs::remove_dir_all(&nd);
    std::fs::create_dir_all(&nd)?;
    tpm.seal(key, spec, &nd)?;
    let back = tpm.unseal(spec, &nd)?;
    if back != key {
        let _ = std::fs::remove_dir_all(&nd);
        return err("the new sealed copy did not unseal to the same key: the old one is kept");
    }
    st.generation = ng;
    st.pcr = spec.to_string();
    st.resealed_at = state::unix_now();
    st.reseals += 1;
    st.next_boot.clear();
    st.next_boot_for.clear();
    state::save(dir, st)?;
    if let Ok(rd) = std::fs::read_dir(dir.join("blobs")) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            let stale = n.starts_with("next-") || n.parse::<u32>().is_ok_and(|n| n + 1 < ng);
            if stale {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "outcome", content = "detail")]
pub enum Reseal {
    NotNeeded,
    Resealed { generation: u32, pcr: String },
}

/// New sealed generation. The key comes from the current blob (or `recovery`, when the PCRs moved and the current blob no longer opens); the new blob is
/// proven before the state flips to it. `pcrs` = a new policy (None = keep the current one).
pub fn reseal(
    r: &dyn Runner,
    dir: &Path,
    pcrs: Option<&str>,
    recovery: Option<&str>,
    force: bool,
) -> Result<Reseal> {
    let mut st = match state::load(dir)? {
        Some(s) if s.enabled => s,
        _ => return err("measured unlock is not enabled"),
    };
    let spec = match pcrs {
        Some(p) => pcr::spec(p)?,
        None => st.pcr.clone(),
    };
    let tpm = Tpm::new(r)?;
    let cur = tpm.unseal(&st.pcr, &st.blob_dir(dir));
    if spec == st.pcr && cur.is_ok() && recovery.is_none() && !force {
        return Ok(Reseal::NotNeeded);
    }
    let key = match (recovery, cur) {
        (Some(k), _) => {
            let k = k.trim().to_string();
            if k.len() != 64 || !k.chars().all(|c| c.is_ascii_hexdigit()) {
                return err("a recovery key is 64 hex digits");
            }
            // the key must be the dataset's key, or we would seal garbage. `zfs load-key -n` checks a key without loading it, but only on a LOCKED dataset
            // (ZFS refuses it on a loaded one), so with the vault open the recovery path is refused: reboot, unlock with the recovery key, then reseal
            if keystatus(r, &st.dataset)
                .map(|s| s == "available")
                .unwrap_or(false)
            {
                return err("the vault is open, so a recovery key cannot be checked against it: reboot (it stays locked), open it with `unlock --recovery-key-file`, then run reseal again");
            }
            let chk = zfs(
                r,
                &["load-key", "-n", &st.dataset],
                Some(format!("{k}\n").as_bytes()),
            )?;
            if !chk.ok() {
                return err("that recovery key does not match the vault: nothing was changed");
            }
            k.into_bytes()
        }
        (None, Ok(k)) => k,
        (None, Err(e)) => {
            return err(format!(
                "{e}; give the recovery key with --recovery-key-file to seal again"
            ))
        }
    };
    commit_generation(&tpm, dir, &mut st, &spec, &key)?;
    let ng = st.generation;
    Ok(Reseal::Resealed {
        generation: ng,
        pcr: spec,
    })
}

/// Runs after every package update (portage hook, kernel postinst): upgrades the state file format, checks that the unlock still works, and SAYS so when it will not.
/// Never changes the policy by itself, never fails the update.
pub fn post_update(r: &dyn Runner, dir: &Path) -> Vec<String> {
    let mut out = vec![];
    let st = match state::load(dir) {
        Ok(Some(s)) if s.enabled => s,
        Ok(_) => return vec!["measured unlock is not enabled: nothing to do".into()],
        Err(e) => return vec![format!("WARNING: measured unlock state unreadable: {e}")],
    };
    if let Ok(txt) = std::fs::read_to_string(dir.join("state.json")) {
        if !txt.contains(&format!("\"schema_version\": {}", state::SCHEMA)) {
            match state::save(dir, &st) {
                Ok(()) => out.push(format!("state file upgraded to schema {}", state::SCHEMA)),
                Err(e) => out.push(format!("WARNING: could not upgrade the state file: {e}")),
            }
        }
    }
    match Tpm::new(r).and_then(|t| t.unseal(&st.pcr, &st.blob_dir(dir))) {
        Ok(_) => out.push(format!("the vault key still unseals under policy {}: the next boot unlocks by itself", st.pcr)),
        Err(e) => out.push(format!("WARNING: {e}. The vault will NOT unlock by itself at the next boot: keep the recovery key at hand, then run `horcrux measured reseal --recovery-key-file FILE`")),
    }
    out
}

/// Remove the sealed copies and the boot service. The dataset stays as it is (encrypted, unlocked until reboot); its recovery key is then the only way in.
pub fn disable(r: &dyn Runner, dir: &Path) -> Result<()> {
    let st = match state::load(dir)? {
        Some(s) => s,
        None => return err("measured unlock is not enabled"),
    };
    disable_service(r);
    let _ = std::fs::remove_dir_all(dir.join("blobs"));
    let mut st = st;
    st.enabled = false;
    st.pending = false;
    state::save(dir, &st)
}

#[derive(Debug, Serialize)]
pub struct Status {
    pub schema_version: u32,
    pub enabled: bool,
    pub dataset: String,
    pub mountpoint: String,
    pub pcr: String,
    pub secureboot_bound: bool,
    pub weak_reason: String,
    pub sealed_at: i64,
    pub resealed_at: i64,
    pub reseals: u32,
    pub keystatus: String,
    pub mounted: bool,
    pub unseals_now: Option<bool>,
    pub has_baseline: bool,
    pub tpm_present: bool,
}

pub fn status(r: &dyn Runner, dir: &Path, check_tpm: bool) -> Result<Status> {
    let st = state::load(dir)?.unwrap_or_default();
    let on = st.enabled;
    let (ks, mt) = if on {
        (
            keystatus(r, &st.dataset).unwrap_or_else(|_| "unknown".into()),
            mounted(r, &st.dataset),
        )
    } else {
        (String::new(), false)
    };
    let unseals = if on && check_tpm {
        Some(
            Tpm::new(r)
                .and_then(|t| t.unseal(&st.pcr, &st.blob_dir(dir)))
                .is_ok(),
        )
    } else {
        None
    };
    Ok(Status {
        schema_version: state::SCHEMA,
        enabled: on,
        dataset: st.dataset.clone(),
        mountpoint: st.mountpoint.clone(),
        pcr: st.pcr.clone(),
        secureboot_bound: st.secureboot_bound,
        weak_reason: st.weak_reason.clone(),
        sealed_at: st.sealed_at,
        resealed_at: st.resealed_at,
        reseals: st.reseals,
        keystatus: ks,
        mounted: mt,
        unseals_now: unseals,
        has_baseline: st.golden.is_some(),
        tpm_present: tpm::present(),
    })
}

pub fn recovery_key(r: &dyn Runner, dir: &Path) -> Result<String> {
    let st = match state::load(dir)? {
        Some(s) if s.enabled => s,
        _ => return err("measured unlock is not enabled"),
    };
    let k = Tpm::new(r)?.unseal(&st.pcr, &st.blob_dir(dir))?;
    Ok(String::from_utf8_lossy(&k).into_owned())
}

#[cfg(test)]
mod tests;
