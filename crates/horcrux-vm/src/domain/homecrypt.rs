//! Encrypted home volume of a domain.
//!
//! The home volume is a LUKS volume that QEMU opens itself (`format=luks,key-secret=...`), so the same code serves the
//! `qcow2` backend (a sparse LUKS file `home.luks`) and the `zfs` backend (LUKS written into the zvol `<domain>/home`),
//! and every copy of the volume that leaves the host's running system (a ZFS snapshot or replica, a backup, a stolen or
//! discarded disk) is ciphertext. The key is a secret file QEMU reads at start; it is never on a command line.
//!
//! What this is and is not (the text the API shows before it is switched on is `docs/DOMAINS.md`, "Home encryption"):
//! * `host-key`: the key file lives on the host, root-only. It works with nobody present. It protects copies of the
//!   volume, not a stolen host whose own disk is not encrypted.
//! * `passphrase`: nothing about the key is stored on the host; it is asked when the domain is started.
//! * Losing the key loses the home volume. There is no back door.
//!
//! A conversion is crash safe: the record of the domain (its `home_encryption`) says which format the home volume has,
//! [`Store::reconcile_home`] keeps exactly the volume of that format and removes every other one, so a power cut at any
//! point either finishes the conversion or goes back, and never leaves the only copy deleted.
use super::backend::{
    destroy_retry, io, private_dir, run, sync_volume, verified_node, wait_zvol, Store,
};
use horcrux_common::domain::Backend;
use horcrux_common::{Error, Result};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// ZFS user property that records the format of a home zvol (`plain` | `luks`). A home zvol without it is plain
/// (every home volume made before encryption existed); a candidate volume without it is a half-written copy.
pub const PROP: &str = "horcrux:home-format";
/// Room a LUKS header needs in front of the payload.
const LUKS_OVERHEAD_BYTES: u64 = 64 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fmt {
    Plain,
    Luks,
}

impl Fmt {
    pub fn name(self) -> &'static str {
        match self {
            Fmt::Plain => "plain",
            Fmt::Luks => "luks",
        }
    }
}

/// A random key: 64 hex characters (256 bits), used as the LUKS passphrase of a `host-key` volume.
pub fn new_key() -> String {
    hex::encode(rand::random::<[u8; 32]>())
}

/// 8..=256 bytes, no NUL, CR or LF (the secret file holds exactly these bytes).
pub fn valid_passphrase(s: &str) -> bool {
    (8..=256).contains(&s.len()) && !s.bytes().any(|b| b == 0 || b == b'\n' || b == b'\r')
}

/// Where the passphrase of a `passphrase` domain is put (tmpfs) for the moment QEMU starts, and removed afterwards.
pub fn runtime_key_path(id: &str) -> PathBuf {
    PathBuf::from("/run/horcrux/domain-keys").join(format!("{id}.key"))
}

/// Write `secret` (no newline) to `path`, mode 0600, replacing any older file. Parent directories are 0700.
pub fn write_secret_file(path: &Path, secret: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(io)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(io)?;
    }
    let _ = std::fs::remove_file(path);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(io)?;
    f.write_all(secret.as_bytes()).map_err(io)?;
    f.sync_all().map_err(io)
}

/// Overwrite a file's bytes with zeros and remove it (the key file of a volume that is gone, a plain volume that was
/// converted). On a copy-on-write file system the old blocks may survive; the docs say so.
pub async fn scrub_file(path: &Path) {
    if path.exists() {
        let p = path.to_string_lossy().into_owned();
        let _ = run("shred", &["-n", "0", "-z", "-u", &p]).await;
        let _ = std::fs::remove_file(path);
    }
}

/// Text shown before encryption is switched on, and required to be acknowledged.
pub const KEY_LOSS_TEXT: &str = "If the key is lost, the home volume of this domain can never be read again: there is no recovery \
and no back door, for you, for us or for anyone else. host-key: the key is a file on this host \
(/var/lib/horcrux/domains/keys/<id>.key). A copy or backup of the volume without that file is unreadable, and so is the volume if the \
file or this host's disk is lost, so keep your own copy of the key (GET /api/domains/<id>/home-encryption/key shows it once to an \
administrator). passphrase: nothing is stored on the host, so a forgotten passphrase loses the data. Encryption protects copies and \
stolen disks; it does not protect a running, unlocked domain from the host's administrators. On ZFS or on a copy-on-write file system \
the old unencrypted blocks stay in the pool's free space until they are overwritten (a new domain that is encrypted from the start \
has none).";

