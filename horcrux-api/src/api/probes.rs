//! Fixed reads under the API account. No joins, password changes or service actions.
#[derive(Clone, Copy)]
pub(crate) enum Probe<'a> {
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
}

impl<'a> Probe<'a> {
    fn command(self) -> (&'static str, Vec<&'a str>) {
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

pub(crate) async fn unprivileged_probe(probe: Probe<'_>) -> std::io::Result<std::process::Output> {
    if matches!(probe, Probe::Dns(name) if name.starts_with('-')) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid DNS name",
        ));
    }
    let (program, args) = probe.command();
    tokio::process::Command::new(program)
        .args(args)
        .kill_on_drop(true)
        .output()
        .await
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
                "ldapsearch"
            ]
        );
    }
}
