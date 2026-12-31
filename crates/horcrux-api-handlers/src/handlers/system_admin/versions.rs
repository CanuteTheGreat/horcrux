//! Versions of the platform pieces on this node (System > About):
//! kernel, QEMU, libvirt, Incus, LXC, LXD, Podman, Docker, OpenZFS, Ceph.
//!
//! * `GET /api/system/versions`
//! * `GET /api/system/version`                the build of this manager: version, commit, build time (UTC epoch), channel
//!
//! Package versions come from the installed-package database (Portage's
//! `/var/db/pkg`, or `dpkg-query` on Debian-family hosts); what is actually
//! loaded or running is reported next to it where it can differ (the
//! running kernel, the loaded ZFS module), because an update installs the
//! new version while the old one keeps running until a restart.
use super::portage_tree as pt;
use super::{rooted, sysroot, which};
use crate::AppState;
use axum::{routing::get, Json, Router};
use serde::Serialize;
use std::path::Path;
use std::sync::Arc;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/system/versions", get(versions))
        .route("/api/system/version", get(build_version))
}

/// (id, display name, Portage atom, Debian package)
pub const COMPONENTS: &[(&str, &str, &str, &str)] = &[
    (
        "kernel",
        "Linux kernel",
        "virtual/dist-kernel",
        "linux-image-amd64",
    ),
    ("qemu", "QEMU", "app-emulation/qemu", "qemu-system-x86"),
    (
        "libvirt",
        "libvirt",
        "app-emulation/libvirt",
        "libvirt-daemon",
    ),
    ("incus", "Incus", "app-containers/incus", "incus"),
    ("lxc", "LXC", "app-containers/lxc", "lxc"),
    ("lxd", "LXD", "app-containers/lxd", "lxd"),
    ("podman", "Podman", "app-containers/podman", "podman"),
    ("docker", "Docker", "app-containers/docker", "docker.io"),
    ("zfs", "OpenZFS", "sys-fs/zfs", "zfsutils-linux"),
    ("ceph", "Ceph", "sys-cluster/ceph", "ceph-common"),
];

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Component {
    pub id: String,
    pub name: String,
    pub package: String,
    /// installed package version (`None`: not installed)
    pub version: Option<String>,
    /// what runs now when it differs from the package (running kernel,
    /// loaded ZFS module)
    pub running: Option<String>,
    /// extra facts (Ceph release name, the kernel line)
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Versions {
    pub horcrux: String,
    /// The build of this manager (same as `GET /api/system/version`).
    pub build: horcrux_common::buildinfo::BuildInfo,
    /// `portage` | `apt` | `unknown`
    pub package_db: String,
    pub components: Vec<Component>,
}

/// The installed version of a Debian package, read from dpkg's own database (`/var/lib/dpkg/status`, world readable), as
/// `dpkg-query -W -f='${Status}|${Version}'` reports it: only a package whose status ends in `installed`.
pub(crate) fn dpkg_version(pkg: &str) -> Option<String> {
    let text = std::fs::read_to_string(super::rooted("/var/lib/dpkg/status")).ok()?;
    dpkg_version_in(&text, pkg)
}

pub(crate) fn dpkg_version_in(status_db: &str, pkg: &str) -> Option<String> {
    status_db.split("\n\n").find_map(|stanza| {
        let (mut name, mut status, mut version) = (None, None, None);
        for line in stanza.lines() {
            match line.split_once(": ") {
                Some(("Package", v)) => name = Some(v.trim()),
                Some(("Status", v)) => status = Some(v.trim()),
                Some(("Version", v)) => version = Some(v.trim()),
                _ => {}
            }
        }
        (name == Some(pkg) && status.is_some_and(|s| s.ends_with("installed")))
            .then(|| version.filter(|v| !v.is_empty()).map(str::to_string))
            .flatten()
    })
}

fn read_trim(p: &Path) -> Option<String> {
    std::fs::read_to_string(p)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// The version of Horcrux itself as the package manager knows it
/// (`horcrux-bin-0.1.0_p202612220658` -> `0.1.0_p202612220658`; the
/// source-built `horcrux`; `horcrux` / `horcrux-bin` under dpkg). A build
/// that is not installed as a package (a development run, a container) has
/// only the crate version, which is then the one true version.
pub fn horcrux_version(root: &Path, portage: bool, apt: bool) -> String {
    let pkg = if portage {
        ["app-emulation/horcrux-bin", "app-emulation/horcrux"]
            .iter()
            .find_map(|a| pt::installed(root, a).into_iter().next())
    } else if apt {
        ["horcrux", "horcrux-bin"]
            .iter()
            .find_map(|p| dpkg_version(p))
    } else {
        None
    };
    pkg.unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string())
}

pub fn gather(root: &Path, portage: bool, apt: bool) -> Versions {
    let line = super::kernel_line::load().line;
    let components = COMPONENTS
        .iter()
        .map(|(id, name, atom, deb)| {
            let (package, mut version) = if portage {
                (
                    atom.to_string(),
                    pt::installed(root, atom).into_iter().next(),
                )
            } else if apt {
                (deb.to_string(), dpkg_version(deb))
            } else {
                (atom.to_string(), None)
            };
            let mut running = None;
            let mut note = None;
            match *id {
                "kernel" => {
                    if portage && version.is_none() {
                        version = super::kernel_line::KERNEL_PACKAGES[..2]
                            .iter()
                            .find_map(|p| pt::installed(root, p).into_iter().next());
                    }
                    running = read_trim(&root.join("proc/sys/kernel/osrelease"))
                        .or_else(|| read_trim(Path::new("/proc/sys/kernel/osrelease")));
                    note = Some(format!("kernel line: {}", line.as_str()));
                }
                "zfs" => {
                    running = read_trim(&root.join("sys/module/zfs/version"))
                        .map(|v| format!("module {v}"));
                }
                "ceph" => {
                    note = version.as_deref().map(|v| {
                        crate::handlers::ceph_install::release_label(pt::major_minor(v).0)
                    });
                }
                _ => {}
            }
            Component {
                id: id.to_string(),
                name: name.to_string(),
                package,
                version,
                running,
                note,
            }
        })
        .collect();
    Versions {
        horcrux: horcrux_version(root, portage, apt),
        build: horcrux_common::buildinfo::current(),
        package_db: if portage {
            "portage"
        } else if apt {
            "apt"
        } else {
            "unknown"
        }
        .into(),
        components,
    }
}

/// What this running manager is next to what the package installed (the two differ after an update until the
/// service is restarted). One source for `GET /api/version`, `GET /api/system/version`, the web page and the CLI.
pub struct ServiceState {
    pub running: horcrux_common::buildinfo::BuildInfo,
    /// When this process started, UTC epoch seconds.
    pub started: i64,
    /// The build the installed package carries (`/etc/horcrux-release`); `None` when there is no such record.
    pub installed: Option<horcrux_common::buildinfo::BuildInfo>,
    /// The installed package is newer than the code that runs.
    pub restart_needed: bool,
}

/// The build the package record `text` (`/etc/horcrux-release`) describes.
pub(crate) fn installed_build(text: &str) -> horcrux_common::buildinfo::BuildInfo {
    let m = parse_release_file(text);
    let get = |k: &str| m.get(k).map(String::as_str).unwrap_or("");
    horcrux_common::buildinfo::BuildInfo::new(
        get("HORCRUX_VERSION"),
        get("HORCRUX_COMMIT"),
        get("HORCRUX_BUILD_EPOCH"),
        get("HORCRUX_CHANNEL"),
    )
}

pub(crate) fn service_state_from(
    running: horcrux_common::buildinfo::BuildInfo,
    started: i64,
    release_file: Option<&str>,
) -> ServiceState {
    use horcrux_common::buildinfo::{compare, Age};
    let installed = release_file.map(installed_build);
    // a record without a build time and commit says nothing about the code: never claim a restart is needed from it
    let restart_needed = installed.as_ref().is_some_and(|i| {
        (i.commit != "unknown" || i.build_epoch.is_some())
            && compare(i, Some(&running)) == Age::Older
    });
    ServiceState {
        running,
        started,
        installed,
        restart_needed,
    }
}

pub fn service_state() -> ServiceState {
    let text = std::fs::read_to_string(rooted("etc/horcrux-release")).ok();
    service_state_from(
        horcrux_common::buildinfo::current(),
        horcrux_common::buildinfo::started_epoch(),
        text.as_deref(),
    )
}

/// `GET /api/version` (no login: the footer, the sign-in page, the About page and the CLI read it). `version` is the
/// installed package; `running`, `started` and `restart_needed` say what the process really is. An older service
/// answers `version` only, which is how the CLI tells that the service is older than itself.
pub async fn public_version() -> Json<serde_json::Value> {
    let portage = rooted("var/db/pkg").is_dir();
    let apt = !portage && which("dpkg-query").is_some();
    let st = service_state();
    Json(serde_json::json!({
        "version": horcrux_version(&sysroot(), portage, apt),
        "running": st.running,
        "started": st.started,
        "installed_build": st.installed,
        "restart_needed": st.restart_needed,
    }))
}

/// The build of this manager: version, commit, build time (UTC epoch), channel, plus what the installed
/// package says (`/etc/horcrux-release`, written by the package) so a mismatch between the running
/// binary and the installed package (API not restarted after an update) is visible.
async fn build_version() -> Json<serde_json::Value> {
    let installed = std::fs::read_to_string(rooted("etc/horcrux-release"))
        .ok()
        .map(|t| parse_release_file(&t));
    let st = service_state();
    Json(serde_json::json!({
        "running": st.running,
        "installed": installed,
        "started": st.started,
        "restart_needed": st.restart_needed,
    }))
}

/// `KEY=value` / `KEY="value"` lines of `/etc/horcrux-release`.
fn parse_release_file(text: &str) -> std::collections::BTreeMap<String, String> {
    text.lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), v.trim().trim_matches('"').to_string()))
        .collect()
}

