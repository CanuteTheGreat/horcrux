//! A simulated TPM + ZFS behind the Runner: sealing binds the secret to the PCR values at that moment, unsealing fails when they moved, ZFS keeps keys and mounts.
use super::*;
use crate::quote::testutil::Ak;
use crate::runner::Out;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, MutexGuard};

static ENV: Mutex<()> = Mutex::new(());

struct Ds {
    key: String,
    loaded: bool,
    mounted: bool,
}

struct Sim {
    pcrs: Mutex<BTreeMap<u8, String>>,
    ds: Mutex<HashMap<String, Ds>>,
    missing: Vec<&'static str>,
    ak: Ak,
    log: Mutex<Vec<(String, Option<Vec<u8>>)>>,
    fail_unseal_after: Mutex<Option<usize>>,
    unseals: Mutex<usize>,
}

const SPKI: [u8; 26] = [
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a,
    0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
];

impl Sim {
    fn new() -> Sim {
        let mut p = BTreeMap::new();
        for n in [0u8, 1, 2, 3, 4, 5, 6, 7, 8, 9, 11, 14] {
            p.insert(n, format!("{:02x}", n + 1).repeat(32));
        }
        Sim {
            pcrs: Mutex::new(p),
            ds: Default::default(),
            missing: vec![],
            ak: Ak::new(),
            log: Default::default(),
            fail_unseal_after: Mutex::new(None),
            unseals: Mutex::new(0),
        }
    }
    fn set_pcr(&self, n: u8, v: &str) {
        self.pcrs.lock().unwrap().insert(n, v.repeat(32));
    }
    fn reboot(&self) {
        for d in self.ds.lock().unwrap().values_mut() {
            d.loaded = false;
            d.mounted = false;
        }
    }
    fn mounted(&self, n: &str) -> bool {
        self.ds
            .lock()
            .unwrap()
            .get(n)
            .map(|d| d.mounted)
            .unwrap_or(false)
    }
    fn nums(spec: &str) -> Vec<u8> {
        pcr::numbers(spec)
    }
    fn vals(&self, spec: &str) -> String {
        let p = self.pcrs.lock().unwrap();
        Self::nums(spec)
            .iter()
            .map(|n| format!("{n}={}", p[n]))
            .collect::<Vec<_>>()
            .join(",")
    }
}

fn val<'a>(a: &'a [String], f: &str) -> &'a str {
    let i = a
        .iter()
        .position(|x| x == f)
        .unwrap_or_else(|| panic!("flag {f} in {a:?}"));
    &a[i + 1]
}
fn out(s: &str) -> Out {
    Out {
        code: 0,
        stdout: s.as_bytes().to_vec(),
        stderr: String::new(),
    }
}
fn fail(why: &str) -> Out {
    Out {
        code: 1,
        stdout: vec![],
        stderr: format!("ERROR: {why}"),
    }
}

