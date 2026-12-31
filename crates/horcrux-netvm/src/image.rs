//! An Occlumency VM image as a package: what the host accepts as "the image the net VM / USB VM / audio VM boots". One implementation for the
//! three (`ImageKind`): the kinds differ only in the manifest kind string, the label in messages and whether the image must carry its own kernel.
//!
//! The image reaches a host as a normal Gentoo package (`sys-apps/horcrux-netvm-image`, `horcrux-usbvm-image`, `horcrux-audiovm-image`, from the
//! binhost, plain `emerge`). The package installs a
//! directory (default `/usr/share/horcrux/netvm`, `.../usbvm`, `.../audiovm`) with the image files and two more files made where the image was built, by the release
//! key's process (`build/live-iso/common/sign-artifacts.sh`): `manifest.json` and a detached OpenPGP signature `manifest.json.asc`.
//! A package manager has no reason to be trusted with what a VM that sees all network traffic boots, so the HOST checks it again, here,
//! with the key pinned on the host (the same `trust_key` file as the update proxy; it may hold several keys for a key change):
//!
//! 1. the signature file exists (`missing signature`), and verifies over the exact manifest bytes with a pinned key (`signature`) — only then
//!    is the manifest read as JSON;
//! 2. the manifest is of this kind (`netvm-image`, `usbvm-image` or `audiovm-image`: a signed USB VM image is never run as the audio VM), its file names are plain, and `created` is not older than the newest image this host
//!    ever accepted (`older`: a replayed old signed image is a downgrade) nor an image the operator rolled back from;
//! 3. every listed file exists, has the signed size and SHA-256 (`changed`), and nothing else is taken from the directory.
//!
//! Only a verified image is copied (and hashed again, after the copy) into the host's own image store, `<root>/<created>/`, which only
//! root can write. The store keeps the active and the previous image: the way back is `rollback`, an operator's act, never an update's.
//! The supervisor verifies the active image again at every start, so a file changed after adoption is refused too.

use crate::bundle::{safe_name, FileEntry};
use crate::pgp::{self, PubKey};
use ring::digest;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

pub const MANIFEST: &str = "manifest.json";
pub const SIGNATURE: &str = "manifest.json.asc";
pub const KIND: &str = "netvm-image";
/// the file the VM boots from; every image must carry it
pub const INITRD: &str = "initrd.img";
/// the image's own kernel (listed in the signed manifest like every other file)
pub const KERNEL: &str = "vmlinuz";

