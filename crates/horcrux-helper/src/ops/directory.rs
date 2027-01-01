//! Active Directory join and leave (`net ads join`, `net ads leave`); the machine-account verbs and the keytabs are in `keytab.rs`.
//!
//! Who: the domain must be listed in the policy (`directory_domains`, empty = refused); leave only while the host is joined.
//! What: one fixed command line, `net ads join -U USER DOMAIN`, all three typed (a DNS name, an account name and a password that
//! cannot be an option or a `key=value` argument). The password reaches `net` on standard input; it is never in the argument list or
//! the environment, nothing is written to disk, and it is cut out of whatever `net` says back. Runtime and output are bounded.
use super::{own, Ctx, OpError, OpResult};
use crate::proto::{DirectoryDomain, DirectoryOu, DirectoryPassword, DirectoryUser};
use std::io::{Read, Write};
use std::process::{Command, Stdio};

const JOIN_SECS: u64 = 120;
const MAX_READ: u64 = 1 << 20;

pub(super) fn listed(ctx: &Ctx, domain: &str) -> bool {
    ctx.policy
        .directory_domains
        .iter()
        .any(|d| d.eq_ignore_ascii_case(domain))
}

pub fn join(
    ctx: &Ctx,
    domain: &DirectoryDomain,
    user: &DirectoryUser,
    password: &DirectoryPassword,
    computer_ou: Option<&DirectoryOu>,
    no_dns_updates: bool,
) -> OpResult {
    join_with(
        ctx,
        domain,
        user,
        password,
        computer_ou,
        no_dns_updates,
        JOIN_SECS,
    )
}

/// [`join`] with its own bound (tests shorten it).
pub fn join_within(
    ctx: &Ctx,
    domain: &DirectoryDomain,
    user: &DirectoryUser,
    password: &DirectoryPassword,
    secs: u64,
) -> OpResult {
    join_with(ctx, domain, user, password, None, false, secs)
}

fn join_with(
    ctx: &Ctx,
    domain: &DirectoryDomain,
    user: &DirectoryUser,
    password: &DirectoryPassword,
    computer_ou: Option<&DirectoryOu>,
    no_dns_updates: bool,
    secs: u64,
) -> OpResult {
    if ctx.enforce && !listed(ctx, domain.as_str()) {
        return Err(OpError::refused(
            "domain absent from directory_domains policy",
        ));
    }
    let tool = own::san_tool(ctx, "net");
    let mut args = vec!["ads", "join", "-U", user.as_str(), domain.as_str()];
    let ou = computer_ou.map(|o| format!("createcomputer={}", o.as_str()));
    if let Some(ou) = &ou {
        args.push(ou);
    }
    if no_dns_updates {
        args.push("--no-dns-updates");
    }
    let raw = run_with_stdin(
        &tool,
        &args,
        format!("{}\n", password.expose()).as_bytes(),
        password.expose(),
        secs,
    )?;
    Ok(raw.json())
}

pub fn leave(ctx: &Ctx) -> OpResult {
    if ctx.enforce && ctx.policy.directory_domains.is_empty() {
        return Err(OpError::refused("directory_domains policy is empty"));
    }
    let tool = own::san_tool(ctx, "net");
    if !own::run_raw(&tool, &["ads", "testjoin"], 30)?.ok {
        return Err(OpError::refused("this host is not joined to a domain"));
    }
    Ok(own::run_raw(&tool, &["ads", "leave"], JOIN_SECS as u32)?.json())
}

/// Run `tool args` with `input` on standard input under a deadline, a fixed environment and bounded output. `secret` is removed
/// from the text handed back.
pub(super) fn run_with_stdin(
    tool: &[String],
    args: &[&str],
    input: &[u8],
    secret: &str,
    secs: u64,
) -> Result<own::Raw, OpError> {
    use std::os::unix::process::CommandExt;
    // own process group: on the deadline the whole group is killed, so a grandchild (a Kerberos helper, a hung child of `net`)
    // cannot keep the output pipes open and hold this request past its bound
    let mut child = Command::new(&tool[0])
        .args(&tool[1..])
        .args(args)
        .env_clear()
        .env("PATH", own::tool_path())
        .env("LC_ALL", "C")
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| OpError::failed(format!("{}: {e}", tool[0])))?;
    let mut stdin = child.stdin.take().expect("piped");
    let data = input.to_vec();
    let w = std::thread::spawn(move || {
        let _ = stdin.write_all(&data);
    });
    let mut so = child.stdout.take().expect("piped");
    let mut se = child.stderr.take().expect("piped");
    let t1 = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = so.by_ref().take(MAX_READ).read_to_end(&mut b);
        b
    });
    let t2 = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = se.by_ref().take(MAX_READ).read_to_end(&mut b);
        b
    });
    let end = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if std::time::Instant::now() < end => {
                std::thread::sleep(std::time::Duration::from_millis(20))
            }
            Ok(None) => {
                let _ = nix::sys::signal::killpg(
                    nix::unistd::Pid::from_raw(child.id() as i32),
                    nix::sys::signal::Signal::SIGKILL,
                );
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Err(e) => return Err(OpError::failed(format!("{}: {e}", tool[0]))),
        }
    };
    let _ = w.join();
    let (out, err) = (t1.join().unwrap_or_default(), t2.join().unwrap_or_default());
    let clean = |b: &[u8]| {
        let mut s = String::from_utf8_lossy(b).to_string();
        if !secret.is_empty() {
            s = s.replace(secret, "***");
        }
        if s.len() > own::MAX_OUT {
            let mut c = own::MAX_OUT;
            while !s.is_char_boundary(c) {
                c -= 1;
            }
            s.truncate(c);
        }
        s
    };
    match status {
        Some(s) => Ok(own::Raw {
            ok: s.success(),
            stdout: clean(&out),
            stderr: clean(&err),
        }),
        None => Err(OpError::failed(format!(
            "{} did not finish within {secs}s",
            tool[0]
        ))),
    }
}