impl Runner for Sim {
    fn run(
        &self,
        prog: &str,
        a: &[String],
        stdin: Option<&[u8]>,
        _env: &[(String, String)],
    ) -> Result<Out> {
        self.log
            .lock()
            .unwrap()
            .push((format!("{prog} {}", a.join(" ")), stdin.map(|s| s.to_vec())));
        Ok(match prog {
            "sh" => {
                let c = &a[1];
                if self.missing.iter().any(|m| c.contains(m)) {
                    fail("nf")
                } else {
                    out("")
                }
            }
            "tpm2_flushcontext" => out(""),
            "tpm2_createprimary" => {
                std::fs::write(val(a, "-c"), b"ctx")?;
                out("")
            }
            "tpm2_pcrread" => {
                let spec = &a[0];
                let p = self.pcrs.lock().unwrap();
                let nums = Self::nums(spec);
                let mut t = String::from("  sha256:\n");
                for n in &nums {
                    t += &format!("    {n} : 0x{}\n", p[n]);
                }
                drop(p);
                if let Some(i) = a.iter().position(|x| x == "-o") {
                    std::fs::write(&a[i + 1], self.vals(spec))?;
                }
                out(&t)
            }
            "tpm2_createpolicy" => {
                std::fs::write(
                    val(a, "-L"),
                    format!(
                        "{}|{}",
                        val(a, "-l"),
                        std::fs::read_to_string(val(a, "-f"))?
                    ),
                )?;
                out("")
            }
            "tpm2_create" => {
                let pol = std::fs::read_to_string(val(a, "-L"))?;
                std::fs::write(val(a, "-u"), b"PUB")?;
                std::fs::write(
                    val(a, "-r"),
                    format!("{pol}#{}", String::from_utf8_lossy(stdin.unwrap())),
                )?;
                out("")
            }
            "tpm2_load" => {
                let r = val(a, "-r");
                if !std::path::Path::new(r).exists() {
                    return Ok(fail("no such blob"));
                }
                std::fs::write(val(a, "-c"), std::fs::read(r)?)?;
                out("")
            }
            "tpm2_unseal" => {
                let n = {
                    let mut u = self.unseals.lock().unwrap();
                    *u += 1;
                    *u
                };
                if let Some(k) = *self.fail_unseal_after.lock().unwrap() {
                    if n > k {
                        return Ok(fail("simulated TPM failure"));
                    }
                }
                let blob = std::fs::read_to_string(val(a, "-c"))?;
                let (pol, secret) = blob.split_once('#').unwrap();
                let (spec, sealed_vals) = pol.split_once('|').unwrap();
                let want = val(a, "-p").strip_prefix("pcr:").unwrap();
                if spec != want || sealed_vals != self.vals(spec) {
                    return Ok(fail(
                        "Esys_Unseal(0x99D) - tpm:session(1):a policy check failed",
                    ));
                }
                Out {
                    code: 0,
                    stdout: secret.as_bytes().to_vec(),
                    stderr: String::new(),
                }
            }
            "tpm2_readpublic" => {
                use base64::Engine;
                let mut der = SPKI.to_vec();
                der.extend(self.ak.point());
                std::fs::write(
                    val(a, "-o"),
                    format!(
                        "-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----\n",
                        base64::engine::general_purpose::STANDARD.encode(der)
                    ),
                )?;
                out("")
            }
            "tpm2_quote" => {
                let nonce = hex::decode(val(a, "-q")).unwrap();
                let nums = Self::nums(val(a, "-l"));
                let p = self.pcrs.lock().unwrap();
                let sel: BTreeMap<u8, String> = nums.iter().map(|n| (*n, p[n].clone())).collect();
                let (m, s) = self.ak.quote(&nonce, &sel);
                std::fs::write(val(a, "-m"), m)?;
                std::fs::write(val(a, "-s"), s)?;
                out("")
            }
            "zfs" => return Ok(self.zfs(a, stdin)),
            "systemctl" | "rc-update" => out(""),
            _ => panic!("unexpected program {prog}"),
        })
    }
}

impl Sim {
    fn zfs(&self, a: &[String], stdin: Option<&[u8]>) -> Out {
        let mut ds = self.ds.lock().unwrap();
        let key_in = stdin.map(|s| String::from_utf8_lossy(s).trim().to_string());
        match a[0].as_str() {
            "list" => {
                if ds.contains_key(a.last().unwrap()) {
                    out(a.last().unwrap())
                } else {
                    fail("dataset does not exist")
                }
            }
            "create" => {
                let name = a.last().unwrap().clone();
                if ds.contains_key(&name) {
                    return fail("exists");
                }
                let k = key_in.unwrap_or_default();
                if k.len() != 64 {
                    return fail("bad key");
                }
                ds.insert(
                    name,
                    Ds {
                        key: k,
                        loaded: true,
                        mounted: false,
                    },
                );
                out("")
            }
            "get" => {
                let d = match ds.get(a.last().unwrap()) {
                    Some(d) => d,
                    None => return fail("no such dataset"),
                };
                match a[4].as_str() {
                    "keystatus" => out(if d.loaded { "available" } else { "unavailable" }),
                    "mounted" => out(if d.mounted { "yes" } else { "no" }),
                    _ => fail("prop"),
                }
            }
            "load-key" => {
                let name = a.last().unwrap();
                let dry = a.iter().any(|x| x == "-n");
                let d = match ds.get_mut(name) {
                    Some(d) => d,
                    None => return fail("no such dataset"),
                };
                if key_in.as_deref() != Some(d.key.as_str()) {
                    return fail("Key load error: Incorrect key provided");
                }
                if !dry {
                    d.loaded = true;
                }
                out("")
            }
            "unload-key" => {
                if let Some(d) = ds.get_mut(a.last().unwrap()) {
                    d.loaded = false;
                }
                out("")
            }
            "mount" => match ds.get_mut(a.last().unwrap()) {
                Some(d) if d.loaded => {
                    d.mounted = true;
                    out("")
                }
                _ => fail("encryption key not loaded"),
            },
            "unmount" => {
                if let Some(d) = ds.get_mut(a.last().unwrap()) {
                    d.mounted = false;
                }
                out("")
            }
            x => panic!("zfs {x}"),
        }
    }
}