/// What distinguishes the images of the three VMs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageKind {
    /// the `kind` of the signed manifest
    pub kind: &'static str,
    /// how messages call the VM
    pub label: &'static str,
    /// the image must carry its own kernel (the USB VM and audio VM have no other; the net VM's first images had none)
    pub needs_kernel: bool,
}
pub const NETVM: ImageKind = ImageKind {
    kind: KIND,
    label: "net VM",
    needs_kernel: false,
};
pub const USBVM: ImageKind = ImageKind {
    kind: "usbvm-image",
    label: "USB VM",
    needs_kernel: true,
};
pub const AUDIOVM: ImageKind = ImageKind {
    kind: "audiovm-image",
    label: "audio VM",
    needs_kernel: true,
};
const MAX_MANIFEST: u64 = 1 << 20;
const MAX_FILE: u64 = 1 << 30;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ImageManifest {
    pub version: u32,
    pub kind: String,
    /// unix seconds the publisher built it; strictly increasing per image line
    pub created: u64,
    /// the Patronus (and other) packages the image was assembled from, `category/name-version`: informational, signed with the rest
    #[serde(default)]
    pub packages: Vec<String>,
    pub files: Vec<FileEntry>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ImageError {
    #[error("no manifest ({0})")]
    NoManifest(String),
    #[error("missing signature: {0} does not exist")]
    MissingSignature(String),
    #[error("signature: {0}")]
    Signature(String),
    #[error("manifest: {0}")]
    Manifest(String),
    #[error("older: created {created} is older than the newest accepted image ({newest}): replay or downgrade")]
    Older { created: u64, newest: u64 },
    #[error("rolled back: the image created {0} was rolled back by the operator; it waits for a newer one")]
    RolledBack(u64),
    #[error("file {name} is missing from the image")]
    Missing { name: String },
    #[error("changed: file {name}: {why}")]
    Changed { name: String, why: String },
    #[error("store: {0}")]
    Store(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verified {
    pub created: u64,
    pub packages: Vec<String>,
    pub files: Vec<FileEntry>,
    pub fingerprint: String,
}

fn sha256_file(p: &Path) -> Result<(String, u64), String> {
    let mut f = fs::File::open(p).map_err(|e| e.to_string())?;
    let mut ctx = digest::Context::new(&digest::SHA256);
    let mut buf = vec![0u8; 1 << 16];
    let mut n = 0u64;
    loop {
        let r = f.read(&mut buf).map_err(|e| e.to_string())?;
        if r == 0 {
            break;
        }
        ctx.update(&buf[..r]);
        n += r as u64;
        if n > MAX_FILE {
            return Err("over the size cap".into());
        }
    }
    Ok((hex::encode(ctx.finish().as_ref()), n))
}

/// Read a regular file (no symlink followed) up to `cap` bytes.
fn read_regular(p: &Path, cap: u64) -> std::io::Result<Vec<u8>> {
    let f = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(p)?;
    if !f.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    let mut v = Vec::new();
    f.take(cap + 1).read_to_end(&mut v)?;
    if v.len() as u64 > cap {
        return Err(std::io::Error::other("over the size cap"));
    }
    Ok(v)
}

/// Verify a net VM image in `dir` (see `verify_dir_as`).
pub fn verify_dir(
    dir: &Path,
    keys: &[PubKey],
    newest: u64,
    rolled_back: Option<u64>,
    now: u64,
) -> Result<Verified, ImageError> {
    verify_dir_as(&NETVM, dir, keys, newest, rolled_back, now)
}

/// Verify the image of `ik` in `dir`. `newest`: the highest `created` this host ever accepted; `rolled_back`: an image the operator refused.
pub fn verify_dir_as(
    ik: &ImageKind,
    dir: &Path,
    keys: &[PubKey],
    newest: u64,
    rolled_back: Option<u64>,
    now: u64,
) -> Result<Verified, ImageError> {
    let man_bytes = read_regular(&dir.join(MANIFEST), MAX_MANIFEST)
        .map_err(|e| ImageError::NoManifest(format!("{}: {e}", dir.join(MANIFEST).display())))?;
    let sig = match read_regular(&dir.join(SIGNATURE), 4096) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(ImageError::MissingSignature(SIGNATURE.into()))
        }
        Err(e) => {
            return Err(ImageError::Signature(format!(
                "cannot read {SIGNATURE}: {e}"
            )))
        }
    };
    let key = pgp::verify_detached(&man_bytes, &sig, keys)
        .map_err(|e| ImageError::Signature(e.to_string()))?;
    // only now is the manifest data
    let m: ImageManifest = serde_json::from_slice(&man_bytes)
        .map_err(|e| ImageError::Manifest(format!("not valid: {e}")))?;
    let bad = |s: String| Err(ImageError::Manifest(s));
    if m.version != 1 || m.kind != ik.kind {
        return bad(format!(
            "version {} kind {:?} is not the {} image",
            m.version, m.kind, ik.label
        ));
    }
    if m.created > now + 86400 {
        return bad("created is more than a day in the future".into());
    }
    if m.created < newest {
        return Err(ImageError::Older {
            created: m.created,
            newest,
        });
    }
    if rolled_back == Some(m.created) {
        return Err(ImageError::RolledBack(m.created));
    }
    if m.files.is_empty() || m.files.len() > 64 {
        return bad(format!("{} files (allowed 1..=64)", m.files.len()));
    }
    if !m.files.iter().any(|f| f.name == INITRD) {
        return bad(format!("{INITRD} is not in the manifest"));
    }
    if ik.needs_kernel && !m.files.iter().any(|f| f.name == KERNEL) {
        return bad(format!(
            "{KERNEL} is not in the manifest (the {} image carries its own kernel)",
            ik.label
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    for f in &m.files {
        if !safe_name(&f.name) || f.name == MANIFEST || f.name == SIGNATURE {
            return bad(format!("file name {:?} is not allowed", f.name));
        }
        if !seen.insert(f.name.as_str()) {
            return bad(format!("file {:?} listed twice", f.name));
        }
        if f.sha256.len() != 64 || !f.sha256.bytes().all(|c| c.is_ascii_hexdigit()) {
            return bad(format!("file {:?}: sha256 is not 64 hex digits", f.name));
        }
    }
    for f in &m.files {
        let p = dir.join(&f.name);
        match fs::symlink_metadata(&p) {
            Err(_) => {
                return Err(ImageError::Missing {
                    name: f.name.clone(),
                })
            }
            Ok(md) if !md.is_file() => {
                return Err(ImageError::Changed {
                    name: f.name.clone(),
                    why: "is not a regular file".into(),
                })
            }
            Ok(_) => {}
        }
        let (h, n) = sha256_file(&p).map_err(|e| ImageError::Changed {
            name: f.name.clone(),
            why: e,
        })?;
        if n != f.size || !h.eq_ignore_ascii_case(&f.sha256) {
            return Err(ImageError::Changed {
                name: f.name.clone(),
                why: format!(
                    "sha256 {h} ({n} bytes) is not the signed {} ({} bytes)",
                    f.sha256, f.size
                ),
            });
        }
    }
    Ok(Verified {
        created: m.created,
        packages: m.packages,
        files: m.files,
        fingerprint: key.fingerprint.clone(),
    })
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct StoreState {
    /// highest `created` ever accepted: nothing older is adopted (an operator's rollback does not lower it)
    #[serde(default)]
    pub newest: u64,
    #[serde(default)]
    pub active: Option<u64>,
    #[serde(default)]
    pub previous: Option<u64>,
    /// an image the operator rolled back from: not adopted again until a newer one exists
    #[serde(default)]
    pub rolled_back: Option<u64>,
}

pub struct Store {
    pub root: PathBuf,
    pub image: ImageKind,
}

impl Store {
    /// the net VM's store
    pub fn new(root: impl Into<PathBuf>) -> Store {
        Store::of(NETVM, root)
    }
    pub fn of(image: ImageKind, root: impl Into<PathBuf>) -> Store {
        Store {
            root: root.into(),
            image,
        }
    }
    fn state_path(&self) -> PathBuf {
        self.root.join("state.json")
    }
    pub fn state(&self) -> StoreState {
        fs::read(self.state_path())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }
    fn save(&self, s: &StoreState) -> Result<(), ImageError> {
        let tmp = self.root.join("state.json.tmp");
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| ImageError::Store(e.to_string()))?;
        f.write_all(&serde_json::to_vec_pretty(s).unwrap())
            .and_then(|_| f.sync_all())
            .map_err(|e| ImageError::Store(e.to_string()))?;
        fs::rename(&tmp, self.state_path()).map_err(|e| ImageError::Store(e.to_string()))
    }
    pub fn dir_of(&self, created: u64) -> PathBuf {
        self.root.join(created.to_string())
    }

    /// Verify the packaged image in `src`; when it is a newer one than the active image, copy it into the store and make it active.
    /// Returns what is active afterwards. An image that fails verification changes nothing (the active one keeps running).
    pub fn adopt(&self, src: &Path, keys: &[PubKey], now: u64) -> Result<Verified, ImageError> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.root)
            .map_err(|e| ImageError::Store(e.to_string()))?;
        let mut st = self.state();
        let v = verify_dir_as(&self.image, src, keys, st.newest, st.rolled_back, now)?;
        if st.active == Some(v.created) {
            return Ok(v);
        }
        let dest = self.dir_of(v.created);
        let tmp = self.root.join(format!("{}.incoming", v.created));
        let _ = fs::remove_dir_all(&tmp);
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&tmp)
            .map_err(|e| ImageError::Store(e.to_string()))?;
        let copy = (|| -> std::io::Result<()> {
            for name in v
                .files
                .iter()
                .map(|f| f.name.as_str())
                .chain([MANIFEST, SIGNATURE])
            {
                let to = tmp.join(name);
                if let Some(parent) = to.parent() {
                    fs::DirBuilder::new()
                        .recursive(true)
                        .mode(0o700)
                        .create(parent)?;
                }
                let mut from = fs::OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(src.join(name))?;
                let mut out = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&to)?;
                std::io::copy(&mut from, &mut out)?;
                out.sync_all()?;
            }
            Ok(())
        })();
        if let Err(e) = copy {
            let _ = fs::remove_dir_all(&tmp);
            return Err(ImageError::Store(format!("copy: {e}")));
        }
        // the copy is what will boot: verify THAT (the source may change between the check and the copy)
        let again = verify_dir_as(&self.image, &tmp, keys, st.newest, st.rolled_back, now);
        match again {
            Ok(v2) if v2 == v => {}
            other => {
                let _ = fs::remove_dir_all(&tmp);
                return Err(other.err().unwrap_or(ImageError::Changed {
                    name: "(image)".into(),
                    why: "the files changed while they were copied".into(),
                }));
            }
        }
        let _ = fs::remove_dir_all(&dest);
        fs::rename(&tmp, &dest).map_err(|e| ImageError::Store(e.to_string()))?;
        let old_prev = st.previous;
        st.previous = st.active;
        st.active = Some(v.created);
        st.newest = st.newest.max(v.created);
        if st.rolled_back.is_some_and(|r| r < v.created) {
            st.rolled_back = None;
        }
        self.save(&st)?;
        // keep exactly the active and the previous image
        for old in [old_prev].into_iter().flatten() {
            if Some(old) != st.active && Some(old) != st.previous {
                let _ = fs::remove_dir_all(self.dir_of(old));
            }
        }
        Ok(v)
    }

    /// The active image, verified again now (a changed file after adoption is refused here).
    pub fn active(&self, keys: &[PubKey], now: u64) -> Result<(PathBuf, Verified), ImageError> {
        let st = self.state();
        let c = st.active.ok_or_else(|| {
            ImageError::Store(format!("no {} image has been adopted", self.image.label))
        })?;
        let dir = self.dir_of(c);
        // the active image may be older than `newest` after a rollback: check it against its own age
        let v = verify_dir_as(&self.image, &dir, keys, 0, None, now)?;
        Ok((dir, v))
    }

    /// The way back: the previous image becomes active. The image rolled back from is not adopted again until a newer one is published.
    pub fn rollback(&self, keys: &[PubKey], now: u64) -> Result<Verified, ImageError> {
        let mut st = self.state();
        let prev = st
            .previous
            .ok_or_else(|| ImageError::Store("there is no previous image to go back to".into()))?;
        let v = verify_dir_as(&self.image, &self.dir_of(prev), keys, 0, None, now)?;
        st.rolled_back = st.active;
        st.previous = None;
        st.active = Some(prev);
        self.save(&st)?;
        if let Some(r) = st.rolled_back {
            let _ = fs::remove_dir_all(self.dir_of(r));
        }
        Ok(v)
    }
}

