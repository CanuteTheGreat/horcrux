//! Template and domain-disk storage: one set of semantics, two backends.
//!
//! * `qcow2` (default, works anywhere): a template version is a read-only
//!   qcow2 file `templates/<name>/v<n>.qcow2`; a domain's root is a qcow2
//!   overlay whose backing file is that version.
//! * `zfs`: a template is a zvol `<ds>/templates/<name>` with one snapshot
//!   `@v<n>` per version; a domain's root is `zfs clone` of that snapshot
//!   (`<ds>/domains/<id>/root`) and its home volume a zvol beside it.
//!
//! In both, a version is never modified after it exists, a domain's root is
//! recreated from the template's current version at every start, and only
//! the home volume survives a restart.
use horcrux_common::domain::{Backend, Settings, Template, TemplateVersion};
use horcrux_common::{Error, Result};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::process::Command;

#[derive(Clone)]
pub struct Store {
    pub dir: PathBuf,
    pub settings: Settings,
}

async fn run(prog: &str, args: &[&str]) -> Result<String> {
    let out = Command::new(prog)
        .args(args)
        .output()
        .await
        .map_err(|e| Error::System(format!("{prog}: {e}")))?;
    if !out.status.success() {
        return Err(Error::System(format!(
            "{prog} {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn io(e: std::io::Error) -> Error {
    Error::System(e.to_string())
}

/// Create `dir` (and the domain store's own directories above it) readable by this account only.
/// The unprivileged QEMU accounts get exactly the `x` they need on the way to their own files from
/// the isolation ACLs; without this, one VM's account could list another domain's directory.
fn private_dir(root: &Path, dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).map_err(io)?;
    let mut p = dir;
    loop {
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700)).map_err(io)?;
        if p == root {
            return Ok(());
        }
        match p.parent() {
            Some(parent) if parent.starts_with(root) => p = parent,
            _ => return Ok(()),
        }
    }
}

/// Format and virtual size of an image, refusing anything but a plain
/// qcow2 or raw file without a backing file or external data file.
pub async fn image_info(path: &Path) -> Result<(String, u64)> {
    if !path.is_absolute() {
        return Err(Error::Validation("source_path must be absolute".into()));
    }
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| Error::Validation(format!("{}: {e}", path.display())))?;
    if !meta.file_type().is_file() {
        return Err(Error::Validation(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    let p = path.to_string_lossy();
    // `-f raw` first: it never parses guest-controlled metadata, and the real
    // format is only trusted when qemu-img agrees on a second look with `-U`.
    let json = run("qemu-img", &["info", "--output=json", "-U", &p]).await?;
    let v: serde_json::Value =
        serde_json::from_str(&json).map_err(|e| Error::System(e.to_string()))?;
    let fmt = v["format"].as_str().unwrap_or("").to_string();
    if fmt != "qcow2" && fmt != "raw" {
        return Err(Error::Validation(format!(
            "template source must be qcow2 or raw, not {fmt:?}"
        )));
    }
    if v.get("backing-filename").is_some() || v.pointer("/format-specific/data/data-file").is_some()
    {
        return Err(Error::Validation(
            "template source must not use a backing file or external data file".into(),
        ));
    }
    let size = v["virtual-size"]
        .as_u64()
        .ok_or_else(|| Error::System("qemu-img gave no virtual size".into()))?;
    Ok((fmt, size))
}

impl Store {
    pub fn new(dir: PathBuf, settings: Settings) -> Self {
        Store { dir, settings }
    }

    pub fn template_dir(&self, name: &str) -> PathBuf {
        self.dir.join("templates").join(name)
    }
    pub fn version_file(&self, name: &str, n: u32) -> PathBuf {
        self.template_dir(name).join(format!("v{n}.qcow2"))
    }
    /// Directory of a domain's own files (qcow2 backend; also holds nothing else for zfs).
    pub fn domain_dir(&self, id: &str) -> PathBuf {
        self.dir.join("vms").join(id)
    }

    fn zfs_parent(&self) -> Result<&str> {
        self.settings
            .dataset
            .as_deref()
            .filter(|d| valid_dataset(d))
            .ok_or_else(|| {
                Error::Validation("the ZFS backend needs a valid `dataset` setting".into())
            })
    }
    fn zvol_path(dataset: &str) -> String {
        format!("/dev/zvol/{dataset}")
    }
    fn tpl_dataset(&self, name: &str) -> Result<String> {
        Ok(format!("{}/templates/{name}", self.zfs_parent()?))
    }
    fn dom_dataset(&self, id: &str) -> Result<String> {
        Ok(format!("{}/domains/{id}", self.zfs_parent()?))
    }

    /// Add `source` to `tpl` as its next version and make it current.
    /// Running domains keep their root; every domain picks it up at its next start.
    pub async fn add_version(&self, tpl: &mut Template, source: &Path) -> Result<()> {
        let (fmt, vsize) = image_info(source).await?;
        let n = tpl.versions.iter().map(|v| v.n).max().unwrap_or(0) + 1;
        match tpl.backend {
            Backend::Qcow2 => {
                let dir = self.template_dir(&tpl.name);
                private_dir(&self.dir, &dir)?;
                let tmp = dir.join(format!(".v{n}.tmp"));
                let dst = self.version_file(&tpl.name, n);
                let _ = std::fs::remove_file(&tmp);
                let r = run(
                    "qemu-img",
                    &[
                        "convert",
                        "-f",
                        &fmt,
                        "-O",
                        "qcow2",
                        &source.to_string_lossy(),
                        &tmp.to_string_lossy(),
                    ],
                )
                .await;
                if let Err(e) = r {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(e);
                }
                std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o444))
                    .map_err(io)?;
                std::fs::rename(&tmp, &dst).map_err(io)?;
            }
            Backend::Zfs => {
                let ds = self.tpl_dataset(&tpl.name)?;
                let dev = Self::zvol_path(&ds);
                let size = vsize.div_ceil(1 << 20) << 20;
                if n == 1 {
                    run("zfs", &["create", "-p", "-s", "-V", &size.to_string(), &ds]).await?;
                } else {
                    run("zfs", &["set", "readonly=off", &ds]).await?;
                    let cur = run("zfs", &["get", "-Hpo", "value", "volsize", &ds]).await?;
                    if size > cur.trim().parse::<u64>().unwrap_or(0) {
                        run("zfs", &["set", &format!("volsize={size}"), &ds]).await?;
                    }
                }
                let r = async {
                    wait_for(&dev).await?;
                    run(
                        "qemu-img",
                        &[
                            "convert",
                            "-n",
                            "-f",
                            &fmt,
                            "-O",
                            "raw",
                            &source.to_string_lossy(),
                            &dev,
                        ],
                    )
                    .await?;
                    run("zfs", &["snapshot", &format!("{ds}@v{n}")]).await?;
                    run("zfs", &["set", "readonly=on", &ds]).await
                }
                .await;
                if let Err(e) = r {
                    if n == 1 {
                        let _ = run("zfs", &["destroy", "-r", &ds]).await;
                    } else {
                        let _ = run("zfs", &["set", "readonly=on", &ds]).await;
                    }
                    return Err(e);
                }
                tpl.dataset = self.settings.dataset.clone();
            }
        }
        tpl.versions.push(TemplateVersion {
            n,
            created_at: chrono::Utc::now().timestamp(),
            size_bytes: vsize,
        });
        tpl.current = n;
        Ok(())
    }

    /// Throw away whatever root the domain had and make a fresh one from `version`.
    /// Returns the disk path to put in the VM config.
    pub async fn fresh_root(&self, id: &str, tpl: &Template, version: u32) -> Result<String> {
        if !tpl.versions.iter().any(|v| v.n == version) {
            return Err(Error::Validation(format!(
                "template {} has no version {version}",
                tpl.name
            )));
        }
        match tpl.backend {
            Backend::Qcow2 => {
                let dir = self.domain_dir(id);
                private_dir(&self.dir, &dir)?;
                let root = dir.join("root.qcow2");
                remove_if_exists(&root)?;
                let backing = self.version_file(&tpl.name, version);
                run(
                    "qemu-img",
                    &[
                        "create",
                        "-f",
                        "qcow2",
                        "-b",
                        &backing.to_string_lossy(),
                        "-F",
                        "qcow2",
                        &root.to_string_lossy(),
                    ],
                )
                .await?;
                Ok(root.to_string_lossy().into_owned())
            }
            Backend::Zfs => {
                let parent = tpl
                    .dataset
                    .clone()
                    .unwrap_or(self.zfs_parent()?.to_string());
                let s = Store {
                    dir: self.dir.clone(),
                    settings: Settings {
                        backend: Backend::Zfs,
                        dataset: Some(parent),
                    },
                };
                let root = format!("{}/root", s.dom_dataset(id)?);
                if run("zfs", &["list", "-H", "-o", "name", &root])
                    .await
                    .is_ok()
                {
                    destroy_retry(&root).await?;
                    // The old device node goes away asynchronously (udev). Wait for that before cloning, or a start can
                    // see the OLD node, report success, and then lose it to the late removal.
                    wait_gone(&Self::zvol_path(&root)).await;
                }
                let snap = format!("{}@v{version}", s.tpl_dataset(&tpl.name)?);
                run("zfs", &["clone", "-p", &snap, &root]).await?;
                let dev = Self::zvol_path(&root);
                wait_for(&dev).await?;
                Ok(dev)
            }
        }
    }

    /// Create the home volume once (never touched again by a restart).
    pub async fn make_home(&self, id: &str, backend: Backend, gb: u64) -> Result<String> {
        match backend {
            Backend::Qcow2 => {
                let dir = self.domain_dir(id);
                private_dir(&self.dir, &dir)?;
                let home = dir.join("home.qcow2");
                run(
                    "qemu-img",
                    &[
                        "create",
                        "-f",
                        "qcow2",
                        &home.to_string_lossy(),
                        &format!("{gb}G"),
                    ],
                )
                .await?;
                Ok(home.to_string_lossy().into_owned())
            }
            Backend::Zfs => {
                let ds = format!("{}/home", self.dom_dataset(id)?);
                run("zfs", &["create", "-p", "-s", "-V", &format!("{gb}G"), &ds]).await?;
                let dev = Self::zvol_path(&ds);
                wait_for(&dev).await?;
                Ok(dev)
            }
        }
    }

    /// Remove every disk and file of a domain (delete, or end of a disposable one).
    pub async fn destroy_domain(&self, id: &str, backend: Backend) -> Result<()> {
        match backend {
            Backend::Qcow2 => {
                let dir = self.domain_dir(id);
                match std::fs::remove_dir_all(&dir) {
                    Ok(()) => Ok(()),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                    Err(e) => Err(io(e)),
                }
            }
            Backend::Zfs => {
                let ds = self.dom_dataset(id)?;
                if run("zfs", &["list", "-H", "-o", "name", &ds]).await.is_ok() {
                    destroy_retry(&ds).await?;
                }
                // The VM's own files (UEFI vars, TPM state, sockets) were named after the zvol path below the sidecar
                // directory; the VM record's deletion removes the files but leaves this directory. `ds` is a validated
                // dataset name ending in the domain's random id, so this is that domain's directory and nothing else.
                if valid_dataset(&ds) {
                    let dir = crate::vm::sidecar::root().join("zvol").join(&ds);
                    match std::fs::remove_dir_all(&dir) {
                        Ok(()) => {}
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Err(e) => return Err(io(e)),
                    }
                }
                Ok(())
            }
        }
    }

    /// Names of domain directories/datasets present on disk (for the orphan sweep).
    pub async fn present_domains(&self, backend: Backend) -> Vec<String> {
        match backend {
            Backend::Qcow2 => std::fs::read_dir(self.dir.join("vms"))
                .map(|rd| {
                    rd.flatten()
                        .filter_map(|e| e.file_name().into_string().ok())
                        .collect()
                })
                .unwrap_or_default(),
            Backend::Zfs => {
                let Ok(parent) = self.zfs_parent() else {
                    return vec![];
                };
                let base = format!("{parent}/domains/");
                run(
                    "zfs",
                    &[
                        "list",
                        "-H",
                        "-o",
                        "name",
                        "-d",
                        "1",
                        "-r",
                        &format!("{parent}/domains"),
                    ],
                )
                .await
                .map(|o| {
                    o.lines()
                        .filter_map(|l| l.strip_prefix(&base))
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default()
            }
        }
    }
}

fn remove_if_exists(p: &Path) -> Result<()> {
    match std::fs::remove_file(p) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io(e)),
    }
}

/// `zfs destroy -r`, retried while the dataset is busy: QEMU that was just killed, or udev probing the volume, may still hold it
/// open for a moment. Any other error is returned at once.
async fn destroy_retry(ds: &str) -> Result<()> {
    let mut last = None;
    for _ in 0..50 {
        match run("zfs", &["destroy", "-r", ds]).await {
            Ok(_) => return Ok(()),
            Err(e) if e.to_string().contains("busy") => {
                last = Some(e);
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            Err(e) => return Err(e),
        }
    }
    Err(last.unwrap_or_else(|| Error::System(format!("zfs destroy {ds}: still busy"))))
}

/// Wait (bounded) until `dev` is gone; a host without udev never had the node, so this returns at once there.
async fn wait_gone(dev: &str) {
    for _ in 0..100 {
        if !Path::new(dev).exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn wait_for(dev: &str) -> Result<()> {
    for _ in 0..100 {
        if Path::new(dev).exists() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(Error::System(format!("{dev} did not appear")))
}

/// ZFS dataset names: path components of letters, digits, `_ - . :`, no `@` or `#`.
pub fn valid_dataset(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 200
        && !s.starts_with('/')
        && !s.starts_with('-')
        && !s.ends_with('/')
        && s.split('/').all(|c| {
            !c.is_empty()
                && c != "."
                && c != ".."
                && c.chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || "_-.:".contains(ch))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_directories_are_private() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("domains");
        let leaf = root.join("vms/dom1");
        private_dir(&root, &leaf).unwrap();
        for p in [&root, &root.join("vms"), &leaf] {
            assert_eq!(
                std::fs::metadata(p).unwrap().permissions().mode() & 0o777,
                0o700,
                "{}",
                p.display()
            );
        }
        // the tempdir above the store is not touched
        assert_ne!(
            std::fs::metadata(t.path()).unwrap().permissions().mode() & 0o777,
            0
        );
    }

    #[test]
    fn dataset_names_cannot_smuggle_options_or_snapshots() {
        assert!(valid_dataset("rpool/horcrux"));
        assert!(!valid_dataset("-o/x"));
        assert!(
            !valid_dataset("rpool/a@b") && !valid_dataset("rpool//x") && !valid_dataset("/rpool")
        );
        assert!(!valid_dataset("rpool/../x") && !valid_dataset(""));
    }
}
