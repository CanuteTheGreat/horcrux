//! TPM 2.0 operations through tpm2-tools (the same tools and the same deterministic owner-hierarchy primary the installer's `tpmunlock.py` uses).
//! Secrets travel over pipes, never through a file; temporary context files live in a 0700 directory that is removed afterwards.
use crate::runner::{Out, Runner};
use crate::{err, Error, Result};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const DEVICE: &str = "/dev/tpmrm0";
const AK_ATTRS: &str = "fixedtpm|fixedparent|sensitivedataorigin|userwithauth|restricted|sign|noda";
const SEAL_ATTRS: &str = "fixedtpm|fixedparent|noda";

pub struct Tpm<'a> {
    r: &'a dyn Runner,
    env: Vec<(String, String)>,
    work: tempfile::TempDir,
}

/// TCTI to use: `HORCRUX_MEASURED_TCTI` (tests: `swtpm:host=...`), else `TPM2TOOLS_TCTI`, else the kernel's resource-managed device.
pub fn tcti() -> String {
    std::env::var("HORCRUX_MEASURED_TCTI")
        .or_else(|_| std::env::var("TPM2TOOLS_TCTI"))
        .unwrap_or_else(|_| format!("device:{DEVICE}"))
}

/// Is there a TPM we could talk to (the device node, or a test TCTI)?
pub fn present() -> bool {
    std::env::var("HORCRUX_MEASURED_TCTI").is_ok() || Path::new(DEVICE).exists()
}

fn tmp_base() -> PathBuf {
    for d in ["/run", "/dev/shm"] {
        if Path::new(d).is_dir() {
            return PathBuf::from(d);
        }
    }
    // temp-name-ok: last resort only: the folder below is made by tempfile::Builder (random name, mode 0700, create-new), never a fixed name
    std::env::temp_dir()
}