/// What the supervisor of any of the three VMs gets from `activate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Active {
    pub dir: PathBuf,
    pub verified: Verified,
    /// the installed package's image was refused (the real reason) and the previous verified image of the store is used instead
    pub refused: Option<String>,
}

/// The one start-time check of every VM that boots a packaged image: read the pinned key, adopt the installed package's image when it is newer and valid,
/// then verify the ACTIVE image of the host's own store again now. A candidate that fails keeps the previous verified image running (and says so in
/// `refused`); with no verified image at all the error carries the real reason, so the VM stays down and the page and the command line can show it.
pub fn activate(
    ik: ImageKind,
    store_root: &Path,
    image_dir: &Path,
    trust_key: &Path,
    now: u64,
) -> Result<Active, String> {
    let key = fs::read(trust_key)
        .map_err(|e| format!("the pinned release key {}: {e}", trust_key.display()))?;
    let keys = pgp::parse_keys(&key).map_err(|e| format!("the pinned release key: {e}"))?;
    let store = Store::of(ik, store_root);
    let refused = match store.adopt(image_dir, &keys, now) {
        Ok(_) => None,
        Err(e) => Some(e.to_string()),
    };
    match store.active(&keys, now) {
        Ok((dir, verified)) => Ok(Active {
            dir,
            verified,
            refused,
        }),
        Err(e) => Err(match refused {
            Some(r) => format!("the packaged {} image was refused: {r}", ik.label),
            None => format!("no verified {} image: {e}", ik.label),
        }),
    }
}

