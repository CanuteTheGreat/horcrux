//! Fixed reads under the API account. No joins, password changes or service actions.
#[derive(Clone, Copy)]
pub enum Probe<'a> {
    Settle,
    Vzdump(&'a str),
    Ip4,
    Neighbors,
    FindMount(&'a str),
    BlockType(&'a str),
    Links,
    Addresses(&'a str),
    Ports(&'a str),
    Vlans(&'a str),
    /// `ip -j -4|-6 addr show`
    AddrJson(bool),
    /// `ip [-4] -o addr show dev DEV`
    AddrLine(&'a str, bool),
    AdInfo,
    AdTest,
    Tickets,
    Keytab(&'a str),
    Users,
    Groups,
    Trust,
    Ping,
    Identity(&'a str),
    Dns(&'a str),
    SambaInstalled,
    Ldap(&'a str),
    /// A read of libvirt's own database through its socket (`virsh -c URI VERB`): the verbs of [`VirshRead`] only.
    Virsh(VirshRead<'a>),
    /// `lsblk -J -b -o ...`: the kernel's block device list (Disks page).
    DiskList,
    /// `BIN version` / `BIN --version` of a vulnerability scanner or the Falco sensor the settings name (a program path, never a
    /// request value; the answer is parsed for a version string only).
    Version(VersionTool, &'a str),
    /// `systemctl list-units --type=service --all --plain --no-legend --no-pager` (the services page).
    SystemdUnits,
    /// `systemctl list-unit-files --type=service --plain --no-legend --no-pager`
    SystemdUnitFiles,
    /// `systemctl show --type=service --property=Id,MainPID --no-pager`
    SystemdMainPids,
    /// `journalctl --list-boots --no-pager [-o json]` (the boots the log page offers).
    JournalBoots(bool),
    /// `journalctl -F _SYSTEMD_UNIT --no-pager` (the units that logged).
    JournalUnits,
    /// `apt list --upgradable`
    AptUpgradable,
    /// `apt-cache search --names-only PATTERN`
    AptSearch(&'a str),
    /// `bridge fdb show dev DEV`
    FdbShow(&'a str),
}

/// The libvirt reads the import pages make. A domain or network name that starts with `-` is refused (it would be an option).
#[derive(Clone, Copy)]
pub enum VirshRead<'a> {
    /// `list --all --name`
    ListAll,
    /// `domstate DOMAIN`
    DomState(&'a str),
    /// `dumpxml --inactive DOMAIN`
    DumpXml(&'a str),
    /// `net-dumpxml NETWORK`
    NetDumpXml(&'a str),
}

impl<'a> VirshRead<'a> {
    pub fn args(self) -> Vec<&'a str> {
        match self {
            Self::ListAll => vec!["list", "--all", "--name"],
            Self::DomState(d) => vec!["domstate", d],
            Self::DumpXml(d) => vec!["dumpxml", "--inactive", d],
            Self::NetDumpXml(n) => vec!["net-dumpxml", n],
        }
    }
    fn name(self) -> Option<&'a str> {
        match self {
            Self::ListAll => None,
            Self::DomState(n) | Self::DumpXml(n) | Self::NetDumpXml(n) => Some(n),
        }
    }
}

/// The libvirt connection URI of this host (`HORCRUX_LIBVIRT_URI`, default the system instance).
pub fn libvirt_uri() -> String {
    std::env::var("HORCRUX_LIBVIRT_URI").unwrap_or_else(|_| "qemu:///system".into())
}

#[derive(Clone, Copy)]
pub enum VersionTool {
    Scanner,
    Falco,
    /// `qemu-system-ARCH --version` of the binary the Diagnostics page finds.
    Qemu,
}

impl<'a> Probe<'a> {
    fn command(self) -> (&'a str, Vec<&'a str>) {
        match self {
            Self::Settle => ("udevadm", vec!["settle", "-t", "2"]),
            Self::Vzdump(path) => {
                let flag = tar_flag(path);
                let mut args = Vec::new();
                if !flag.is_empty() {
                    args.push(flag);
                }
                args.extend(["-xOf", path, "./etc/vzdump/pct.conf"]);
                ("tar", args)
            }
            Self::Ip4 => ("ip", vec!["-j", "-4", "addr", "show"]),
            Self::Neighbors => ("ip", vec!["-j", "-4", "neigh", "show"]),
            Self::FindMount(path) => ("findmnt", vec!["-n", "-o", "SOURCE,FSTYPE", "-T", path]),
            Self::BlockType(dev) => ("lsblk", vec!["-s", "-n", "-o", "TYPE", dev]),
            Self::Links => ("ip", vec!["-j", "-d", "link", "show"]),
            Self::Addresses(dev) => ("ip", vec!["-j", "addr", "show", "dev", dev]),
            Self::Ports(name) => ("ip", vec!["-j", "link", "show", "master", name]),
            Self::AddrJson(v6) => (
                "ip",
                vec!["-j", if v6 { "-6" } else { "-4" }, "addr", "show"],
            ),
            Self::AddrLine(dev, v4_only) => {
                let mut args = vec!["-o", "addr", "show", "dev", dev];
                if v4_only {
                    args.insert(0, "-4");
                }
                ("ip", args)
            }
            Self::Vlans(port) => ("bridge", vec!["-j", "vlan", "show", "dev", port]),
            Self::AdInfo => ("net", vec!["ads", "info"]),
            Self::AdTest => ("net", vec!["ads", "testjoin"]),
            Self::Tickets => ("klist", vec![]),
            Self::Keytab(path) => ("klist", vec!["-k", path]),
            Self::Users => ("wbinfo", vec!["-u"]),
            Self::Groups => ("wbinfo", vec!["-g"]),
            Self::Trust => ("wbinfo", vec!["--check-secret"]),
            Self::Ping => ("wbinfo", vec!["--ping-dc"]),
            Self::Identity(user) => ("id", vec!["--", user]),
            Self::Dns(name) => ("host", vec![name]),
            Self::SambaInstalled => ("which", vec!["net"]),
            Self::Virsh(r) => ("virsh", r.args()),
            Self::DiskList => (
                "lsblk",
                vec![
                    "-J",
                    "-b",
                    "-o",
                    "NAME,PATH,SIZE,MODEL,SERIAL,TYPE,ROTA,TRAN,FSTYPE,MOUNTPOINT,LABEL,FSUSED,RO",
                ],
            ),
            Self::Version(VersionTool::Scanner, bin) => (bin, vec!["version"]),
            Self::Version(VersionTool::Falco | VersionTool::Qemu, bin) => (bin, vec!["--version"]),
            Self::SystemdUnits => (
                "systemctl",
                vec![
                    "list-units",
                    "--type=service",
                    "--all",
                    "--plain",
                    "--no-legend",
                    "--no-pager",
                ],
            ),
            Self::SystemdUnitFiles => (
                "systemctl",
                vec![
                    "list-unit-files",
                    "--type=service",
                    "--plain",
                    "--no-legend",
                    "--no-pager",
                ],
            ),
            Self::SystemdMainPids => (
                "systemctl",
                vec![
                    "show",
                    "--type=service",
                    "--property=Id,MainPID",
                    "--no-pager",
                ],
            ),
            Self::JournalBoots(json) => {
                let mut a = vec!["--list-boots", "--no-pager"];
                if json {
                    a.extend(["-o", "json"]);
                }
                ("journalctl", a)
            }
            Self::JournalUnits => ("journalctl", vec!["-F", "_SYSTEMD_UNIT", "--no-pager"]),
            Self::AptUpgradable => ("apt", vec!["list", "--upgradable"]),
            Self::AptSearch(q) => ("apt-cache", vec!["search", "--names-only", q]),
            Self::FdbShow(dev) => ("bridge", vec!["fdb", "show", "dev", dev]),
            Self::Ldap(uri) => (
                "ldapsearch",
                vec![
                    "-x",
                    "-o",
                    "nettimeout=5",
                    "-l",
                    "5",
                    "-H",
                    uri,
                    "-b",
                    "",
                    "-s",
                    "base",
                ],
            ),
        }
    }
}

pub async fn unprivileged_probe(probe: Probe<'_>) -> std::io::Result<std::process::Output> {
    if matches!(probe, Probe::Dns(name) if name.starts_with('-')) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid DNS name",
        ));
    }
    if matches!(probe, Probe::Virsh(r) if r.name().is_some_and(|n| n.is_empty() || n.starts_with('-')))
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid libvirt name",
        ));
    }
    if matches!(probe, Probe::Version(_, bin) if !bin.starts_with('/')) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "a version probe needs an absolute program path",
        ));
    }
    if matches!(probe, Probe::AptSearch(q) | Probe::FdbShow(q) if q.is_empty() || q.starts_with('-') || q.contains('\0'))
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid name",
        ));
    }
    let (program, args) = probe.command();
    // libvirt's client may be named by the node's own environment (a test installs a stand-in) and takes its URI as the first option
    let (program, first): (std::ffi::OsString, Vec<String>) = match probe {
        Probe::Virsh(_) => (
            std::env::var_os("HORCRUX_VIRSH").unwrap_or_else(|| program.into()),
            vec!["-c".into(), libvirt_uri()],
        ),
        _ => (program.into(), vec![]),
    };
    tokio::process::Command::new(program)
        .args(first)
        .args(args)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
}

/// A probe's standard output, as the system pages read command text: an error carries the tool's own message. 60 s at most.
pub async fn probe_text(probe: Probe<'_>) -> Result<String, String> {
    let (program, args) = probe.command();
    let shown = format!("{program} {}", args.join(" "));
    let out = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        unprivileged_probe(probe),
    )
    .await
    .map_err(|_| format!("{shown} timed out"))?
    .map_err(|e| format!("{program}: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        let err = if err.trim().is_empty() {
            String::from_utf8_lossy(&out.stdout)
        } else {
            err
        };
        Err(format!("{shown}: {}", err.trim()))
    }
}

fn tar_flag(name: &str) -> &'static str {
    if name.ends_with(".zst") {
        "--zstd"
    } else if name.ends_with(".gz") || name.ends_with(".tgz") {
        "-z"
    } else if name.ends_with(".lzo") {
        "--lzop"
    } else if name.ends_with(".xz") {
        "-J"
    } else {
        ""
    }
}