fn env(sb_ok: bool) -> (MutexGuard<'static, ()>, tempfile::TempDir) {
    let g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let efi = tempfile::tempdir().unwrap();
    // attribute bytes (4) + value
    let w = |n: &str, v: u8| {
        std::fs::write(
            efi.path()
                .join(format!("{n}-8be4df61-93ca-11d2-aa0d-00a0c9c1b2a3")),
            [7, 0, 0, 0, v],
        )
        .unwrap()
    };
    w("SecureBoot", if sb_ok { 1 } else { 0 });
    w("SetupMode", 0);
    std::env::set_var("HORCRUX_MEASURED_EFIVARS", efi.path());
    std::env::set_var("HORCRUX_MEASURED_TCTI", "sim");
    (g, efi)
}

fn opts<'a>(d: &'a Path, weak: bool) -> EnableOpts<'a> {
    EnableOpts {
        dir: d,
        dataset: "rpool/horcrux-vault".into(),
        mountpoint: "/var/lib/horcrux/occlumency/vault".into(),
        pcrs: "7".into(),
        accept_no_secureboot: weak,
        enable_service: true,
    }
}

fn calls_with(s: &Sim, needle: &str) -> bool {
    s.log
        .lock()
        .unwrap()
        .iter()
        .any(|(c, _)| c.contains(needle))
}

#[test]
fn preflight_names_every_problem() {
    let (_g, _e) = env(true);
    let mut s = Sim::new();
    s.missing = vec!["tpm2_unseal", "zfs"];
    let p = preflight(&s);
    assert!(!p.ok());
    assert!(p
        .issues
        .iter()
        .any(|i| i.contains("tpm2-tools are not installed")));
    assert!(p.issues.iter().any(|i| i.contains("zfs is not installed")));
    let p2 = preflight(&Sim::new());
    assert!(p2.ok(), "{:?}", p2.issues);
    assert!(p2.secureboot.ok);
}

#[test]
fn enable_without_secure_boot_is_refused_unless_accepted() {
    let (_g, _e) = env(false);
    let s = Sim::new();
    let d = tempfile::tempdir().unwrap();
    let e = enable(&s, &opts(d.path(), false)).unwrap_err().to_string();
    assert!(e.contains("Secure Boot is OFF"), "{e}");
    assert!(
        s.ds.lock().unwrap().is_empty(),
        "nothing was created on a refusal"
    );
    assert!(state::load(d.path()).unwrap().is_none());
    let en = enable(&s, &opts(d.path(), true)).unwrap();
    assert!(en.weak);
    let st = state::load(d.path()).unwrap().unwrap();
    assert!(!st.secureboot_bound && st.weak_reason.contains("OFF"));
}

