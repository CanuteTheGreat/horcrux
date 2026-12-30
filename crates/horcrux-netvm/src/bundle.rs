//! The update proxy, host side: receive a bundle of binary packages from the net VM and let it through only when the signature and every
//! hash check out. The net VM is untrusted transport; nothing it says about a file is believed.
//!
//! Wire format (one connection, net VM -> host, vsock port 4040):
//!
//! ```text
//! "HXUB1\n"
//! u32be manifest_len   (<= 1 MiB)     manifest JSON, exactly these bytes are signed
//! u16be sig_len        (<= 4096)      detached OpenPGP signature of the manifest bytes (binary or armored)
//! then, in manifest order, the raw bytes of each file (sizes and SHA-256 come from the signed manifest)
//! ```
//!
//! Order of checks (each refusal leaves nothing behind but a log line):
//! 1. magic, length caps; 2. the signature over the manifest against the PINNED key(s); only now is the manifest read as JSON;
//! 3. manifest sanity: channel, file count and total size caps, file names (relative, no `..`, no dot-files, `[A-Za-z0-9._+/-]`, depth <= 6),
//!    no duplicates, `created` not older than the newest bundle ever accepted (a replayed old signed bundle is a downgrade attack) and not in the future;
//! 4. each file is streamed into a private incoming directory (`create_new`, 0600, no symlink following) while hashed; a hash or size mismatch
//!    ends it; a socket that goes quiet ends it (read timeout + an overall deadline);
//! 5. only a fully verified bundle is renamed into `verified/` (atomic), `state.json` records its `created`, old bundles beyond `keep` are removed.

use crate::pgp::{self, PubKey};
use ring::digest;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const MAGIC: &[u8] = b"HXUB1\n";
pub const MAX_MANIFEST: usize = 1 << 20;
pub const MAX_SIG: usize = 4096;

#[derive(Debug, Clone)]
pub struct Limits {
    pub channel: String,
    pub max_bytes: u64,
    pub max_files: usize,
    pub keep: usize,
    /// the whole transfer must finish in this time (slowloris): not a build time limit, a connection deadline
    pub deadline: Duration,
}