#[cfg(test)]
mod tests {
    use super::Probe::*;
    use super::VersionTool;
    #[test]
    fn exact_probe_programs() {
        let programs = [
            Settle,
            Vzdump("/backup.tar.gz"),
            Ip4,
            Neighbors,
            FindMount("/"),
            BlockType("/dev/sda"),
            Links,
            Addresses("a"),
            Ports("b"),
            Vlans("c"),
            AddrJson(false),
            AddrLine("a", true),
            AdInfo,
            AdTest,
            Tickets,
            Keytab("path"),
            Users,
            Groups,
            Trust,
            Ping,
            Identity("user"),
            Dns("name"),
            SambaInstalled,
            Ldap("uri"),
            Virsh(super::VirshRead::ListAll),
            Virsh(super::VirshRead::DomState("d")),
            Virsh(super::VirshRead::DumpXml("d")),
            Virsh(super::VirshRead::NetDumpXml("n")),
            DiskList,
            Version(VersionTool::Scanner, "/usr/bin/grype"),
            Version(VersionTool::Falco, "/usr/bin/falco"),
            Version(VersionTool::Qemu, "/usr/bin/qemu-system-x86_64"),
            SystemdUnits,
            SystemdUnitFiles,
            SystemdMainPids,
            JournalBoots(true),
            JournalBoots(false),
            JournalUnits,
            AptUpgradable,
            AptSearch("curl"),
            FdbShow("vx0"),
        ]
        .map(|probe| probe.command().0);
        assert_eq!(
            programs,
            [
                "udevadm",
                "tar",
                "ip",
                "ip",
                "findmnt",
                "lsblk",
                "ip",
                "ip",
                "ip",
                "bridge",
                "ip",
                "ip",
                "net",
                "net",
                "klist",
                "klist",
                "wbinfo",
                "wbinfo",
                "wbinfo",
                "wbinfo",
                "id",
                "host",
                "which",
                "ldapsearch",
                "virsh",
                "virsh",
                "virsh",
                "virsh",
                "lsblk",
                "/usr/bin/grype",
                "/usr/bin/falco",
                "/usr/bin/qemu-system-x86_64",
                "systemctl",
                "systemctl",
                "systemctl",
                "journalctl",
                "journalctl",
                "journalctl",
                "apt",
                "apt-cache",
                "bridge"
            ]
        );
    }