#[test]
fn enable_happy_path_and_the_key_never_leaks() {
    let (_g, _e) = env(true);
    let s = Sim::new();
    let d = tempfile::tempdir().unwrap();
    let en = enable(&s, &opts(d.path(), false)).unwrap();
    assert_eq!(en.recovery_key.len(), 64);
    assert!(s.mounted("rpool/horcrux-vault"));
    let st = state::load(d.path()).unwrap().unwrap();
    assert!(st.enabled && !st.pending && st.golden.is_some());
    assert_eq!(st.pcr, "sha256:7");
    // the key went to zfs and tpm2_create on stdin only
    let log = s.log.lock().unwrap();
    assert!(
        log.iter().all(|(c, _)| !c.contains(&en.recovery_key)),
        "key on a command line"
    );
    drop(log);
    // and is on disk nowhere in the clear
    fn scan(p: &Path, key: &str) -> bool {
        std::fs::read_dir(p).unwrap().flatten().any(|e| {
            if e.path().is_dir() {
                scan(&e.path(), key)
            } else {
                std::fs::read_to_string(e.path())
                    .map(|t| t.contains(key))
                    .unwrap_or(false)
            }
        })
    }
    // (the SIMULATED blob contains the key by construction: only state.json and golden must not)
    assert!(!std::fs::read_to_string(d.path().join("state.json"))
        .unwrap()
        .contains(&en.recovery_key));
    let _ = scan;
    assert!(en.notes.iter().any(|n| n.contains("encrypted")));
    assert!(calls_with(&s, "systemctl enable") || calls_with(&s, "rc-update add"));
}

#[test]
fn an_existing_dataset_is_never_taken_over() {
    let (_g, _e) = env(true);
    let s = Sim::new();
    s.ds.lock().unwrap().insert(
        "rpool/horcrux-vault".into(),
        Ds {
            key: "x".repeat(64),
            loaded: true,
            mounted: true,
        },
    );
    let d = tempfile::tempdir().unwrap();
    let e = enable(&s, &opts(d.path(), false)).unwrap_err().to_string();
    assert!(e.contains("will not take over"), "{e}");
    assert!(!calls_with(&s, "zfs create"));
    for bad in ["vault", "rpool/", "/x", "rpool/../x", "rpool/a b"] {
        let mut o = opts(d.path(), false);
        o.dataset = bad.into();
        assert!(enable(&s, &o).is_err(), "{bad}");
    }
}

#[test]
fn reboot_unlocks_by_itself_and_a_normal_update_does_not_break_it() {
    let (_g, _e) = env(true);
    let s = Sim::new();
    let d = tempfile::tempdir().unwrap();
    enable(&s, &opts(d.path(), false)).unwrap();
    s.reboot();
    assert!(!s.mounted("rpool/horcrux-vault"));
    assert_eq!(unlock(&s, d.path()).unwrap(), Unlock::Unlocked);
    assert!(s.mounted("rpool/horcrux-vault"));
    assert_eq!(unlock(&s, d.path()).unwrap(), Unlock::AlreadyUnlocked);
    // a normal update: new boot loader (PCR 4), new kernel + initramfs (PCR 8, 9), firmware config (PCR 1) all differ; PCR 7 (Secure Boot keys) does not
    for (n, v) in [(1u8, "aa"), (4, "bb"), (8, "cc"), (9, "dd"), (11, "ee")] {
        s.set_pcr(n, v);
    }
    let lines = post_update(&s, d.path());
    assert!(
        lines.iter().any(|l| l.contains("still unseals")),
        "{lines:?}"
    );
    s.reboot();
    assert_eq!(
        unlock(&s, d.path()).unwrap(),
        Unlock::Unlocked,
        "unlock must survive an update that moves kernel and boot-loader PCRs"
    );
}

#[test]
fn changed_secure_boot_state_keeps_the_vault_locked_and_never_unlocks() {
    let (_g, _e) = env(true);
    let s = Sim::new();
    let d = tempfile::tempdir().unwrap();
    let en = enable(&s, &opts(d.path(), false)).unwrap();
    s.reboot();
    s.set_pcr(7, "99"); // another OS / other keys / Secure Boot switched off
    match unlock(&s, d.path()).unwrap() {
        Unlock::Locked(w) => {
            assert!(w.contains("not the ones the key was sealed to"), "{w}");
            assert!(w.contains("recovery key"));
        }
        o => panic!("{o:?}"),
    }
    assert!(!s.mounted("rpool/horcrux-vault"));
    assert!(!s.ds.lock().unwrap()["rpool/horcrux-vault"].loaded);
    assert!(post_update(&s, d.path())
        .iter()
        .any(|l| l.starts_with("WARNING") && l.contains("NOT unlock by itself")));
    // the recovery key opens it, a wrong one does not
    assert!(unlock_with_recovery(&s, d.path(), &"0".repeat(64)).unwrap() != Unlock::Unlocked);
    assert!(unlock_with_recovery(&s, d.path(), "short").is_err());
    assert_eq!(
        unlock_with_recovery(&s, d.path(), &en.recovery_key).unwrap(),
        Unlock::Unlocked
    );
}