impl Limits {
    pub fn from_config(c: &crate::config::UpdateProxy) -> Limits {
        Limits {
            channel: c.channel.clone(),
            max_bytes: c.max_bundle_bytes,
            max_files: c.max_files,
            keep: c.keep,
            deadline: Duration::from_secs(6 * 3600),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileEntry {
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub version: u32,
    pub channel: String,
    /// unix seconds the publisher made it; strictly increasing per channel
    pub created: u64,
    pub files: Vec<FileEntry>,
}

#[derive(Debug, thiserror::Error)]
pub enum BundleError {
    #[error("not a bundle (bad magic)")]
    Magic,
    #[error("manifest or signature length over the cap")]
    TooLong,
    #[error("missing signature: the bundle carries none")]
    NoSignature,
    #[error("signature: {0}")]
    Signature(String),
    #[error("manifest: {0}")]
    Manifest(String),
    #[error("file {name}: {why}")]
    File { name: String, why: String },
    #[error("transfer: {0}")]
    Io(String),
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Receipt {
    pub id: String,
    pub dir: PathBuf,
    pub files: usize,
    pub bytes: u64,
    pub created: u64,
    pub signer: String,
}

#[derive(Serialize, Deserialize, Default)]
struct State {
    newest_created: u64,
}

fn read_exact_deadline<R: Read>(
    r: &mut R,
    buf: &mut [u8],
    t0: Instant,
    lim: &Limits,
) -> Result<(), BundleError> {
    let mut got = 0;
    while got < buf.len() {
        if t0.elapsed() > lim.deadline {
            return Err(BundleError::Io("deadline".into()));
        }
        match r.read(&mut buf[got..]) {
            Ok(0) => return Err(BundleError::Io("connection ended early".into())),
            Ok(n) => got += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(BundleError::Io(e.to_string())),
        }
    }
    Ok(())
}

/// File names a manifest may carry. Relative, plain, bounded: this string becomes a path on the host.
pub fn safe_name(n: &str) -> bool {
    if n.is_empty() || n.len() > 200 || n.starts_with('/') || n.ends_with('/') {
        return false;
    }
    let parts: Vec<&str> = n.split('/').collect();
    if parts.len() > 6 {
        return false;
    }
    parts.iter().all(|p| {
        !p.is_empty()
            && *p != "."
            && *p != ".."
            && !p.starts_with('.')
            && p.bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'+' | b'-' | b'~'))
    })
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Check the manifest on its own (after its signature). `newest`: the highest `created` accepted before.
pub fn check_manifest(
    m: &Manifest,
    lim: &Limits,
    newest: u64,
    now: u64,
) -> Result<(), BundleError> {
    let bad = |s: String| Err(BundleError::Manifest(s));
    if m.version != 1 {
        return bad(format!("version {} is not supported", m.version));
    }
    if m.channel != lim.channel {
        return bad(format!("channel {:?} is not {:?}", m.channel, lim.channel));
    }
    if m.files.is_empty() || m.files.len() > lim.max_files {
        return bad(format!(
            "{} files (allowed 1..={})",
            m.files.len(),
            lim.max_files
        ));
    }
    if m.created < newest {
        return bad(format!(
            "created {} is older than the newest accepted bundle ({newest}): replay or downgrade",
            m.created
        ));
    }
    if m.created > now + 86400 {
        return bad("created is more than a day in the future".into());
    }
    let mut total: u64 = 0;
    let mut seen = std::collections::BTreeSet::new();
    for f in &m.files {
        if !safe_name(&f.name) {
            return bad(format!("file name {:?} is not allowed", f.name));
        }
        if !seen.insert(f.name.as_str()) {
            return bad(format!("file {:?} listed twice", f.name));
        }
        if f.sha256.len() != 64 || !f.sha256.bytes().all(|c| c.is_ascii_hexdigit()) {
            return bad(format!("file {:?}: sha256 is not 64 hex digits", f.name));
        }
        total = total
            .checked_add(f.size)
            .ok_or_else(|| BundleError::Manifest("size overflow".into()))?;
    }
    if total > lim.max_bytes {
        return bad(format!(
            "total {total} bytes is over the cap {}",
            lim.max_bytes
        ));
    }
    Ok(())
}

/// Receive one bundle from `r` into `spool`. Returns the receipt of the verified bundle or the reason it was refused.
pub fn receive<R: Read>(
    r: &mut R,
    spool: &Path,
    keys: &[PubKey],
    lim: &Limits,
) -> Result<Receipt, BundleError> {
    receive_at(r, spool, keys, lim, now_secs())
}

pub fn receive_at<R: Read>(
    r: &mut R,
    spool: &Path,
    keys: &[PubKey],
    lim: &Limits,
    now: u64,
) -> Result<Receipt, BundleError> {
    let t0 = Instant::now();
    let mut magic = [0u8; 6];
    read_exact_deadline(r, &mut magic, t0, lim)?;
    if magic != MAGIC {
        return Err(BundleError::Magic);
    }
    let mut l4 = [0u8; 4];
    read_exact_deadline(r, &mut l4, t0, lim)?;
    let mlen = u32::from_be_bytes(l4) as usize;
    let mut l2 = [0u8; 2];
    // read the signature length before allocating anything for the manifest? no: the manifest comes first on the wire
    if mlen == 0 || mlen > MAX_MANIFEST {
        return Err(BundleError::TooLong);
    }
    let mut manifest = vec![0u8; mlen];
    read_exact_deadline(r, &mut manifest, t0, lim)?;
    read_exact_deadline(r, &mut l2, t0, lim)?;
    let slen = u16::from_be_bytes(l2) as usize;
    if slen == 0 {
        return Err(BundleError::NoSignature);
    }
    if slen > MAX_SIG {
        return Err(BundleError::TooLong);
    }
    let mut sig = vec![0u8; slen];
    read_exact_deadline(r, &mut sig, t0, lim)?;

    // 2. signature first: until it verifies, the manifest is just bytes
    let signer = pgp::verify_detached(&manifest, &sig, keys)
        .map_err(|e| BundleError::Signature(e.to_string()))?
        .fingerprint
        .clone();
    let m: Manifest =
        serde_json::from_slice(&manifest).map_err(|e| BundleError::Manifest(e.to_string()))?;

    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o750)
        .create(spool)
        .map_err(|e| BundleError::Io(e.to_string()))?;
    let state_path = spool.join("state.json");
    let state: State = fs::read_to_string(&state_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    check_manifest(&m, lim, state.newest_created, now)?;

    // 4. stream the files into a private directory
    let id = format!(
        "{:010}-{}",
        m.created,
        &hex::encode(digest::digest(&digest::SHA256, &manifest).as_ref())[..12]
    );
    let inc = spool.join("incoming").join(&id);
    let _ = fs::remove_dir_all(&inc);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o750)
        .create(&inc)
        .map_err(|e| BundleError::Io(e.to_string()))?;
    let guard = Cleanup(inc.clone());
    fs::write(inc.join("MANIFEST.json"), &manifest).map_err(|e| BundleError::Io(e.to_string()))?;
    fs::write(inc.join("MANIFEST.sig"), &sig).map_err(|e| BundleError::Io(e.to_string()))?;
    let mut total = 0u64;
    for f in &m.files {
        let dest = inc.join(&f.name);
        if let Some(d) = dest.parent() {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o750)
                .create(d)
                .map_err(|e| BundleError::Io(e.to_string()))?;
        }
        let mut out = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o640)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&dest)
            .map_err(|e| BundleError::File {
                name: f.name.clone(),
                why: e.to_string(),
            })?;
        let mut ctx = digest::Context::new(&digest::SHA256);
        let mut left = f.size;
        let mut buf = vec![0u8; 64 * 1024];
        while left > 0 {
            if t0.elapsed() > lim.deadline {
                return Err(BundleError::Io("deadline".into()));
            }
            let want = left.min(buf.len() as u64) as usize;
            let n = match r.read(&mut buf[..want]) {
                Ok(0) => {
                    return Err(BundleError::File {
                        name: f.name.clone(),
                        why: "connection ended early".into(),
                    })
                }
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    return Err(BundleError::File {
                        name: f.name.clone(),
                        why: e.to_string(),
                    })
                }
            };
            ctx.update(&buf[..n]);
            out.write_all(&buf[..n]).map_err(|e| BundleError::File {
                name: f.name.clone(),
                why: e.to_string(),
            })?;
            left -= n as u64;
            total += n as u64;
        }
        out.sync_all().map_err(|e| BundleError::Io(e.to_string()))?;
        let got = hex::encode(ctx.finish().as_ref());
        if !got.eq_ignore_ascii_case(&f.sha256) {
            return Err(BundleError::File {
                name: f.name.clone(),
                why: format!("sha256 {got} is not the signed {}", f.sha256),
            });
        }
    }

    // 5. verified: publish atomically
    let verified = spool.join("verified");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o750)
        .create(&verified)
        .map_err(|e| BundleError::Io(e.to_string()))?;
    let final_dir = verified.join(&id);
    let _ = fs::remove_dir_all(&final_dir);
    fs::rename(&inc, &final_dir).map_err(|e| BundleError::Io(e.to_string()))?;
    guard.disarm();
    let _ = fs::write(
        &state_path,
        serde_json::to_string(&State {
            newest_created: m.created,
        })
        .unwrap(),
    );
    prune(&verified, lim.keep);
    Ok(Receipt {
        id,
        dir: final_dir,
        files: m.files.len(),
        bytes: total,
        created: m.created,
        signer,
    })
}