    #[tokio::test]
    async fn a_version_probe_needs_an_absolute_program_and_a_dns_name_cannot_be_an_option() {
        use super::{unprivileged_probe, VersionTool};
        for bin in ["grype", "./grype", "../bin/trivy", ""] {
            let e = unprivileged_probe(Version(VersionTool::Scanner, bin))
                .await
                .unwrap_err();
            assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput, "{bin:?}");
        }
        let e = unprivileged_probe(Dns("-x")).await.unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput);
        // an absolute program that is not there is an ordinary error, not a spawn of something else
        let e = unprivileged_probe(Version(VersionTool::Falco, "/nonexistent/falco"))
            .await
            .unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::NotFound);
    }

    #[tokio::test]
    async fn a_name_that_is_an_option_never_reaches_apt_cache_or_bridge() {
        use super::unprivileged_probe;
        for p in [
            AptSearch("-o"),
            AptSearch(""),
            FdbShow("--help"),
            FdbShow(""),
        ] {
            let e = unprivileged_probe(p).await.unwrap_err();
            assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput);
        }
    }

    #[test]
    fn the_new_reads_pass_only_their_fixed_arguments() {
        assert_eq!(
            JournalBoots(true).command(),
            (
                "journalctl",
                vec!["--list-boots", "--no-pager", "-o", "json"]
            )
        );
        assert_eq!(
            JournalBoots(false).command(),
            ("journalctl", vec!["--list-boots", "--no-pager"])
        );
        assert_eq!(
            AptSearch("curl").command(),
            ("apt-cache", vec!["search", "--names-only", "curl"])
        );
        assert_eq!(
            FdbShow("vx0").command(),
            ("bridge", vec!["fdb", "show", "dev", "vx0"])
        );
        assert_eq!(
            AptUpgradable.command(),
            ("apt", vec!["list", "--upgradable"])
        );
    }

    #[test]
    fn the_version_probe_passes_only_its_fixed_argument() {
        use super::VersionTool;
        assert_eq!(
            Version(VersionTool::Scanner, "/x/trivy").command(),
            ("/x/trivy", vec!["version"])
        );
        assert_eq!(
            Version(VersionTool::Falco, "/x/falco").command(),
            ("/x/falco", vec!["--version"])
        );
    }
}