async fn versions() -> Json<Versions> {
    let portage = rooted("var/db/pkg").is_dir();
    let apt = !portage && which("dpkg-query").is_some();
    Json(gather(&sysroot(), portage, apt))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_package_newer_than_the_running_code_needs_a_restart() {
        use horcrux_common::buildinfo::BuildInfo;
        let c = |e: &str| BuildInfo::new("0.2.0", "3f2a9c1d4e5f6071", e, "daily");
        let rel = |e: &str, c: &str| {
            format!("HORCRUX_VERSION=0.2.0\nHORCRUX_CHANNEL=daily\nHORCRUX_COMMIT={c}\nHORCRUX_BUILD_EPOCH={e}\n")
        };
        // package built after the running binary: restart
        let st = service_state_from(
            c("1798031400"),
            5,
            Some(&rel("1798700000", "aaaaaaaaaaaaaaaa")),
        );
        assert!(st.restart_needed);
        // same build: nothing to do
        let st = service_state_from(
            c("1798031400"),
            5,
            Some(&rel("1798031400", "3f2a9c1d4e5f6071")),
        );
        assert!(!st.restart_needed);
        // running newer than the package record (a development run): nothing to do
        let st = service_state_from(
            c("1798700000"),
            5,
            Some(&rel("1798031400", "aaaaaaaaaaaaaaaa")),
        );
        assert!(!st.restart_needed);
        // no record, or an empty one: never claim anything
        assert!(!service_state_from(c("1798031400"), 5, None).restart_needed);
        assert!(
            !service_state_from(c("1798031400"), 5, Some("HORCRUX_VERSION=0.2.0\n")).restart_needed
        );
    }

    #[test]
    fn release_file_is_parsed() {
        let m = super::parse_release_file("# c\nHORCRUX_VERSION=\"0.2.1-dev\"\nHORCRUX_CHANNEL=daily\nHORCRUX_BUILD_EPOCH=1798031400\n");
        assert_eq!(m["HORCRUX_CHANNEL"], "daily");
        assert_eq!(m["HORCRUX_VERSION"], "0.2.1-dev");
        assert_eq!(m["HORCRUX_BUILD_EPOCH"], "1798031400");
    }

    use super::super::portage_tree::tests::vdb;
    use super::*;

    #[test]
    fn dpkg_status_database_gives_the_installed_version_only() {
        let db = "Package: qemu-system-x86\nStatus: install ok installed\nVersion: 1:9.2.0-1\n\n\
                  Package: libvirt-daemon\nStatus: deinstall ok config-files\nVersion: 10.0.0\n\n\
                  Package: lxc\nStatus: install ok unpacked\nVersion: 6.0\n\n\
                  Package: docker.io\nStatus: install ok installed\nDescription: a Version: tricky\nVersion: 26.1\n";
        assert_eq!(
            dpkg_version_in(db, "qemu-system-x86").as_deref(),
            Some("1:9.2.0-1")
        );
        assert_eq!(dpkg_version_in(db, "libvirt-daemon"), None);
        assert_eq!(dpkg_version_in(db, "lxc"), None);
        assert_eq!(dpkg_version_in(db, "docker.io").as_deref(), Some("26.1"));
        assert_eq!(dpkg_version_in(db, "qemu"), None);
    }

    #[test]
    fn horcrux_version_is_the_installed_package() {
        let t = tempfile::tempdir().unwrap();
        // no package: the crate version
        assert_eq!(
            horcrux_version(t.path(), true, false),
            env!("CARGO_PKG_VERSION")
        );
        vdb(
            t.path(),
            "app-emulation/horcrux-bin",
            "0.1.0_p202612220658",
            "",
        );
        assert_eq!(
            horcrux_version(t.path(), true, false),
            "0.1.0_p202612220658"
        );
    }

    #[test]
    fn versions_come_from_the_vdb_with_running_facts() {
        let t = tempfile::tempdir().unwrap();
        vdb(t.path(), "app-emulation/qemu", "11.1.3", "");
        vdb(t.path(), "app-containers/incus", "7.6", "");
        vdb(t.path(), "app-containers/lxc", "7.0.0-r1", "");
        vdb(t.path(), "sys-fs/zfs", "2.4.4", "");
        vdb(t.path(), "sys-cluster/ceph", "21.2.0", "");
        vdb(t.path(), "sys-kernel/gentoo-kernel-bin", "6.18.64_p1", "");
        std::fs::create_dir_all(t.path().join("sys/module/zfs")).unwrap();
        std::fs::write(t.path().join("sys/module/zfs/version"), "2.4.4-1\n").unwrap();
        std::fs::create_dir_all(t.path().join("proc/sys/kernel")).unwrap();
        std::fs::write(
            t.path().join("proc/sys/kernel/osrelease"),
            "6.18.64-p1-gentoo-dist\n",
        )
        .unwrap();
        let v = gather(t.path(), true, false);
        let get = |id: &str| v.components.iter().find(|c| c.id == id).unwrap().clone();
        assert_eq!(v.package_db, "portage");
        assert_eq!(get("qemu").version.as_deref(), Some("11.1.3"));
        assert_eq!(get("incus").version.as_deref(), Some("7.6"));
        assert_eq!(get("lxc").version.as_deref(), Some("7.0.0-r1"));
        assert_eq!(get("lxd").version, None);
        assert_eq!(get("zfs").running.as_deref(), Some("module 2.4.4-1"));
        assert_eq!(get("ceph").note.as_deref(), Some("Umbrella (21)"));
        let k = get("kernel");
        assert_eq!(k.version.as_deref(), Some("6.18.64_p1"));
        assert_eq!(k.running.as_deref(), Some("6.18.64-p1-gentoo-dist"));
    }
}