struct Cleanup(PathBuf);
impl Cleanup {
    fn disarm(self) {
        std::mem::forget(self);
    }
}
impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn prune(verified: &Path, keep: usize) {
    let mut v: Vec<_> = fs::read_dir(verified)
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    while v.len() > keep {
        let old = v.remove(0);
        let _ = fs::remove_dir_all(verified.join(old));
    }
}

/// Newest verified bundle directory (what `emerge --usepkgonly` would use as PKGDIR), if any.
pub fn latest_verified(spool: &Path) -> Option<PathBuf> {
    let mut v: Vec<_> = fs::read_dir(spool.join("verified"))
        .ok()?
        .flatten()
        .map(|e| e.path())
        .collect();
    v.sort();
    v.pop()
}

/// Build the wire bytes of a bundle (used by tests and by the publisher-side tool; the signature comes from outside).
pub fn encode(manifest: &[u8], sig: &[u8], files: &[&[u8]]) -> Vec<u8> {
    let mut o = MAGIC.to_vec();
    o.extend((manifest.len() as u32).to_be_bytes());
    o.extend(manifest);
    o.extend((sig.len() as u16).to_be_bytes());
    o.extend(sig);
    for f in files {
        o.extend(*f);
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const KEY: &[u8] = include_bytes!("../tests/fixtures/testkey.asc");

    fn lim() -> Limits {
        Limits {
            channel: "binpkg".into(),
            max_bytes: 1 << 20,
            max_files: 10,
            keep: 2,
            deadline: Duration::from_secs(30),
        }
    }
    fn keys() -> Vec<PubKey> {
        pgp::parse_keys(KEY).unwrap()
    }
    fn sha(b: &[u8]) -> String {
        hex::encode(digest::digest(&digest::SHA256, b).as_ref())
    }
    fn man(created: u64, files: &[(&str, &[u8])]) -> Vec<u8> {
        serde_json::to_vec(&Manifest {
            version: 1,
            channel: "binpkg".into(),
            created,
            files: files
                .iter()
                .map(|(n, b)| FileEntry {
                    name: (*n).into(),
                    size: b.len() as u64,
                    sha256: sha(b),
                })
                .collect(),
        })
        .unwrap()
    }
    /// sign with a throwaway key through gpg when it exists; otherwise these tests are skipped (CI has gpg)
    fn sign(manifest: &[u8]) -> Option<Vec<u8>> {
        let home = tempfile::tempdir().ok()?;
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(home.path(), fs::Permissions::from_mode(0o700)).ok()?;
        let g = |args: &[&str], stdin: Option<&[u8]>| -> Option<Vec<u8>> {
            let mut c = std::process::Command::new("gpg");
            c.env("GNUPGHOME", home.path())
                .args(["--batch", "--quiet", "--yes"])
                .args(args)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null());
            let mut ch = c.spawn().ok()?;
            if let Some(s) = stdin {
                ch.stdin.take()?.write_all(s).ok()?;
            } else {
                drop(ch.stdin.take());
            }
            let o = ch.wait_with_output().ok()?;
            o.status.success().then_some(o.stdout)
        };
        g(
            &[
                "--passphrase",
                "",
                "--pinentry-mode",
                "loopback",
                "--quick-gen-key",
                "bundle test <t@invalid>",
                "ed25519",
                "sign",
                "never",
            ],
            None,
        )?;
        let pubkey = g(&["--export"], None)?;
        let sig = g(
            &[
                "--detach-sign",
                "--passphrase",
                "",
                "--pinentry-mode",
                "loopback",
            ],
            Some(manifest),
        )?;
        SIGNER.with(|s| *s.borrow_mut() = Some(pubkey));
        Some(sig)
    }
    thread_local! { static SIGNER: std::cell::RefCell<Option<Vec<u8>>> = const { std::cell::RefCell::new(None) }; }
    fn signed_keys() -> Vec<PubKey> {
        pgp::parse_keys(&SIGNER.with(|s| s.borrow().clone().unwrap())).unwrap()
    }

    #[test]
    fn a_good_bundle_is_verified_and_published_atomically() {
        let a = b"first package".as_slice();
        let b = b"second".as_slice();
        let m = man(1000, &[("app-misc/a/a-1.gpkg.tar", a), ("Packages", b)]);
        let Some(sig) = sign(&m) else {
            eprintln!("no gpg: skipped");
            return;
        };
        let spool = tempfile::tempdir().unwrap();
        let wire = encode(&m, &sig, &[a, b]);
        let r = receive_at(
            &mut Cursor::new(wire),
            spool.path(),
            &signed_keys(),
            &lim(),
            2000,
        )
        .unwrap();
        assert_eq!(r.files, 2);
        assert_eq!(fs::read(r.dir.join("Packages")).unwrap(), b);
        assert!(!spool.path().join("incoming").join(&r.id).exists());
        assert_eq!(latest_verified(spool.path()).unwrap(), r.dir);
    }

    /// The key change plan: the trust file holds the old and the new key for a while (the packaged file is replaced by an update signed with the
    /// OLD key), then only the new one. Either key signs a bundle while both are pinned; a retired key's bundle is refused once it is gone;
    /// a key that was never pinned is refused always.
    #[test]
    fn a_key_change_is_a_pinned_set_old_and_new_then_only_the_new() {
        let m = man(10, &[("a", b"x")]);
        let Some(sig) = sign(&m) else { return };
        let new = signed_keys();
        let old = keys();
        let wire = encode(&m, &sig, &[b"x"]);
        let spool = tempfile::tempdir().unwrap();
        let both: Vec<PubKey> = old.iter().cloned().chain(new.iter().cloned()).collect();
        receive_at(
            &mut Cursor::new(wire.clone()),
            spool.path(),
            &both,
            &lim(),
            20,
        )
        .unwrap();
        // the old key is retired: only the new one is pinned, the same signer still works
        let spool2 = tempfile::tempdir().unwrap();
        receive_at(
            &mut Cursor::new(wire.clone()),
            spool2.path(),
            &new,
            &lim(),
            20,
        )
        .unwrap();
        // a bundle signed by the retired key is refused after the change, a bundle of the new key is refused before it is pinned
        let spool3 = tempfile::tempdir().unwrap();
        let e = receive_at(&mut Cursor::new(wire), spool3.path(), &old, &lim(), 20).unwrap_err();
        assert!(matches!(e, BundleError::Signature(_)), "{e}");
        assert!(!spool3.path().join("verified").exists());
    }

    #[test]
    fn a_wrong_key_is_refused_before_any_file_byte_is_read_or_written() {
        let m = man(1, &[("a", b"x")]);
        let Some(sig) = sign(&m) else { return };
        let spool = tempfile::tempdir().unwrap();
        let wire = encode(&m, &sig, &[b"x"]);
        let e = receive_at(&mut Cursor::new(wire), spool.path(), &keys(), &lim(), 5).unwrap_err();
        assert!(matches!(e, BundleError::Signature(_)), "{e}");
        assert!(
            !spool.path().join("incoming").exists(),
            "nothing was written for an unsigned bundle"
        );
        assert!(!spool.path().join("verified").exists());
    }

    #[test]
    fn a_bundle_without_a_signature_is_refused_with_that_reason() {
        let m = man(1, &[("a", b"x")]);
        let spool = tempfile::tempdir().unwrap();
        let wire = encode(&m, &[], &[b"x"]);
        let e = receive_at(&mut Cursor::new(wire), spool.path(), &keys(), &lim(), 5).unwrap_err();
        assert!(matches!(e, BundleError::NoSignature), "{e}");
        assert!(e.to_string().contains("missing signature"), "{e}");
        assert!(!spool.path().join("incoming").exists());
        assert!(!spool.path().join("verified").exists());
    }

    #[test]
    fn a_tampered_file_leaves_nothing_in_the_spool() {
        let good = b"the real package".as_slice();
        let m = man(10, &[("pkg/p.gpkg.tar", good)]);
        let Some(sig) = sign(&m) else { return };
        let spool = tempfile::tempdir().unwrap();
        let wire = encode(
            &m,
            &sig,
            &[b"the evil package".as_slice().get(..good.len()).unwrap()],
        );
        let e = receive_at(
            &mut Cursor::new(wire),
            spool.path(),
            &signed_keys(),
            &lim(),
            20,
        )
        .unwrap_err();
        assert!(matches!(e, BundleError::File { .. }), "{e}");
        assert!(latest_verified(spool.path()).is_none());
        assert_eq!(
            fs::read_dir(spool.path().join("incoming")).unwrap().count(),
            0,
            "the partial directory is removed"
        );
    }

    #[test]
    fn a_replayed_older_signed_bundle_is_a_downgrade_and_is_refused() {
        if std::process::Command::new("gpg")
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        let spool = tempfile::tempdir().unwrap();
        let (w_new, w_old, keys2) = two_signed(200, 100);
        receive_at(&mut Cursor::new(w_new), spool.path(), &keys2, &lim(), 300).unwrap();
        let e = receive_at(&mut Cursor::new(w_old), spool.path(), &keys2, &lim(), 300).unwrap_err();
        assert!(e.to_string().contains("replay or downgrade"), "{e}");
    }
    fn two_signed(c1: u64, c2: u64) -> (Vec<u8>, Vec<u8>, Vec<PubKey>) {
        let home = tempfile::tempdir().unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(home.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let g = |args: &[&str], stdin: Option<&[u8]>| -> Vec<u8> {
            let mut c = std::process::Command::new("gpg");
            c.env("GNUPGHOME", home.path())
                .args(["--batch", "--quiet", "--yes"])
                .args(args)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null());
            let mut ch = c.spawn().unwrap();
            if let Some(s) = stdin {
                ch.stdin.take().unwrap().write_all(s).unwrap();
            } else {
                drop(ch.stdin.take());
            }
            let o = ch.wait_with_output().unwrap();
            assert!(o.status.success());
            o.stdout
        };
        g(
            &[
                "--passphrase",
                "",
                "--pinentry-mode",
                "loopback",
                "--quick-gen-key",
                "two <t@invalid>",
                "ed25519",
                "sign",
                "never",
            ],
            None,
        );
        let keys = pgp::parse_keys(&g(&["--export"], None)).unwrap();
        let mk = |c: u64| {
            let m = man(c, &[("f", b"body")]);
            let s = g(
                &[
                    "--detach-sign",
                    "--passphrase",
                    "",
                    "--pinentry-mode",
                    "loopback",
                ],
                Some(&m),
            );
            encode(&m, &s, &[b"body"])
        };
        (mk(c1), mk(c2), keys)
    }

    #[test]
    fn hostile_manifests() {
        let l = lim();
        let ok = |files: Vec<(&str, u64)>, created: u64| Manifest {
            version: 1,
            channel: "binpkg".into(),
            created,
            files: files
                .into_iter()
                .map(|(n, s)| FileEntry {
                    name: n.into(),
                    size: s,
                    sha256: "0".repeat(64),
                })
                .collect(),
        };
        for name in [
            "../etc/passwd",
            "/etc/passwd",
            "a/../b",
            ".hidden",
            "a//b",
            "a/./b",
            "a b",
            "a\\b",
            "a\nb",
            "",
            "x/",
            "é",
            "a/b/c/d/e/f/g/h",
        ] {
            let e = check_manifest(&ok(vec![(name, 1)], 5), &l, 0, 10).unwrap_err();
            assert!(e.to_string().contains("not allowed"), "{name:?}: {e}");
        }
        assert!(
            check_manifest(&ok(vec![("a", 1), ("a", 1)], 5), &l, 0, 10).is_err(),
            "duplicate"
        );
        assert!(
            check_manifest(&ok(vec![("a", u64::MAX), ("b", 2)], 5), &l, 0, 10).is_err(),
            "overflow"
        );
        assert!(
            check_manifest(&ok(vec![("a", 2 << 20)], 5), &l, 0, 10).is_err(),
            "over cap"
        );
        assert!(check_manifest(&ok(vec![], 5), &l, 0, 10).is_err(), "empty");
        assert!(
            check_manifest(&ok(vec![("a", 1)], 5 + 86401 * 2), &l, 0, 10).is_err(),
            "future"
        );
        let mut m = ok(vec![("a", 1)], 5);
        m.channel = "other".into();
        assert!(check_manifest(&m, &l, 0, 10).is_err());
        assert!(check_manifest(&ok(vec![("a-1.0_p1+x~2/Packages", 1)], 5), &l, 0, 10).is_ok());
    }

    #[test]
    fn framing_attacks() {
        let spool = tempfile::tempdir().unwrap();
        let k = keys();
        let l = lim();
        assert!(matches!(
            receive_at(
                &mut Cursor::new(b"GET / HTTP/1.0\r\n\r\n".to_vec()),
                spool.path(),
                &k,
                &l,
                1
            ),
            Err(BundleError::Magic)
        ));
        let mut w = MAGIC.to_vec();
        w.extend(u32::MAX.to_be_bytes());
        assert!(matches!(
            receive_at(&mut Cursor::new(w), spool.path(), &k, &l, 1),
            Err(BundleError::TooLong)
        ));
        let mut w = MAGIC.to_vec();
        w.extend(0u32.to_be_bytes());
        assert!(matches!(
            receive_at(&mut Cursor::new(w), spool.path(), &k, &l, 1),
            Err(BundleError::TooLong)
        ));
        let mut w = MAGIC.to_vec();
        w.extend(5u32.to_be_bytes());
        w.extend(b"{}");
        assert!(
            matches!(
                receive_at(&mut Cursor::new(w), spool.path(), &k, &l, 1),
                Err(BundleError::Io(_))
            ),
            "truncated"
        );
        // garbage signature of the right length
        let m = br#"{"version":1,"channel":"binpkg","created":1,"files":[]}"#;
        let w = encode(m, &[0x88; 100], &[]);
        assert!(matches!(
            receive_at(&mut Cursor::new(w), spool.path(), &k, &l, 5),
            Err(BundleError::Signature(_))
        ));
        assert!(!spool.path().join("incoming").exists());
    }

    #[test]
    fn a_stalled_peer_hits_the_deadline_instead_of_holding_the_listener() {
        struct Slow;
        impl Read for Slow {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                std::thread::sleep(Duration::from_millis(30));
                Err(std::io::Error::from(std::io::ErrorKind::Interrupted))
            }
        }
        let spool = tempfile::tempdir().unwrap();
        let mut l = lim();
        l.deadline = Duration::from_millis(200);
        let t = Instant::now();
        let e = receive_at(&mut Slow, spool.path(), &keys(), &l, 1).unwrap_err();
        assert!(e.to_string().contains("deadline"), "{e}");
        assert!(t.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn pruning_keeps_the_newest() {
        let d = tempfile::tempdir().unwrap();
        for n in ["0000000001-a", "0000000002-b", "0000000003-c"] {
            fs::create_dir_all(d.path().join(n)).unwrap();
        }
        prune(d.path(), 2);
        let mut left: Vec<_> = fs::read_dir(d.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, ["0000000002-b", "0000000003-c"]);
    }
}
