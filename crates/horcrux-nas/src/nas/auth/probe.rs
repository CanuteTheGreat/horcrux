//! The one place where the directory code of this crate starts a program under the API account.
//!
//! Only questions: the directory and Kerberos tools below, each with an argument layout fixed by [`Query`]. A caller picks a
//! variant and hands it values (a name, a SID, a path, a search); it never hands an argument list, and no shell is involved. Every
//! value is checked here (not empty, not longer than 256 bytes, no control character, never starting with `-`), so a value cannot
//! become an option of the tool. A secret (a bind or Kerberos password) is written to the tool's standard input, never to an argument
//! or the environment, and is cut out of whatever the tool says back.
//!
//! What this is not: anything that changes the machine. Joining, leaving, the machine account, keytabs and service control are
//! typed operations of the privileged helper (`helper.rs`). `kinit`, `kdestroy` and `klist` work on the API account's OWN credential
//! cache, which needs no privilege.
use horcrux_common::{Error, Result};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

/// The programs this module may start. A test names every one; a new program is a visible change here.
pub(crate) const PROGRAMS: [&str; 8] = [
    "wbinfo",
    "getent",
    "klist",
    "kinit",
    "kdestroy",
    "ldapsearch",
    "net",
    "ntlm_auth",
];

const LIMIT: usize = 1 << 20;
const SECS: u64 = 30;
const PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// What a program answered.
#[derive(Debug, Clone)]
pub(crate) struct Out {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Database {
    Passwd,
    Group,
}

/// One LDAP search (`ldapsearch -x`), with an optional simple bind whose password goes in on standard input.
#[derive(Debug, Clone)]
pub(crate) struct LdapSearch<'a> {
    pub uri: &'a str,
    pub bind_dn: Option<&'a str>,
    pub bind_password: Option<&'a str>,
    pub use_tls: bool,
    pub base: &'a str,
    /// `base` scope only (a connection test) instead of the whole subtree
    pub scope_base: bool,
    pub filter: Option<&'a str>,
    pub attributes: &'a [&'a str],
}