/// A one-time key file of a `passphrase` domain: on tmpfs, 0600, removed when this value is dropped.
pub struct RuntimeKey(PathBuf);

impl RuntimeKey {
    pub fn write(id: &str, passphrase: &str) -> Result<Self> {
        let p = runtime_key_path(id);
        write_secret_file(&p, passphrase)?;
        Ok(RuntimeKey(p))
    }
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for RuntimeKey {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Remove a key file written for a conversion: a runtime one just disappears, a host key of a failed try is scrubbed.
pub async fn remove_secret(path: &Path, runtime: bool) {
    if runtime {
        let _ = std::fs::remove_file(path);
    } else {
        scrub_file(path).await;
    }
}

/// Is this host a desktop (a person can type a passphrase at start)? `HORCRUX_DESKTOP=1|0` decides when set, else a
/// display manager that is installed says yes.
pub fn is_desktop() -> bool {
    match std::env::var("HORCRUX_DESKTOP").ok().as_deref() {
        Some("1") | Some("true") => return true,
        Some("0") | Some("false") => return false,
        _ => {}
    }
    [
        "/etc/init.d/display-manager",
        "/etc/init.d/gdm",
        "/etc/init.d/sddm",
        "/etc/init.d/lightdm",
        "/usr/lib/systemd/system/gdm.service",
        "/usr/lib/systemd/system/sddm.service",
        "/usr/lib/systemd/system/lightdm.service",
        "/etc/systemd/system/display-manager.service",
    ]
    .iter()
    .any(|p| Path::new(p).exists())
}

/// Does `dir` (or the first existing parent) sit on ZFS-encrypted storage or a dm-crypt device? Used to tell the owner
/// whether the key file is protected against theft of the whole host. Best effort: "no" when it cannot tell.
pub async fn on_encrypted_storage(dir: &Path) -> bool {
    let mut p = dir.to_path_buf();
    while !p.exists() {
        if !p.pop() {
            return false;
        }
    }
    let Ok(src) = run(
        "findmnt",
        &["-no", "SOURCE,FSTYPE", "-T", &p.to_string_lossy()],
    )
    .await
    else {
        return false;
    };
    let src = src.trim().to_string();
    let mut it = src.split_whitespace();
    let (source, fstype) = (it.next().unwrap_or(""), it.next().unwrap_or(""));
    if fstype == "zfs" {
        let enc = run("zfs", &["get", "-H", "-o", "value", "keystatus", source])
            .await
            .map(|v| v.trim() == "available")
            .unwrap_or(false);
        return enc;
    }
    if source.starts_with("/dev/mapper/") || source.contains("crypt") {
        return run(
            "cryptsetup",
            &["status", source.trim_start_matches("/dev/mapper/")],
        )
        .await
        .is_ok();
    }
    false
}

/// One side of a conversion, as a `qemu-img --image-opts` string plus the secret object it needs.
struct Spec {
    opts: String,
    secret: Option<String>,
}

/// `limit`: show only this many bytes of a LUKS volume. On a zvol the LUKS device is as big as the volume minus its header, which is
/// a little more than the plain volume it replaces; the copy and the byte comparison must look at exactly the original size.
fn spec(
    path: &str,
    fmt: Fmt,
    qcow2: bool,
    key_file: Option<&Path>,
    tag: &str,
    limit: Option<u64>,
) -> Spec {
    match fmt {
        Fmt::Plain => Spec {
            opts: format!(
                "driver={},file.filename={}",
                if qcow2 { "qcow2" } else { "raw" },
                path.replace(',', ",,")
            ),
            secret: None,
        },
        Fmt::Luks => Spec {
            opts: match limit {
                None => format!(
                    "driver=luks,file.filename={},key-secret={tag}",
                    path.replace(',', ",,")
                ),
                Some(n) => format!(
                    "driver=raw,size={n},file.driver=luks,file.file.filename={},file.key-secret={tag}",
                    path.replace(',', ",,")
                ),
            },
            secret: key_file.map(|k| format!("secret,id={tag},file={}", k.display())),
        },
    }
}

impl Store {
    pub fn keys_dir(&self) -> PathBuf {
        self.dir.join("keys")
    }
    pub fn host_key_path(&self, id: &str) -> PathBuf {
        self.keys_dir().join(format!("{id}.key"))
    }

    fn home_file(&self, id: &str, f: Fmt, suffix: &str) -> PathBuf {
        let name = match f {
            Fmt::Plain => "home.qcow2",
            Fmt::Luks => "home.luks",
        };
        self.domain_dir(id).join(format!("{name}{suffix}"))
    }

    fn home_zvol(&self, id: &str, which: &str) -> Result<String> {
        Ok(format!("{}/{which}", self.dom_dataset(id)?))
    }

    /// Format of the existing zfs home candidate `ds`, `None` when it has none recorded.
    async fn zfs_fmt(ds: &str) -> Option<Fmt> {
        let v = run("zfs", &["get", "-H", "-o", "value", PROP, ds])
            .await
            .ok()?;
        match v.trim() {
            "luks" => Some(Fmt::Luks),
            "plain" => Some(Fmt::Plain),
            _ => None,
        }
    }

    async fn zfs_exists(ds: &str) -> bool {
        run("zfs", &["list", "-H", "-o", "name", ds]).await.is_ok()
    }

    /// Create the (empty) LUKS home volume of a NEW domain; returns the disk path QEMU uses.
    pub async fn create_luks_home(
        &self,
        id: &str,
        backend: Backend,
        gb: u64,
        key_file: &Path,
    ) -> Result<String> {
        match backend {
            Backend::Qcow2 => {
                let dir = self.domain_dir(id);
                private_dir(&self.dir, &dir)?;
                let p = self.home_file(id, Fmt::Luks, "");
                luks_create(&p.to_string_lossy(), &format!("{gb}G"), key_file).await?;
                Ok(p.to_string_lossy().into_owned())
            }
            Backend::Zfs => {
                let ds = self.home_zvol(id, "home")?;
                let dev = self.new_zvol(&ds, gb, Fmt::Luks).await?;
                luks_create(&dev, &format!("{gb}G"), key_file).await?;
                run("zfs", &["set", &format!("{PROP}=luks"), &ds]).await?;
                Ok(Self::zvol_path(&ds))
            }
        }
    }

    /// Wait (bounded, 30 s) until the device link of the domain's home volume is there and is that volume. After QEMU has closed
    /// a zvol, udev looks at it again and rewrites `/dev/zvol/<dataset>`: for a moment (run 71011: 0.2 s after the stop) the link
    /// is missing, and whatever opens the path then (a conversion, a backup, a `qemu-img`) fails with "No such file or directory".
    /// Nothing to wait for on qcow2 or when the home volume does not exist. The error names the volume and says what to do.
    pub async fn wait_home_link(&self, id: &str, backend: Backend) -> Result<()> {
        if backend != Backend::Zfs {
            return Ok(());
        }
        let ds = self.home_zvol(id, "home")?;
        if !Self::zfs_exists(&ds).await {
            return Ok(());
        }
        wait_zvol(&Self::zvol_path(&ds), &ds).await.map_err(|e| {
            Error::System(format!(
                "the home volume of domain {id} is not available as a device yet: {e}. Nothing was changed; wait a few seconds and try again, \
                 or run `udevadm trigger --subsystem-match=block --action=change` on this host"
            ))
        })
    }

    /// A thin zvol for a volume of `gb` GiB of payload (LUKS gets room for its header).
    async fn new_zvol(&self, ds: &str, gb: u64, fmt: Fmt) -> Result<String> {
        let bytes = (gb << 30)
            + if fmt == Fmt::Luks {
                LUKS_OVERHEAD_BYTES
            } else {
                0
            };
        run("zfs", &["create", "-p", "-s", "-V", &bytes.to_string(), ds]).await?;
        let dev = Self::zvol_path(ds);
        verified_node(&dev, ds).await
    }

    /// Mark the plain home volume of an existing domain as plain (so a later reconcile can tell it from a half copy).
    pub async fn mark_home_plain(&self, id: &str, backend: Backend) -> Result<()> {
        if backend == Backend::Zfs {
            let ds = self.home_zvol(id, "home")?;
            if Self::zfs_fmt(&ds).await.is_none() {
                run("zfs", &["set", &format!("{PROP}=plain"), &ds]).await?;
            }
        }
        Ok(())
    }

    /// An encrypted volume cannot stay sparse (zeros encrypt to random-looking bytes that are written and cannot be compressed),
    /// so the copy needs the volume's whole size next to the old one. Said before anything is written: a pool or disk that
    /// fills up in the middle of a copy is a failure that must never be possible (and ZFS reports a block device write that
    /// did not fit late, at write-back).
    async fn ensure_space(&self, id: &str, backend: Backend, gb: u64) -> Result<()> {
        let need = (gb << 30) + LUKS_OVERHEAD_BYTES + (128 << 20);
        let (have, where_) = match backend {
            Backend::Zfs => {
                let ds = self.dom_dataset(id)?;
                let v = run("zfs", &["get", "-Hp", "-o", "value", "available", &ds]).await?;
                (v.trim().parse::<u64>().unwrap_or(0), ds)
            }
            Backend::Qcow2 => {
                let dir = self.domain_dir(id);
                let v = run("df", &["-B1", "--output=avail", &dir.to_string_lossy()]).await?;
                (
                    v.lines()
                        .nth(1)
                        .and_then(|l| l.trim().parse::<u64>().ok())
                        .unwrap_or(0),
                    dir.to_string_lossy().into_owned(),
                )
            }
        };
        if have < need {
            return Err(Error::Conflict(format!(
                "not enough free space in {where_} to convert the home volume ({} MiB free, {} MiB needed: an encrypted volume is \
                 always fully allocated, and the copy sits next to the old volume until it is verified). Nothing was changed",
                have >> 20,
                need >> 20
            )));
        }
        Ok(())
    }

    /// Copy the home volume `from` -> the other format NEXT to it (never over it), and prove the copy is identical.
    /// `key_file` is the LUKS side's key (the new key when encrypting, the current key when decrypting). Returns nothing;
    /// [`Store::commit_home`] puts the copy in place.
    pub async fn copy_home(
        &self,
        id: &str,
        backend: Backend,
        gb: u64,
        from: Fmt,
        key_file: &Path,
    ) -> Result<()> {
        let to = if from == Fmt::Plain {
            Fmt::Luks
        } else {
            Fmt::Plain
        };
        self.ensure_space(id, backend, gb).await?;
        // clear a half copy of an earlier try
        self.drop_candidates(id, backend, &[Candidate::New]).await?;
        let (src, dst, qcow2_src) = match backend {
            Backend::Qcow2 => {
                let src = self.home_file(id, from, "");
                let dst = self.home_file(id, to, ".new");
                if to == Fmt::Luks {
                    luks_create(&dst.to_string_lossy(), &format!("{gb}G"), key_file).await?;
                } else {
                    run(
                        "qemu-img",
                        &[
                            "create",
                            "-f",
                            "qcow2",
                            &dst.to_string_lossy(),
                            &format!("{gb}G"),
                        ],
                    )
                    .await?;
                }
                (
                    src.to_string_lossy().into_owned(),
                    dst.to_string_lossy().into_owned(),
                    true,
                )
            }
            Backend::Zfs => {
                let src_ds = self.home_zvol(id, "home")?;
                let dst_ds = self.home_zvol(id, "home-new")?;
                // the source link may be missing for a moment after the domain was stopped (udev rewrites it)
                self.wait_home_link(id, backend).await?;
                let dev = self.new_zvol(&dst_ds, gb, to).await?;
                if to == Fmt::Luks {
                    luks_create(&dev, &format!("{gb}G"), key_file).await?;
                }
                let src = verified_node(&Self::zvol_path(&src_ds), &src_ds).await?;
                (src, dev, false)
            }
        };
        let limit = (backend == Backend::Zfs).then_some(gb << 30);
        let s = spec(&src, from, qcow2_src, Some(key_file), "hxs", limit);
        // the destination of a qcow2 plain copy is qcow2, a zvol is raw
        let d = spec(
            &dst,
            to,
            backend == Backend::Qcow2,
            Some(key_file),
            "hxd",
            limit,
        );
        let mut args: Vec<String> = vec![
            "convert".into(),
            "-n".into(),
            "--image-opts".into(),
            "--target-image-opts".into(),
        ];
        let mut cmp: Vec<String> = vec!["compare".into(), "--image-opts".into()];
        for sec in [&s.secret, &d.secret].into_iter().flatten() {
            args.extend(["--object".into(), sec.clone()]);
            cmp.extend(["--object".into(), sec.clone()]);
        }
        args.extend([s.opts.clone(), d.opts.clone()]);
        cmp.extend([s.opts, d.opts]);
        let a: Vec<&str> = args.iter().map(String::as_str).collect();
        let c: Vec<&str> = cmp.iter().map(String::as_str).collect();
        let r = async {
            run("qemu-img", &a).await?;
            // convert has exited and closed both images. Close each flush handle
            // before compare reopens the same two logical images.
            sync_volume(&src)?;
            sync_volume(&dst)?;
            run("qemu-img", &c)
                .await
                .map_err(|e| Error::System(format!("home comparison failed: {e}")))
        }
        .await;
        if let Err(e) = r {
            let _ = self.drop_candidates(id, backend, &[Candidate::New]).await;
            return Err(e);
        }
        if backend == Backend::Zfs {
            // only a verified copy gets its format property: a half copy never has one
            let ds = self.home_zvol(id, "home-new")?;
            run("zfs", &["set", &format!("{PROP}={}", to.name()), &ds]).await?;
        }
        Ok(())
    }

    /// Put the verified copy in place of the home volume. The old volume stays (as `home-old` on zfs, as the other file
    /// on qcow2) until [`Store::reconcile_home`] removes it after the domain record changed. Idempotent.
    pub async fn commit_home(&self, id: &str, backend: Backend, to: Fmt) -> Result<()> {
        match backend {
            Backend::Qcow2 => {
                let new = self.home_file(id, to, ".new");
                let fin = self.home_file(id, to, "");
                if new.exists() {
                    std::fs::rename(&new, &fin).map_err(io)?;
                }
                Ok(())
            }
            Backend::Zfs => {
                let home = self.home_zvol(id, "home")?;
                let new = self.home_zvol(id, "home-new")?;
                let old = self.home_zvol(id, "home-old")?;
                if Self::zfs_exists(&new).await {
                    if Self::zfs_exists(&old).await {
                        destroy_retry(&old).await?;
                    }
                    run("zfs", &["rename", &home, &old]).await?;
                    run("zfs", &["rename", &new, &home]).await?;
                    wait_zvol(&Self::zvol_path(&home), &home).await?;
                }
                Ok(())
            }
        }
    }

    /// Keep the home volume of format `want` and remove every other candidate (the old volume after a conversion, a half
    /// copy after a crash). Refuses to remove anything while no volume of `want` exists. Returns the disk path to use.
    pub async fn reconcile_home(&self, id: &str, backend: Backend, want: Fmt) -> Result<String> {
        match backend {
            Backend::Qcow2 => {
                for f in [Fmt::Plain, Fmt::Luks] {
                    scrub_file(&self.home_file(id, f, ".new")).await;
                }
                let keep = self.home_file(id, want, "");
                if !keep.exists() {
                    return Err(Error::Conflict(format!(
                        "domain {id}: its {} home volume {} is missing; nothing was removed",
                        want.name(),
                        keep.display()
                    )));
                }
                let other = self.home_file(
                    id,
                    if want == Fmt::Luks {
                        Fmt::Plain
                    } else {
                        Fmt::Luks
                    },
                    "",
                );
                scrub_file(&other).await;
                Ok(keep.to_string_lossy().into_owned())
            }
            Backend::Zfs => {
                let home = self.home_zvol(id, "home")?;
                let mut keep: Option<String> = None;
                for name in ["home", "home-old", "home-new"] {
                    let ds = self.home_zvol(id, name)?;
                    if !Self::zfs_exists(&ds).await {
                        continue;
                    }
                    // a `home` without the property is a plain volume of before; any other one without it is a half copy
                    let f = match Self::zfs_fmt(&ds).await {
                        Some(f) => Some(f),
                        None if name == "home" => Some(Fmt::Plain),
                        None => None,
                    };
                    if f == Some(want) && keep.is_none() {
                        keep = Some(ds);
                    }
                }
                let Some(keep) = keep else {
                    return Err(Error::Conflict(format!(
                        "domain {id}: no {} home volume found; nothing was removed",
                        want.name()
                    )));
                };
                for name in ["home", "home-old", "home-new"] {
                    let ds = self.home_zvol(id, name)?;
                    if ds != keep && Self::zfs_exists(&ds).await {
                        destroy_retry(&ds).await?;
                    }
                }
                if keep != home {
                    run("zfs", &["rename", &keep, &home]).await?;
                }
                let dev = Self::zvol_path(&home);
                wait_zvol(&dev, &home).await?;
                Ok(dev)
            }
        }
    }

    async fn drop_candidates(&self, id: &str, backend: Backend, which: &[Candidate]) -> Result<()> {
        for w in which {
            match (backend, w) {
                (Backend::Qcow2, Candidate::New) => {
                    for f in [Fmt::Plain, Fmt::Luks] {
                        scrub_file(&self.home_file(id, f, ".new")).await;
                    }
                }
                (Backend::Zfs, Candidate::New) => {
                    let ds = self.home_zvol(id, "home-new")?;
                    if Self::zfs_exists(&ds).await {
                        destroy_retry(&ds).await?;
                    }
                }
            }
        }
        Ok(())
    }

    /// True when the key in `key_file` really unlocks the LUKS volume at `path`: a read of the first sector. (`qemu-img info`
    /// opens a LUKS volume without I/O and does not need the key at all, so it cannot answer this.)
    pub async fn luks_opens(path: &str, key_file: &Path) -> bool {
        let s = spec(path, Fmt::Luks, false, Some(key_file), "hxk", None);
        let mut args = vec!["-r".to_string(), "--image-opts".into()];
        if let Some(sec) = &s.secret {
            args.extend(["--object".into(), sec.clone()]);
        }
        args.extend(["-c".into(), "read 0 512".into(), s.opts]);
        let a: Vec<&str> = args.iter().map(String::as_str).collect();
        run("qemu-io", &a).await.is_ok()
    }
}

enum Candidate {
    New,
}

async fn luks_create(path: &str, size: &str, key_file: &Path) -> Result<()> {
    run(
        "qemu-img",
        &[
            "create",
            "-f",
            "luks",
            "--object",
            &format!("secret,id=hxk,file={}", key_file.display()),
            "-o",
            "key-secret=hxk",
            path,
            size,
        ],
    )
    .await
    .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn no_device_link_is_waited_for_on_qcow2() {
        let t = tempfile::tempdir().unwrap();
        let st = Store::new(t.path().to_path_buf(), Default::default());
        st.wait_home_link("dom1", Backend::Qcow2).await.unwrap();
    }

    #[test]
    fn keys_and_passphrases() {
        let k = new_key();
        assert_eq!(k.len(), 64);
        assert_ne!(k, new_key());
        assert!(valid_passphrase("correct horse battery"));
        assert!(!valid_passphrase("short"));
        assert!(!valid_passphrase("has\nnewline-in-it"));
        assert!(!valid_passphrase(&"x".repeat(257)));
    }

    #[test]
    fn secret_file_is_private_and_exact() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("k/dom1.key");
        write_secret_file(&p, "abcdefgh").unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"abcdefgh");
        assert_eq!(
            std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(p.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        write_secret_file(&p, "other-secret").unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"other-secret");
    }

    #[test]
    fn image_opts_escape_commas() {
        let s = spec(
            "/a,b/c",
            Fmt::Luks,
            false,
            Some(Path::new("/k")),
            "hxs",
            None,
        );
        assert!(s.opts.contains("file.filename=/a,,b/c"), "{}", s.opts);
        assert_eq!(s.secret.as_deref(), Some("secret,id=hxs,file=/k"));
        let l = spec(
            "/a,b/c",
            Fmt::Luks,
            false,
            Some(Path::new("/k")),
            "hxs",
            Some(4096),
        );
        assert!(
            l.opts.starts_with("driver=raw,size=4096,file.driver=luks,")
                && l.opts.contains("file.file.filename=/a,,b/c"),
            "{}",
            l.opts
        );
    }
}