impl<'a> Tpm<'a> {
    pub fn new(r: &'a dyn Runner) -> Result<Tpm<'a>> {
        let work = tempfile::Builder::new()
            .prefix("hx-measured-")
            .tempdir_in(tmp_base())?; // tempdir() creates mode 0700
        Ok(Tpm {
            r,
            env: vec![("TPM2TOOLS_TCTI".into(), tcti())],
            work,
        })
    }

    fn p(&self, n: &str) -> String {
        self.work.path().join(n).to_string_lossy().into_owned()
    }

    fn raw(&self, prog: &str, args: &[&str], stdin: Option<&[u8]>) -> Result<Out> {
        let a: Vec<String> = args.iter().map(|x| x.to_string()).collect();
        let o = self.r.run(prog, &a, stdin, &self.env)?;
        // transient objects and sessions stay loaded after a tool exits when there is no resource manager (swtpm over a socket has 3 session slots): flush, harmless with /dev/tpmrm0
        for f in ["-t", "-l", "-s"] {
            let _ = self
                .r
                .run("tpm2_flushcontext", &[f.to_string()], None, &self.env);
        }
        Ok(o)
    }

    fn tool(&self, prog: &str, args: &[&str], stdin: Option<&[u8]>) -> Result<Out> {
        let o = self.raw(prog, args, stdin)?;
        if !o.ok() {
            let tail = explain(&o.stderr);
            return err(format!("{prog} failed: {tail}"));
        }
        Ok(o)
    }

    /// Values of the given PCRs (sha256 bank), lower-case hex.
    pub fn pcr_values(&self, nums: &[u8]) -> Result<BTreeMap<u8, String>> {
        let spec = format!(
            "sha256:{}",
            nums.iter()
                .map(|x| x.to_string())
                .collect::<Vec<_>>()
                .join(",")
        );
        let o = self.tool("tpm2_pcrread", &[&spec], None)?;
        Ok(parse_pcrread(&o.text()))
    }

    /// Seal `secret` under a PCR policy; writes key.pub and key.priv into `dir`.
    pub fn seal(&self, secret: &[u8], spec: &str, dir: &Path) -> Result<()> {
        self.seal_with(secret, spec, None, dir)
    }

    /// Like [`seal`], but PCR 7 is taken as `pcr7` (hex) instead of what the TPM holds now: a copy that only opens at a boot whose PCR 7 will be that value.
    pub fn seal_with(
        &self,
        secret: &[u8],
        spec: &str,
        pcr7: Option<&str>,
        dir: &Path,
    ) -> Result<()> {
        let prim = self.p("prim.ctx");
        self.tool(
            "tpm2_createprimary",
            &["-C", "o", "-g", "sha256", "-G", "ecc", "-c", &prim],
            None,
        )?;
        let pcr = self.p("pcr.bin");
        self.tool("tpm2_pcrread", &[spec, "-o", &pcr], None)?;
        if let Some(h) = pcr7 {
            let nums = crate::pcr::numbers(spec);
            let i = nums
                .iter()
                .position(|n| *n == 7)
                .ok_or_else(|| Error::Msg("the policy has no PCR 7".into()))?;
            let want = hex::decode(h).map_err(|_| Error::Msg("PCR 7 is hex".into()))?;
            let mut b = std::fs::read(&pcr)?;
            if want.len() != 32 || b.len() != 32 * nums.len() {
                return err("unexpected PCR file size");
            }
            b[i * 32..i * 32 + 32].copy_from_slice(&want);
            std::fs::write(&pcr, b)?;
        }
        let pol = self.p("policy.dat");
        self.tool(
            "tpm2_createpolicy",
            &["--policy-pcr", "-l", spec, "-f", &pcr, "-L", &pol],
            None,
        )?;
        let (pb, pv) = (
            dir.join("key.pub").to_string_lossy().into_owned(),
            dir.join("key.priv").to_string_lossy().into_owned(),
        );
        self.tool(
            "tpm2_create",
            &[
                "-C", &prim, "-i", "-", "-L", &pol, "-a", SEAL_ATTRS, "-u", &pb, "-r", &pv,
            ],
            Some(secret),
        )?;
        Ok(())
    }

    /// Unseal the blob in `dir` under the policy `spec`; fails when the current PCRs do not satisfy it.
    pub fn unseal(&self, spec: &str, dir: &Path) -> Result<Vec<u8>> {
        let prim = self.p("prim2.ctx");
        let key = self.p("key.ctx");
        self.tool(
            "tpm2_createprimary",
            &["-C", "o", "-g", "sha256", "-G", "ecc", "-c", &prim],
            None,
        )?;
        let (pb, pv) = (
            dir.join("key.pub").to_string_lossy().into_owned(),
            dir.join("key.priv").to_string_lossy().into_owned(),
        );
        self.tool(
            "tpm2_load",
            &["-C", &prim, "-u", &pb, "-r", &pv, "-c", &key],
            None,
        )?;
        let o = self.raw(
            "tpm2_unseal",
            &["-c", &key, "-p", &format!("pcr:{spec}")],
            None,
        )?;
        if !o.ok() {
            let why = explain(&o.stderr);
            return err(format!("the TPM refused to unseal the key: {why}"));
        }
        Ok(o.stdout)
    }

    /// Public point (65 bytes, `04||X||Y`) of the attestation key. The key is derived from the TPM's owner seed with a fixed template: same TPM, same key.
    pub fn ak_public(&self) -> Result<Vec<u8>> {
        let ctx = self.ak_ctx()?;
        let pem = self.p("ak.pem");
        self.tool(
            "tpm2_readpublic",
            &["-c", &ctx, "-f", "pem", "-o", &pem],
            None,
        )?;
        point_from_pem(&std::fs::read_to_string(pem)?)
    }

    fn ak_ctx(&self) -> Result<String> {
        let ctx = self.p("ak.ctx");
        if !Path::new(&ctx).exists() {
            self.tool(
                "tpm2_createprimary",
                &[
                    "-C",
                    "o",
                    "-G",
                    "ecc256:ecdsa-sha256:null",
                    "-g",
                    "sha256",
                    "-a",
                    AK_ATTRS,
                    "-c",
                    &ctx,
                ],
                None,
            )?;
        }
        Ok(ctx)
    }

    /// Quote the PCRs with the attestation key: (TPMS_ATTEST message, TPMT_SIGNATURE, PCR values read around the quote). The PCRs are read before and after and
    /// the quote is repeated when they moved in between, so the values always belong to the digest in the message.
    pub fn quote(&self, nonce: &[u8], nums: &[u8]) -> Result<RawQuote> {
        let ctx = self.ak_ctx()?;
        let spec = format!(
            "sha256:{}",
            nums.iter()
                .map(|x| x.to_string())
                .collect::<Vec<_>>()
                .join(",")
        );
        let (msg, sig, pcrf) = (self.p("q.msg"), self.p("q.sig"), self.p("q.pcrs"));
        for _ in 0..3 {
            let before = self.pcr_values(nums)?;
            let _ = std::fs::remove_file(&msg);
            self.tool(
                "tpm2_quote",
                &[
                    "-c",
                    &ctx,
                    "-l",
                    &spec,
                    "-q",
                    &hex::encode(nonce),
                    "-m",
                    &msg,
                    "-s",
                    &sig,
                    "-o",
                    &pcrf,
                    "-g",
                    "sha256",
                ],
                None,
            )?;
            let after = self.pcr_values(nums)?;
            if before == after {
                return Ok(RawQuote {
                    message: std::fs::read(&msg)?,
                    signature: std::fs::read(&sig)?,
                    pcrs: after,
                });
            }
        }
        err("the PCRs kept changing while quoting")
    }
}

#[derive(Debug, Clone)]
pub struct RawQuote {
    pub message: Vec<u8>,
    pub signature: Vec<u8>,
    pub pcrs: BTreeMap<u8, String>,
}

/// What a failed tpm2-tools run means, in plain words (the tools print several ERROR lines, the useful one first).
pub fn explain(stderr: &str) -> String {
    if stderr.contains("DA lockout") || stderr.contains("0x921") {
        return "the TPM is in dictionary-attack lockout mode (it counts failed attempts and unclean shutdowns such as power cuts); it recovers by itself after a while, until then use the recovery key".into();
    }
    if stderr.contains("policy check failed") {
        return "the PCR values are not the ones the key was sealed to".into();
    }
    let mut t: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|l| l.contains("ERROR") || l.contains("WARNING"))
        .collect();
    if t.is_empty() {
        t.push(stderr.lines().last().unwrap_or("no output").trim());
    }
    t.join(" / ")
}