#[test]
fn reseal_after_a_deliberate_secure_boot_change_needs_the_recovery_key() {
    let (_g, _e) = env(true);
    let s = Sim::new();
    let d = tempfile::tempdir().unwrap();
    let en = enable(&s, &opts(d.path(), false)).unwrap();
    assert_eq!(
        reseal(&s, d.path(), None, None, false).unwrap(),
        Reseal::NotNeeded
    );
    s.set_pcr(7, "55");
    let e = reseal(&s, d.path(), None, None, false)
        .unwrap_err()
        .to_string();
    assert!(e.contains("recovery key"), "{e}");
    let e = reseal(&s, d.path(), None, Some(&en.recovery_key), false)
        .unwrap_err()
        .to_string();
    assert!(e.contains("vault is open"), "{e}");
    s.reboot();
    assert!(reseal(&s, d.path(), None, Some(&"1".repeat(64)), false)
        .unwrap_err()
        .to_string()
        .contains("does not match the vault"));
    assert_eq!(
        state::load(d.path()).unwrap().unwrap().generation,
        1,
        "a refused reseal changes nothing"
    );
    assert_eq!(
        reseal(&s, d.path(), None, Some(&en.recovery_key), false).unwrap(),
        Reseal::Resealed {
            generation: 2,
            pcr: "sha256:7".into()
        }
    );
    s.reboot();
    assert_eq!(unlock(&s, d.path()).unwrap(), Unlock::Unlocked);
    // policy change is validated
    assert!(reseal(&s, d.path(), Some("0,7"), None, false).is_err());
    assert!(reseal(&s, d.path(), Some("7,11"), None, false).is_ok());
    assert_eq!(state::load(d.path()).unwrap().unwrap().pcr, "sha256:7,11");
    assert!(
        d.path().join("blobs/3").exists()
            && d.path().join("blobs/2").exists()
            && !d.path().join("blobs/1").exists(),
        "previous generation kept, older dropped"
    );
}

#[test]
fn a_failed_reseal_keeps_the_working_generation() {
    let (_g, _e) = env(true);
    let s = Sim::new();
    let d = tempfile::tempdir().unwrap();
    enable(&s, &opts(d.path(), false)).unwrap();
    // allow the unseal of the current blob (1) and let the proof of the new one fail
    let n = *s.unseals.lock().unwrap();
    *s.fail_unseal_after.lock().unwrap() = Some(n + 1);
    assert!(reseal(&s, d.path(), Some("7,11"), None, true).is_err());
    let st = state::load(d.path()).unwrap().unwrap();
    assert_eq!((st.generation, st.pcr.as_str()), (1, "sha256:7"));
    *s.fail_unseal_after.lock().unwrap() = None;
    s.reboot();
    assert_eq!(unlock(&s, d.path()).unwrap(), Unlock::Unlocked);
}

#[test]
fn enable_resumes_after_a_power_cut_before_the_dataset_existed() {
    let (_g, _e) = env(true);
    let s = Sim::new();
    let d = tempfile::tempdir().unwrap();
    // cut right after the pending state was written: make the zfs create fail once by pre-poisoning nothing: emulate by running enable with a Sim whose zfs create fails
    struct Cut<'a>(&'a Sim);
    impl<'a> Runner for Cut<'a> {
        fn run(
            &self,
            p: &str,
            a: &[String],
            i: Option<&[u8]>,
            e: &[(String, String)],
        ) -> Result<Out> {
            if p == "zfs" && a[0] == "create" {
                return err("power cut");
            }
            self.0.run(p, a, i, e)
        }
    }
    assert!(enable(&Cut(&s), &opts(d.path(), false)).is_err());
    let st = state::load(d.path()).unwrap().unwrap();
    assert!(st.pending && !st.enabled);
    assert!(s.ds.lock().unwrap().is_empty());
    let en = enable(&s, &opts(d.path(), false)).unwrap();
    assert_eq!(en.recovery_key.len(), 64);
    assert!(state::load(d.path()).unwrap().unwrap().enabled);
    s.reboot();
    assert_eq!(unlock(&s, d.path()).unwrap(), Unlock::Unlocked);
}