/// The command-line side, shared by `horcrux netvm image` and `horcrux svcvm image`: each returns the text to print or the real reason.
pub mod cli {
    use super::*;

    fn keys_of(trust_key: &Path) -> Result<Vec<PubKey>, String> {
        let kb = fs::read(trust_key)
            .map_err(|e| format!("the pinned release key {}: {e}", trust_key.display()))?;
        pgp::parse_keys(&kb).map_err(|e| e.to_string())
    }
    pub fn now() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }
    /// `verify DIR --key FILE [--newest N]`: no state touched. `ok <created> <fingerprint>` or the refusal's reason.
    pub fn verify(ik: &ImageKind, dir: &Path, key: &Path, newest: u64) -> Result<String, String> {
        let keys = keys_of(key)?;
        verify_dir_as(ik, dir, &keys, newest, None, now())
            .map(|v| format!("ok {} {}", v.created, v.fingerprint))
            .map_err(|e| e.to_string())
    }
    pub fn status(
        ik: ImageKind,
        store_root: &Path,
        image_dir: &Path,
        trust_key: &Path,
    ) -> Result<String, String> {
        let keys = keys_of(trust_key)?;
        let store = Store::of(ik, store_root);
        let st = store.state();
        let mut t = format!(
            "{} image, package directory {}\nactive:   {:?}\nprevious: {:?}\nnewest accepted: {}\n",
            ik.label,
            image_dir.display(),
            st.active,
            st.previous,
            st.newest
        );
        match store.active(&keys, now()) {
            Ok((d, v)) => t.push_str(&format!(
                "verified now: {} (key {}) packages: {}\n",
                d.display(),
                v.fingerprint,
                v.packages.join(" ")
            )),
            Err(e) => t.push_str(&format!("active image: NOT usable: {e}\n")),
        }
        Ok(t)
    }
    pub fn adopt(
        ik: ImageKind,
        store_root: &Path,
        image_dir: &Path,
        trust_key: &Path,
    ) -> Result<String, String> {
        let keys = keys_of(trust_key)?;
        Store::of(ik, store_root)
            .adopt(image_dir, &keys, now())
            .map(|v| {
                format!(
                    "image {} is active (signed by {}); it boots at the next {} start",
                    v.created, v.fingerprint, ik.label
                )
            })
            .map_err(|e| format!("the packaged image was refused: {e}"))
    }
    pub fn rollback(ik: ImageKind, store_root: &Path, trust_key: &Path) -> Result<String, String> {
        let keys = keys_of(trust_key)?;
        Store::of(ik, store_root)
            .rollback(&keys, now())
            .map(|v| {
                format!(
                    "rolled back: image {} is active; it boots at the next {} start",
                    v.created, ik.label
                )
            })
            .map_err(|e| format!("cannot roll back: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A throw-away gpg key signs real manifests; without gpg the tests are skipped (CI has it).
    struct Signer {
        home: tempfile::TempDir,
    }
    impl Signer {
        fn new() -> Option<Signer> {
            let home = tempfile::tempdir().ok()?;
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(home.path(), fs::Permissions::from_mode(0o700)).ok()?;
            let s = Signer { home };
            s.gpg(
                &[
                    "--passphrase",
                    "",
                    "--pinentry-mode",
                    "loopback",
                    "--quick-gen-key",
                    "image test <t@invalid>",
                    "ed25519",
                    "sign",
                    "never",
                ],
                None,
            )?;
            Some(s)
        }
        fn gpg(&self, args: &[&str], stdin: Option<&[u8]>) -> Option<Vec<u8>> {
            let mut c = std::process::Command::new("gpg");
            c.env("GNUPGHOME", self.home.path())
                .args(["--batch", "--quiet", "--yes"])
                .args(args)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null());
            let mut ch = c.spawn().ok()?;
            match stdin {
                Some(s) => ch.stdin.take()?.write_all(s).ok()?,
                None => drop(ch.stdin.take()),
            }
            let o = ch.wait_with_output().ok()?;
            o.status.success().then_some(o.stdout)
        }
        fn keys(&self) -> Vec<PubKey> {
            pgp::parse_keys(&self.gpg(&["--export"], None).unwrap()).unwrap()
        }
        fn sign(&self, data: &[u8]) -> Vec<u8> {
            self.gpg(
                &[
                    "--detach-sign",
                    "--armor",
                    "--passphrase",
                    "",
                    "--pinentry-mode",
                    "loopback",
                ],
                Some(data),
            )
            .unwrap()
        }
        /// write an image directory: initrd + one more file, signed manifest
        fn image(&self, dir: &Path, created: u64, initrd: &[u8]) {
            self.image_of(KIND, dir, created, initrd, true)
        }
        fn image_of(&self, kind: &str, dir: &Path, created: u64, initrd: &[u8], kernel: bool) {
            fs::create_dir_all(dir).unwrap();
            fs::write(dir.join(INITRD), initrd).unwrap();
            if kernel {
                fs::write(dir.join("vmlinuz"), b"kernel").unwrap();
            }
            let sha = |b: &[u8]| hex::encode(digest::digest(&digest::SHA256, b).as_ref());
            let m = ImageManifest {
                version: 1,
                kind: kind.into(),
                created,
                packages: vec!["net-firewall/patronus-0.2.0_p1".into()],
                files: vec![FileEntry {
                    name: INITRD.into(),
                    size: initrd.len() as u64,
                    sha256: sha(initrd),
                }]
                .into_iter()
                .chain(kernel.then(|| FileEntry {
                    name: "vmlinuz".into(),
                    size: 6,
                    sha256: sha(b"kernel"),
                }))
                .collect(),
            };
            let b = serde_json::to_vec(&m).unwrap();
            fs::write(dir.join(MANIFEST), &b).unwrap();
            fs::write(dir.join(SIGNATURE), self.sign(&b)).unwrap();
        }
    }

    #[test]
    fn the_good_image_is_adopted_and_the_old_one_is_kept_for_the_way_back() {
        let Some(s) = Signer::new() else { return };
        let (pkg, store) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let st = Store::new(store.path());
        s.image(pkg.path(), 1000, b"image one");
        let v = st.adopt(pkg.path(), &s.keys(), 2000).unwrap();
        assert_eq!(v.created, 1000);
        s.image(pkg.path(), 1500, b"image two");
        st.adopt(pkg.path(), &s.keys(), 2000).unwrap();
        let state = st.state();
        assert_eq!(
            (state.active, state.previous, state.newest),
            (Some(1500), Some(1000), 1500)
        );
        let (dir, v) = st.active(&s.keys(), 2000).unwrap();
        assert_eq!(fs::read(dir.join(INITRD)).unwrap(), b"image two");
        assert_eq!(v.fingerprint, s.keys()[0].fingerprint);
        // the way back: the previous image boots, and the one rolled back from is not taken again until a newer one exists
        let back = st.rollback(&s.keys(), 2000).unwrap();
        assert_eq!(back.created, 1000);
        assert_eq!(
            fs::read(st.active(&s.keys(), 2000).unwrap().0.join(INITRD)).unwrap(),
            b"image one"
        );
        let e = st.adopt(pkg.path(), &s.keys(), 2000).unwrap_err();
        assert_eq!(e, ImageError::RolledBack(1500));
        s.image(pkg.path(), 1600, b"image three");
        st.adopt(pkg.path(), &s.keys(), 2000).unwrap();
        assert_eq!(st.state().active, Some(1600));
    }

    #[test]
    fn an_older_image_is_refused_with_the_real_reason() {
        let Some(s) = Signer::new() else { return };
        let (pkg, store) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let st = Store::new(store.path());
        s.image(pkg.path(), 2000, b"new");
        st.adopt(pkg.path(), &s.keys(), 3000).unwrap();
        let old = tempfile::tempdir().unwrap();
        s.image(old.path(), 1000, b"old, correctly signed");
        let e = st.adopt(old.path(), &s.keys(), 3000).unwrap_err();
        assert_eq!(
            e,
            ImageError::Older {
                created: 1000,
                newest: 2000
            }
        );
        assert!(e.to_string().contains("replay or downgrade"));
        assert_eq!(
            st.state().active,
            Some(2000),
            "the running image is untouched"
        );
    }

    #[test]
    fn a_changed_file_is_refused_with_the_real_reason_before_and_after_adoption() {
        let Some(s) = Signer::new() else { return };
        let (pkg, store) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let st = Store::new(store.path());
        s.image(pkg.path(), 1000, b"the real image");
        fs::write(pkg.path().join(INITRD), b"the real imagE").unwrap(); // one byte
        let e = st.adopt(pkg.path(), &s.keys(), 2000).unwrap_err();
        assert!(
            matches!(&e, ImageError::Changed { name, why } if name == INITRD && why.contains("is not the signed")),
            "{e}"
        );
        assert!(st.state().active.is_none(), "nothing was adopted");
        // changed after adoption: the supervisor's check at start refuses it
        s.image(pkg.path(), 1000, b"the real image");
        st.adopt(pkg.path(), &s.keys(), 2000).unwrap();
        let active = st.dir_of(1000).join(INITRD);
        fs::write(&active, b"tampered after adoption").unwrap();
        let e = st.active(&s.keys(), 2000).unwrap_err();
        assert!(matches!(e, ImageError::Changed { .. }), "{e}");
        // a file missing from the directory
        let pkg2 = tempfile::tempdir().unwrap();
        s.image(pkg2.path(), 3000, b"x");
        fs::remove_file(pkg2.path().join("vmlinuz")).unwrap();
        let e = Store::new(tempfile::tempdir().unwrap().path())
            .adopt(pkg2.path(), &s.keys(), 4000)
            .unwrap_err();
        assert_eq!(
            e,
            ImageError::Missing {
                name: "vmlinuz".into()
            }
        );
    }

    #[test]
    fn a_wrong_key_and_a_missing_signature_are_refused_with_the_real_reason() {
        let Some(s) = Signer::new() else { return };
        let Some(other) = Signer::new() else { return };
        let (pkg, store) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let st = Store::new(store.path());
        s.image(pkg.path(), 1000, b"signed by someone else");
        let e = st.adopt(pkg.path(), &other.keys(), 2000).unwrap_err();
        assert!(matches!(e, ImageError::Signature(_)), "{e}");
        assert!(e.to_string().starts_with("signature:"));
        fs::remove_file(pkg.path().join(SIGNATURE)).unwrap();
        let e = st.adopt(pkg.path(), &s.keys(), 2000).unwrap_err();
        assert_eq!(e, ImageError::MissingSignature(SIGNATURE.into()));
        assert!(e.to_string().contains("missing signature"));
        // a manifest edited after signing (a file's hash swapped) breaks the signature, it is not read as data
        s.image(pkg.path(), 1000, b"x");
        let mut m = fs::read_to_string(pkg.path().join(MANIFEST)).unwrap();
        m = m.replace("\"created\":1000", "\"created\":9999");
        fs::write(pkg.path().join(MANIFEST), m).unwrap();
        let e = st.adopt(pkg.path(), &s.keys(), 20000).unwrap_err();
        assert!(matches!(e, ImageError::Signature(_)), "{e}");
        assert!(st.state().active.is_none());
    }

    #[test]
    fn each_vm_accepts_only_its_own_signed_image() {
        let Some(s) = Signer::new() else { return };
        let dir = tempfile::tempdir().unwrap();
        s.image_of(USBVM.kind, dir.path(), 1000, b"usb", true);
        assert!(verify_dir_as(&USBVM, dir.path(), &s.keys(), 0, None, 2000).is_ok());
        // a correctly signed USB VM image is not an audio VM image (and not a net VM image)
        for other in [&AUDIOVM, &NETVM] {
            let e = verify_dir_as(other, dir.path(), &s.keys(), 0, None, 2000).unwrap_err();
            assert!(
                matches!(&e, ImageError::Manifest(m) if m.contains("usbvm-image") && m.contains(other.label)),
                "{e}"
            );
        }
    }

    #[test]
    fn the_usb_and_audio_images_must_carry_their_own_kernel() {
        let Some(s) = Signer::new() else { return };
        let dir = tempfile::tempdir().unwrap();
        s.image_of(AUDIOVM.kind, dir.path(), 1000, b"snd", false);
        let e = verify_dir_as(&AUDIOVM, dir.path(), &s.keys(), 0, None, 2000).unwrap_err();
        assert!(
            matches!(&e, ImageError::Manifest(m) if m.contains("vmlinuz")),
            "{e}"
        );
        // the net VM's first images had none
        s.image_of(KIND, dir.path(), 1000, b"net", false);
        assert!(verify_dir_as(&NETVM, dir.path(), &s.keys(), 0, None, 2000).is_ok());
    }

    #[test]
    fn activate_runs_the_good_image_and_names_the_reason_when_there_is_none() {
        let Some(s) = Signer::new() else { return };
        let (pkg, store, keys) = (
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
        );
        let key = keys.path().join("release.asc");
        fs::write(&key, s.gpg(&["--armor", "--export"], None).unwrap()).unwrap();
        // nothing installed: not a verified image, and it says why
        let e = activate(USBVM, store.path(), pkg.path(), &key, 2000).unwrap_err();
        assert!(e.contains("USB VM") && e.contains("no manifest"), "{e}");
        s.image_of(USBVM.kind, pkg.path(), 1000, b"one", true);
        let a = activate(USBVM, store.path(), pkg.path(), &key, 2000).unwrap();
        assert_eq!((a.verified.created, a.refused), (1000, None));
        // a changed file in the package: refused with the real reason, the verified copy in the store keeps being used
        fs::write(pkg.path().join(INITRD), b"tampered").unwrap();
        s.image_of(USBVM.kind, pkg.path(), 1100, b"two", true);
        fs::write(pkg.path().join(INITRD), b"tampered").unwrap();
        let a = activate(USBVM, store.path(), pkg.path(), &key, 2000).unwrap();
        assert_eq!(a.verified.created, 1000);
        assert!(a.refused.unwrap().starts_with("changed: file initrd.img"));
        // a changed file in the host's own copy is refused too, and then nothing runs
        let own = store.path().join("1000").join(INITRD);
        fs::write(&own, b"changed after adoption").unwrap();
        let e = activate(USBVM, store.path(), pkg.path(), &key, 2000).unwrap_err();
        assert!(e.contains("changed: file initrd.img"), "{e}");
        // a fresh host whose first package is tampered: refused, nothing is active
        let fresh = tempfile::tempdir().unwrap();
        let e = activate(USBVM, fresh.path(), pkg.path(), &key, 2000).unwrap_err();
        assert!(
            e.starts_with("the packaged USB VM image was refused: changed: file initrd.img"),
            "{e}"
        );
        // the wrong key
        let other = Signer::new().unwrap();
        fs::write(&key, other.gpg(&["--armor", "--export"], None).unwrap()).unwrap();
        s.image_of(USBVM.kind, pkg.path(), 1200, b"three", true);
        let e = activate(
            USBVM,
            tempfile::tempdir().unwrap().path(),
            pkg.path(),
            &key,
            2000,
        )
        .unwrap_err();
        assert!(e.contains("signature"), "{e}");
    }

    #[test]
    fn a_key_change_is_a_pinned_set() {
        let Some(old) = Signer::new() else { return };
        let Some(new) = Signer::new() else { return };
        let (pkg, store) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let st = Store::new(store.path());
        let both: Vec<PubKey> = old.keys().into_iter().chain(new.keys()).collect();
        old.image(pkg.path(), 1000, b"signed with the old key");
        st.adopt(pkg.path(), &both, 2000).unwrap();
        new.image(pkg.path(), 1100, b"signed with the new key");
        st.adopt(pkg.path(), &both, 2000).unwrap();
        // the old key is retired: its images no longer verify, not even the one already in the store
        let e = st.active(&old.keys(), 2000).unwrap_err();
        assert!(matches!(e, ImageError::Signature(_)), "{e}");
        assert!(st.active(&new.keys(), 2000).is_ok());
    }

    #[test]
    fn hostile_manifests_are_refused() {
        let Some(s) = Signer::new() else { return };
        let dir = tempfile::tempdir().unwrap();
        let sha = hex::encode(digest::digest(&digest::SHA256, b"x").as_ref());
        let cases: Vec<(&str, String)> = vec![
            (
                "path",
                format!(
                    r#"{{"version":1,"kind":"netvm-image","created":5,"files":[{{"name":"../etc/passwd","size":1,"sha256":"{sha}"}},{{"name":"initrd.img","size":1,"sha256":"{sha}"}}]}}"#
                ),
            ),
            (
                "kind",
                format!(
                    r#"{{"version":1,"kind":"update-bundle","created":5,"files":[{{"name":"initrd.img","size":1,"sha256":"{sha}"}}]}}"#
                ),
            ),
            (
                "no initrd",
                format!(
                    r#"{{"version":1,"kind":"netvm-image","created":5,"files":[{{"name":"vmlinuz","size":1,"sha256":"{sha}"}}]}}"#
                ),
            ),
            (
                "future",
                format!(
                    r#"{{"version":1,"kind":"netvm-image","created":99999999,"files":[{{"name":"initrd.img","size":1,"sha256":"{sha}"}}]}}"#
                ),
            ),
            (
                "dup",
                format!(
                    r#"{{"version":1,"kind":"netvm-image","created":5,"files":[{{"name":"initrd.img","size":1,"sha256":"{sha}"}},{{"name":"initrd.img","size":1,"sha256":"{sha}"}}]}}"#
                ),
            ),
            (
                "unknown field",
                format!(
                    r#"{{"version":1,"kind":"netvm-image","created":5,"extra":1,"files":[{{"name":"initrd.img","size":1,"sha256":"{sha}"}}]}}"#
                ),
            ),
        ];
        fs::write(dir.path().join(INITRD), b"x").unwrap();
        for (what, m) in cases {
            fs::write(dir.path().join(MANIFEST), &m).unwrap();
            fs::write(dir.path().join(SIGNATURE), s.sign(m.as_bytes())).unwrap();
            let e = verify_dir(dir.path(), &s.keys(), 0, None, 1000).unwrap_err();
            assert!(matches!(e, ImageError::Manifest(_)), "{what}: {e}");
        }
    }
}