pub fn parse_pcrread(text: &str) -> BTreeMap<u8, String> {
    let mut m = BTreeMap::new();
    for l in text.lines() {
        let l = l.trim();
        if let Some((n, v)) = l.split_once(':') {
            if let (Ok(n), Some(h)) = (n.trim().parse::<u8>(), v.trim().strip_prefix("0x")) {
                m.insert(n, h.to_ascii_lowercase());
            }
        }
    }
    m
}

/// SubjectPublicKeyInfo of a P-256 key in PEM: the point is the last 65 bytes of the DER.
pub fn point_from_pem(pem: &str) -> Result<Vec<u8>> {
    use base64::Engine;
    let b: String = pem.lines().filter(|l| !l.starts_with("-----")).collect();
    let der = base64::engine::general_purpose::STANDARD
        .decode(b.trim())
        .map_err(|e| Error::Msg(format!("attestation key PEM: {e}")))?;
    if der.len() < 65 || der[der.len() - 65] != 0x04 {
        return err("attestation key is not an uncompressed P-256 point");
    }
    Ok(der[der.len() - 65..].to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::Fake;

    #[test]
    fn explains_lockout_and_policy_failures_in_plain_words() {
        let da = "WARNING:esys:Esys_Load_Finish() Received TPM Error\nERROR: Esys_Load(0x921) - tpm:warn(2.0): authorizations for objects subject to DA protection are not allowed at this time because the TPM is in DA lockout mode\nERROR: Unable to run tpm2_load";
        assert!(
            explain(da).contains("dictionary-attack lockout")
                && explain(da).contains("recovery key")
        );
        assert!(
            explain("ERROR: Esys_Unseal(0x99D) - tpm:session(1):a policy check failed")
                .contains("not the ones the key was sealed to")
        );
        assert!(explain("ERROR: something else\nERROR: Unable to run x").contains("something else"));
        assert_eq!(explain(""), "no output");
    }

    #[test]
    fn parses_pcrread() {
        let t = "  sha256:\n    0 : 0xAABB\n    7 : 0x00ff\n";
        let m = parse_pcrread(t);
        assert_eq!(m[&0], "aabb");
        assert_eq!(m[&7], "00ff");
    }

    #[test]
    fn point_from_real_shaped_pem() {
        use base64::Engine;
        let mut der = vec![
            0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06,
            0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
        ];
        der.push(4);
        der.extend(std::iter::repeat_n(7u8, 64));
        let pem = format!(
            "-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----\n",
            base64::engine::general_purpose::STANDARD.encode(&der)
        );
        let p = point_from_pem(&pem).unwrap();
        assert_eq!(p.len(), 65);
        assert_eq!(p[0], 4);
        assert!(
            point_from_pem("-----BEGIN PUBLIC KEY-----\nAAAA\n-----END PUBLIC KEY-----").is_err()
        );
    }

    #[test]
    fn seal_sends_the_secret_on_stdin_and_never_on_a_command_line() {
        let f = Fake::new();
        f.on("tpm2_createprimary", 0, "")
            .on("tpm2_pcrread", 0, "")
            .on("tpm2_createpolicy", 0, "")
            .on("tpm2_create ", 0, "")
            .on("tpm2_flushcontext", 0, "");
        let t = Tpm::new(&f).unwrap();
        let d = tempfile::tempdir().unwrap();
        t.seal(b"SECRETKEY", "sha256:7", d.path()).unwrap();
        assert_eq!(f.stdin_of("tpm2_create ").unwrap(), b"SECRETKEY");
        assert!(!f
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|(c, _)| c.contains("SECRETKEY")));
        assert!(f.called("tpm2_createpolicy --policy-pcr -l sha256:7"));
    }

    #[test]
    fn unseal_failure_is_plain_words() {
        let f = Fake::new();
        f.on("tpm2_createprimary", 0, "")
            .on("tpm2_load", 0, "")
            .on("tpm2_flushcontext", 0, "")
            .on("tpm2_unseal", 1, "");
        let t = Tpm::new(&f).unwrap();
        let d = tempfile::tempdir().unwrap();
        let e = t.unseal("sha256:7", d.path()).unwrap_err().to_string();
        assert!(e.contains("refused to unseal"), "{e}");
    }

    #[test]
    fn unseal_names_a_policy_failure() {
        struct R;
        impl Runner for R {
            fn run(
                &self,
                p: &str,
                _a: &[String],
                _s: Option<&[u8]>,
                _e: &[(String, String)],
            ) -> Result<Out> {
                Ok(if p == "tpm2_unseal" {
                    Out {
                        code: 1,
                        stdout: vec![],
                        stderr: "ERROR: Esys_Unseal(0x99D) - tpm:session(1):a policy check failed"
                            .into(),
                    }
                } else {
                    Out::default()
                })
            }
        }
        let t = Tpm::new(&R).unwrap();
        let d = tempfile::tempdir().unwrap();
        assert!(t
            .unseal("sha256:7", d.path())
            .unwrap_err()
            .to_string()
            .contains("not the ones the key was sealed to"));
    }
}