/// The questions, each with its own fixed argument layout.
#[derive(Debug, Clone)]
pub(crate) enum Query<'a> {
    WbUsers,
    WbGroups,
    WbUserGroups(&'a str),
    WbNameToSid(&'a str),
    WbSidToName(&'a str),
    WbSidToUid(&'a str),
    WbUidToSid(u32),
    WbCheckSecret,
    WbPing,
    WbAllDomains,
    WbDcName(&'a str),
    Getent(Database, &'a str),
    NetAdsInfo,
    /// `klist -l`: the credential caches
    KlistCaches,
    /// `klist -e -f`: the tickets of the default cache
    KlistDetails,
    /// `klist -k PATH`: a keytab file the API account can read
    KlistKeytab(&'a str),
    Kinit {
        principal: &'a str,
        password: &'a str,
    },
    KinitKeytab {
        principal: &'a str,
        keytab: &'a str,
    },
    KinitRenew,
    Kdestroy,
    /// `ntlm_auth --helper-protocol=squid-2.5-basic`: one `user password` line on standard input
    NtlmAuth {
        user: &'a str,
        password: &'a str,
    },
    Ldap(LdapSearch<'a>),
}

fn bad(what: &str) -> Error {
    Error::Validation(format!("not a valid {what}"))
}

fn plain(s: &str, what: &str) -> Result<()> {
    if s.is_empty() || s.len() > 256 || s.starts_with('-') || s.chars().any(|c| c.is_control()) {
        return Err(bad(what));
    }
    Ok(())
}

fn secret(s: &str, what: &str) -> Result<()> {
    if s.is_empty() || s.len() > 1024 || s.contains(['\0', '\n', '\r']) {
        return Err(bad(what));
    }
    Ok(())
}

fn sid(s: &str) -> Result<()> {
    let ok = s.len() <= 200
        && s.starts_with("S-1-")
        && s[2..]
            .split('-')
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    if ok {
        Ok(())
    } else {
        Err(bad("SID"))
    }
}

fn abs_path(s: &str, what: &str) -> Result<()> {
    plain(s, what)?;
    if !s.starts_with('/') {
        return Err(bad(what));
    }
    Ok(())
}

fn ldap_attr(s: &str) -> Result<()> {
    let ok = !s.is_empty()
        && s.len() <= 64
        && s.starts_with(|c: char| c.is_ascii_alphabetic())
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | ';'));
    if ok {
        Ok(())
    } else {
        Err(bad("LDAP attribute"))
    }
}

struct Plan {
    program: &'static str,
    args: Vec<String>,
    stdin: Option<String>,
    /// text to cut out of the answer
    secret: Option<String>,
}

fn plan(program: usize, args: &[&str]) -> Plan {
    Plan {
        program: PROGRAMS[program],
        args: args.iter().map(|s| s.to_string()).collect(),
        stdin: None,
        secret: None,
    }
}

const WBINFO: usize = 0;
const GETENT: usize = 1;
const KLIST: usize = 2;
const KINIT: usize = 3;
const KDESTROY: usize = 4;
const LDAPSEARCH: usize = 5;
const NET: usize = 6;
const NTLM_AUTH: usize = 7;

impl Query<'_> {
    fn plan(&self) -> Result<Plan> {
        Ok(match self {
            Query::WbUsers => plan(WBINFO, &["-u"]),
            Query::WbGroups => plan(WBINFO, &["-g"]),
            Query::WbUserGroups(u) => {
                plain(u, "user name")?;
                plan(WBINFO, &["--user-groups", u])
            }
            Query::WbNameToSid(n) => {
                plain(n, "name")?;
                plan(WBINFO, &["--name-to-sid", n])
            }
            Query::WbSidToName(s) => {
                sid(s)?;
                plan(WBINFO, &["--sid-to-name", s])
            }
            Query::WbSidToUid(s) => {
                sid(s)?;
                plan(WBINFO, &["-S", s])
            }
            Query::WbUidToSid(u) => plan(WBINFO, &["-U", &u.to_string()]),
            Query::WbCheckSecret => plan(WBINFO, &["--check-secret"]),
            Query::WbPing => plan(WBINFO, &["-p"]),
            Query::WbAllDomains => plan(WBINFO, &["--all-domains"]),
            Query::WbDcName(d) => {
                plain(d, "domain name")?;
                plan(WBINFO, &["--dsgetdcname", d])
            }
            Query::Getent(db, key) => {
                plain(key, "name")?;
                let db = match db {
                    Database::Passwd => "passwd",
                    Database::Group => "group",
                };
                plan(GETENT, &[db, key])
            }
            Query::NetAdsInfo => plan(NET, &["ads", "info"]),
            Query::KlistCaches => plan(KLIST, &["-l"]),
            Query::KlistDetails => plan(KLIST, &["-e", "-f"]),
            Query::KlistKeytab(p) => {
                abs_path(p, "keytab path")?;
                plan(KLIST, &["-k", p])
            }
            Query::Kinit {
                principal,
                password,
            } => {
                plain(principal, "principal")?;
                secret(password, "password")?;
                let mut p = plan(KINIT, &[principal]);
                p.stdin = Some(format!("{password}\n"));
                p.secret = Some(password.to_string());
                p
            }
            Query::KinitKeytab { principal, keytab } => {
                plain(principal, "principal")?;
                abs_path(keytab, "keytab path")?;
                plan(KINIT, &["-k", "-t", keytab, principal])
            }
            Query::KinitRenew => plan(KINIT, &["-R"]),
            Query::Kdestroy => plan(KDESTROY, &[]),
            Query::NtlmAuth { user, password } => {
                plain(user, "user name")?;
                if user.contains(char::is_whitespace) {
                    return Err(bad("user name"));
                }
                secret(password, "password")?;
                let mut p = plan(NTLM_AUTH, &["--helper-protocol=squid-2.5-basic"]);
                p.stdin = Some(format!("{user} {password}\n"));
                p.secret = Some(password.to_string());
                p
            }
            Query::Ldap(q) => q.plan()?,
        })
    }
}

impl LdapSearch<'_> {
    fn plan(&self) -> Result<Plan> {
        if !["ldap://", "ldaps://", "ldapi://"]
            .iter()
            .any(|p| self.uri.starts_with(p))
        {
            return Err(bad("LDAP URI"));
        }
        plain(self.uri, "LDAP URI")?;
        if !self.base.is_empty() {
            plain(self.base, "LDAP base")?;
        }
        let mut args: Vec<String> = vec!["-x".into(), "-LLL".into(), "-H".into(), self.uri.into()];
        args.push("-b".into());
        args.push(self.base.into());
        if self.scope_base {
            args.push("-s".into());
            args.push("base".into());
        }
        let mut stdin = None;
        let mut secret_text = None;
        if let Some(dn) = self.bind_dn {
            plain(dn, "bind DN")?;
            args.push("-D".into());
            args.push(dn.into());
            if let Some(pw) = self.bind_password {
                secret(pw, "bind password")?;
                // the password file is standard input: nothing of it is on a command line
                args.push("-y".into());
                args.push("/dev/stdin".into());
                stdin = Some(pw.to_string());
                secret_text = Some(pw.to_string());
            }
        }
        if self.use_tls {
            args.push("-ZZ".into());
        }
        if let Some(f) = self.filter {
            if !f.starts_with('(') || f.len() > 1024 || f.chars().any(|c| c.is_control()) {
                return Err(bad("LDAP filter"));
            }
            args.push(f.into());
        }
        for a in self.attributes {
            ldap_attr(a)?;
            args.push((*a).into());
        }
        Ok(Plan {
            program: PROGRAMS[LDAPSEARCH],
            args,
            stdin,
            secret: secret_text,
        })
    }
}

/// Ask one question under the API account.
pub(crate) async fn probe(q: Query<'_>) -> Result<Out> {
    run_in(None, q).await
}

/// [`probe`] with the programs taken from `tool_dir` (tests with fake tools).
pub(crate) async fn run_in(tool_dir: Option<&Path>, q: Query<'_>) -> Result<Out> {
    let p = q.plan()?;
    let program = match tool_dir {
        Some(d) => d.join(p.program).display().to_string(),
        None => p.program.to_string(),
    };
    // the one place this module starts a program
    let mut cmd = Command::new(&program);
    cmd.args(&p.args)
        .env_clear()
        .env("PATH", PATH)
        .env("LC_ALL", "C")
        .stdin(if p.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // the API account's own Kerberos and home settings
    for k in [
        "HOME",
        "KRB5CCNAME",
        "KRB5_CONFIG",
        "KRB5_KTNAME",
        "LDAPCONF",
    ] {
        if let Some(v) = std::env::var_os(k) {
            cmd.env(k, v);
        }
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| Error::Internal(format!("{} failed: {e}", p.program)))?;
    if let (Some(input), Some(mut si)) = (p.stdin.as_ref(), child.stdin.take()) {
        let data = input.clone().into_bytes();
        tokio::spawn(async move {
            let _ = si.write_all(&data).await;
        });
    }
    let out = tokio::time::timeout(Duration::from_secs(SECS), child.wait_with_output())
        .await
        .map_err(|_| Error::Internal(format!("{} did not finish within {SECS}s", p.program)))?
        .map_err(|e| Error::Internal(format!("{} failed: {e}", p.program)))?;
    let clean = |b: &[u8]| {
        let mut s = String::from_utf8_lossy(&b[..b.len().min(LIMIT)]).to_string();
        if let Some(pw) = &p.secret {
            s = s.replace(pw.as_str(), "***");
        }
        s
    };
    Ok(Out {
        ok: out.status.success(),
        stdout: clean(&out.stdout),
        stderr: clean(&out.stderr),
    })
}

/// A program on the `PATH` (no process is started).
pub(crate) fn which(name: &str) -> bool {
    if name.is_empty() || name.contains('/') {
        return false;
    }
    PATH.split(':').any(|d| {
        std::fs::metadata(Path::new(d).join(name))
            .map(|m| {
                use std::os::unix::fs::PermissionsExt;
                m.is_file() && m.permissions().mode() & 0o111 != 0
            })
            .unwrap_or(false)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A fake for every program: it records its argument list, its standard input and the environment it got.
    const FAKE: &str = r#"#!/bin/sh
D=${0%/*}
N=${0##*/}
echo "$N $*" >> "$D/log"
env >> "$D/envlog"
if [ -n "$HX_READ" ] || [ "$N" = kinit ] || [ "$N" = ntlm_auth ] || [ "$N" = ldapsearch ]; then
  if IFS= read -r l || [ -n "$l" ]; then echo "$l" >> "$D/stdin"; fi
fi
echo "answer for $N"
echo "seen secret-pass-1" >&2
"#;

    fn lab() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        for n in PROGRAMS {
            let p = d.path().join(n);
            std::fs::write(&p, FAKE).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        d
    }
    fn log(d: &tempfile::TempDir, f: &str) -> String {
        std::fs::read_to_string(d.path().join(f)).unwrap_or_default()
    }

    #[test]
    fn every_program_is_named_here_and_nowhere_else() {
        assert_eq!(
            PROGRAMS,
            [
                "wbinfo",
                "getent",
                "klist",
                "kinit",
                "kdestroy",
                "ldapsearch",
                "net",
                "ntlm_auth"
            ]
        );
        // no mutation: `net` is only asked `ads info`
        let p = Query::NetAdsInfo.plan().unwrap();
        assert_eq!(
            (p.program, p.args.as_slice()),
            ("net", &["ads".to_string(), "info".to_string()][..])
        );
    }

    #[tokio::test]
    async fn values_that_could_be_options_or_break_a_line_are_refused_and_no_tool_runs() {
        let d = lab();
        for q in [
            Query::WbUserGroups("-u"),
            Query::WbUserGroups(""),
            Query::WbUserGroups("a\nb"),
            Query::WbNameToSid("--debuglevel=10"),
            Query::WbSidToName("S-1-5-21-1; id"),
            Query::WbSidToName("-S"),
            Query::WbSidToUid("x"),
            Query::WbDcName("-x"),
            Query::Getent(Database::Passwd, "-s"),
            Query::Getent(Database::Group, ""),
            Query::KlistKeytab("relative"),
            Query::KlistKeytab("-k"),
            Query::Kinit {
                principal: "-V",
                password: "pw",
            },
            Query::Kinit {
                principal: "a@B",
                password: "pw\nx",
            },
            Query::Kinit {
                principal: "a@B",
                password: "",
            },
            Query::KinitKeytab {
                principal: "a@B",
                keytab: "-c",
            },
            Query::NtlmAuth {
                user: "a b",
                password: "pw",
            },
            Query::NtlmAuth {
                user: "a",
                password: "p\nw",
            },
        ] {
            let name = format!("{q:?}");
            assert!(run_in(Some(d.path()), q).await.is_err(), "{name}");
        }
        let base = LdapSearch {
            uri: "ldap://x",
            bind_dn: None,
            bind_password: None,
            use_tls: false,
            base: "dc=x",
            scope_base: false,
            filter: Some("(uid=a)"),
            attributes: &["cn"],
        };
        for bad in [
            LdapSearch {
                uri: "-H",
                ..base.clone()
            },
            LdapSearch {
                uri: "file:///etc/passwd",
                ..base.clone()
            },
            LdapSearch {
                base: "-b",
                ..base.clone()
            },
            LdapSearch {
                bind_dn: Some("-D"),
                ..base.clone()
            },
            LdapSearch {
                bind_dn: Some("cn=a"),
                bind_password: Some("a\nb"),
                ..base.clone()
            },
            LdapSearch {
                filter: Some("-x"),
                ..base.clone()
            },
            LdapSearch {
                filter: Some("(a=b)\n(c=d)"),
                ..base.clone()
            },
            LdapSearch {
                attributes: &["-w"],
                ..base.clone()
            },
            LdapSearch {
                attributes: &["cn secret"],
                ..base.clone()
            },
        ] {
            let name = format!("{bad:?}");
            assert!(
                run_in(Some(d.path()), Query::Ldap(bad)).await.is_err(),
                "{name}"
            );
        }
        assert_eq!(log(&d, "log"), "", "a refused question started a tool");
        // the good one runs
        assert!(run_in(Some(d.path()), Query::Ldap(base)).await.unwrap().ok);
        assert_eq!(
            log(&d, "log"),
            "ldapsearch -x -LLL -H ldap://x -b dc=x (uid=a) cn\n"
        );
    }

    #[tokio::test]
    async fn secrets_go_in_on_standard_input_and_are_cut_from_the_answer() {
        let d = lab();
        let pw = "secret-pass-1";
        let out = run_in(
            Some(d.path()),
            Query::Kinit {
                principal: "admin@EXAMPLE.COM",
                password: pw,
            },
        )
        .await
        .unwrap();
        assert_eq!(log(&d, "log"), "kinit admin@EXAMPLE.COM\n");
        assert_eq!(log(&d, "stdin"), format!("{pw}\n"));
        assert!(!log(&d, "log").contains(pw) && !log(&d, "envlog").contains(pw));
        assert!(!out.stderr.contains(pw) && out.stderr.contains("seen ***"));
        std::fs::remove_file(d.path().join("log")).unwrap();
        std::fs::remove_file(d.path().join("stdin")).unwrap();
        run_in(
            Some(d.path()),
            Query::Ldap(LdapSearch {
                uri: "ldaps://dc.example.com",
                bind_dn: Some("cn=admin,dc=example,dc=com"),
                bind_password: Some(pw),
                use_tls: true,
                base: "dc=example,dc=com",
                scope_base: true,
                filter: None,
                attributes: &[],
            }),
        )
        .await
        .unwrap();
        assert!(!log(&d, "log").contains(pw), "{}", log(&d, "log"));
        assert!(log(&d, "log").contains("-y /dev/stdin"));
        assert_eq!(log(&d, "stdin"), format!("{pw}\n"));
        std::fs::remove_file(d.path().join("log")).unwrap();
        run_in(
            Some(d.path()),
            Query::NtlmAuth {
                user: "DOM\\u",
                password: pw,
            },
        )
        .await
        .unwrap();
        assert_eq!(
            log(&d, "log"),
            "ntlm_auth --helper-protocol=squid-2.5-basic\n"
        );
        assert!(!log(&d, "envlog").contains(pw));
    }

    #[test]
    fn which_finds_programs_without_starting_one() {
        assert!(which("sh"));
        assert!(!which("no-such-program-hx"));
        assert!(!which("../bin/sh"));
        assert!(!which(""));
    }
}