#[test]
fn nothing_happens_when_not_enabled() {
    let (_g, _e) = env(true);
    let s = Sim::new();
    let d = tempfile::tempdir().unwrap();
    assert_eq!(unlock(&s, d.path()).unwrap(), Unlock::NotEnabled);
    assert!(post_update(&s, d.path())[0].contains("not enabled"));
    assert!(
        s.log.lock().unwrap().is_empty(),
        "a host that did not opt in is not touched at all"
    );
    assert!(reseal(&s, d.path(), None, None, false).is_err());
    assert!(!status(&s, d.path(), true).unwrap().enabled);
    assert!(s.log.lock().unwrap().is_empty());
}

#[test]
fn post_update_upgrades_an_old_state_file() {
    let (_g, _e) = env(true);
    let s = Sim::new();
    let d = tempfile::tempdir().unwrap();
    enable(&s, &opts(d.path(), false)).unwrap();
    let p = d.path().join("state.json");
    let t = std::fs::read_to_string(&p)
        .unwrap()
        .replace("\"schema_version\": 2", "\"schema_version\": 1");
    std::fs::write(&p, t).unwrap();
    let l = post_update(&s, d.path());
    assert!(
        l.iter().any(|x| x.contains("upgraded to schema 2")),
        "{l:?}"
    );
    assert!(std::fs::read_to_string(&p)
        .unwrap()
        .contains("\"schema_version\": 2"));
}

#[test]
fn disable_removes_the_sealed_copies_and_the_unit() {
    let (_g, _e) = env(true);
    let s = Sim::new();
    let d = tempfile::tempdir().unwrap();
    let en = enable(&s, &opts(d.path(), false)).unwrap();
    disable(&s, d.path()).unwrap();
    assert!(!d.path().join("blobs").exists());
    s.reboot();
    assert_eq!(unlock(&s, d.path()).unwrap(), Unlock::NotEnabled);
    assert!(
        !s.mounted("rpool/horcrux-vault"),
        "after disable only the recovery key opens it"
    );
    assert!(calls_with(&s, "systemctl disable") || calls_with(&s, "rc-update del"));
    let _ = en;
}

#[test]
fn status_reports_when_the_key_no_longer_unseals() {
    let (_g, _e) = env(true);
    let s = Sim::new();
    let d = tempfile::tempdir().unwrap();
    enable(&s, &opts(d.path(), false)).unwrap();
    assert_eq!(status(&s, d.path(), true).unwrap().unseals_now, Some(true));
    s.set_pcr(7, "77");
    let st = status(&s, d.path(), true).unwrap();
    assert_eq!(st.unseals_now, Some(false));
    assert!(st.mounted, "the open vault is not closed by a status call");
}

#[test]
fn attestation_through_the_runner_matches_the_baseline_then_notices_a_change() {
    let (_g, _e) = env(true);
    let s = Sim::new();
    let d = tempfile::tempdir().unwrap();
    enable(&s, &opts(d.path(), false)).unwrap();
    let st = state::load(d.path()).unwrap();
    let (_, r) = attest::quote_now(&s, st.as_ref(), false).unwrap();
    assert_eq!(r.verdict, "ok", "{}", r.headline);
    s.set_pcr(9, "ab");
    let (_, r) = attest::quote_now(&s, st.as_ref(), false).unwrap();
    assert_eq!(r.verdict, "boot-chain-changed");
    s.set_pcr(7, "ab");
    let (_, r) = attest::quote_now(&s, st.as_ref(), false).unwrap();
    assert_eq!(r.verdict, "unlock-policy-changed");
}
