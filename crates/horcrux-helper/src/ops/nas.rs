//! NAS accounts (`nas_user`) and paths (`path_acl`).
//!
//! Accounts: the helper only touches an account that is a member of the group `horcrux-nas` and has a uid at or above the policy's
//! `nas.id_min`, and a group whose gid is at or above it. Every account it creates joins `horcrux-nas`. The names are typed
//! (`NasName`: no leading `-`, no `:`), so no request can make `useradd` or `usermod` read a name as an option or a second field.
//! Passwords go to `chpasswd` and `smbpasswd` on standard input; they are cut out of whatever a tool says back.
//!
//! Paths: only below one of the policy's `nas.roots` (never `/`, `/etc`, `/var/lib/horcrux`). The path is opened without following a
//! link anywhere on the way (`openat2` with `RESOLVE_NO_SYMLINKS`), owner and mode are set with `fchown` / `fchmod` on that handle
//! (no `chown` or `chmod` process, no path that a NAS user could swap for a link between the check and the use), a recursive change
//! walks with handles relative to the directory, and `setfacl` is given the handle as `/proc/self/fd/N`.
use super::{own, Ctx, OpError, OpResult};
use crate::proto::{AclChange, NasName, NasOwner, NasPassword, NasUserAct};
use std::io::{Read, Write};
use std::os::unix::io::{AsRawFd, FromRawFd, RawFd};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const NAS_GROUP: &str = "horcrux-nas";
/// Accounts and groups below the NAS id range that a NAS share may still belong to (the web server, the FTP server, `nobody`).
const SERVICE_NAMES: [&str; 8] = [
    "nobody", "nogroup", "users", "nginx", "www-data", "ftp", "proftpd", "rsync",
];
const TOOL_SECS: u64 = 60;
const MAX_READ: u64 = 1 << 20;

// -------------------------------------------------------------------------------------------------------------------------------
// The account databases
// -------------------------------------------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(super) struct Pw {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    pub home: String,
}
#[derive(Debug, Clone)]
pub(super) struct Gr {
    pub name: String,
    pub gid: u32,
    pub members: Vec<String>,
}

/// `path` below the tree the operations work in (`/` in production, a directory in tests).
pub(super) fn below(ctx: &Ctx, path: &str) -> PathBuf {
    ctx.store.root.join(path.trim_start_matches('/'))
}

fn passwd(ctx: &Ctx) -> Vec<Pw> {
    std::fs::read_to_string(below(ctx, "/etc/passwd"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split(':').collect();
            if f.len() < 6 {
                return None;
            }
            Some(Pw {
                name: f[0].to_string(),
                uid: f[2].parse().ok()?,
                gid: f[3].parse().ok()?,
                home: f[5].to_string(),
            })
        })
        .collect()
}

fn groups(ctx: &Ctx) -> Vec<Gr> {
    std::fs::read_to_string(below(ctx, "/etc/group"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split(':').collect();
            if f.len() < 3 {
                return None;
            }
            Some(Gr {
                name: f[0].to_string(),
                gid: f[2].parse().ok()?,
                members: f
                    .get(3)
                    .map(|m| {
                        m.split(',')
                            .filter(|s| !s.is_empty())
                            .map(String::from)
                            .collect()
                    })
                    .unwrap_or_default(),
            })
        })
        .collect()
}

fn id_min(ctx: &Ctx) -> u32 {
    ctx.policy.nas.id_min
}

/// The account must exist, have a NAS uid and be in `horcrux-nas`.
fn managed_user(ctx: &Ctx, name: &NasName) -> Result<Pw, OpError> {
    let pw = passwd(ctx)
        .into_iter()
        .find(|p| p.name == name.as_str())
        .ok_or_else(|| OpError::failed(format!("no account {}", name.as_str())))?;
    if ctx.enforce {
        let member = groups(ctx)
            .iter()
            .any(|g| g.name == NAS_GROUP && g.members.iter().any(|m| m == name.as_str()));
        if pw.uid < id_min(ctx) || !member {
            return Err(OpError::refused(
                "not a NAS account (no uid in the NAS range, or not in the group horcrux-nas)",
            ));
        }
    }
    Ok(pw)
}

/// A group the NAS may change: gid in the NAS range.
fn managed_group(ctx: &Ctx, name: &NasName) -> Result<Gr, OpError> {
    let g = groups(ctx)
        .into_iter()
        .find(|g| g.name == name.as_str())
        .ok_or_else(|| OpError::failed(format!("no group {}", name.as_str())))?;
    if ctx.enforce && g.gid < id_min(ctx) {
        return Err(OpError::refused(
            "not a NAS group (gid below the NAS range)",
        ));
    }
    Ok(g)
}

/// A group an account may be given as its primary or a further group: a NAS group, or one of the service groups.
fn usable_group(ctx: &Ctx, name: &NasName) -> Result<(), OpError> {
    if !ctx.enforce || SERVICE_NAMES.contains(&name.as_str()) {
        return Ok(());
    }
    managed_group(ctx, name).map(|_| ())
}

fn need_accounts(ctx: &Ctx) -> Result<(), OpError> {
    if ctx.enforce && !ctx.policy.nas.accounts {
        return Err(OpError::refused("nas.accounts is off in the policy"));
    }
    Ok(())
}

// -------------------------------------------------------------------------------------------------------------------------------
// Running a tool
// -------------------------------------------------------------------------------------------------------------------------------

/// One tool, a fixed environment, input on standard input, descriptors the tool inherits, a deadline and bounded output. `secret` is
/// cut out of the text handed back. The tool runs in its own process group: on the deadline the whole group is killed.
pub(super) fn run_tool(
    tool: &[String],
    args: &[String],
    input: Option<&[u8]>,
    secret: Option<&str>,
    keep_fds: &[RawFd],
    secs: u64,
) -> Result<own::Raw, OpError> {
    use std::os::unix::process::CommandExt;
    let mut c = Command::new(&tool[0]);
    c.args(&tool[1..])
        .args(args)
        .env_clear()
        .env("PATH", own::tool_path())
        .env("LC_ALL", "C")
        .process_group(0)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if !keep_fds.is_empty() {
        let fds = keep_fds.to_vec();
        // SAFETY: only async-signal-safe calls (fcntl) between fork and exec
        unsafe {
            c.pre_exec(move || {
                for fd in &fds {
                    nix::libc::fcntl(*fd, nix::libc::F_SETFD, 0);
                }
                Ok(())
            });
        }
    }
    let mut child = c
        .spawn()
        .map_err(|e| OpError::failed(format!("{}: {e}", tool[0])))?;
    let writer = input.map(|data| {
        let mut stdin = child.stdin.take().expect("piped");
        let data = data.to_vec();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&data);
        })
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
                std::thread::sleep(std::time::Duration::from_millis(10))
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
    if let Some(w) = writer {
        let _ = w.join();
    }
    let (out, err) = (t1.join().unwrap_or_default(), t2.join().unwrap_or_default());
    let clean = |b: &[u8]| {
        let mut s = String::from_utf8_lossy(b).to_string();
        if let Some(sec) = secret.filter(|s| !s.is_empty()) {
            s = s.replace(sec, "***");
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

fn tool(ctx: &Ctx, name: &str, args: &[&str]) -> Result<own::Raw, OpError> {
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    run_tool(&own::san_tool(ctx, name), &args, None, None, &[], TOOL_SECS)
}

fn tool_in(
    ctx: &Ctx,
    name: &str,
    args: &[&str],
    input: &str,
    secret: &str,
) -> Result<own::Raw, OpError> {
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    run_tool(
        &own::san_tool(ctx, name),
        &args,
        Some(input.as_bytes()),
        Some(secret),
        &[],
        TOOL_SECS,
    )
}

fn ok_or_fail(name: &str, r: own::Raw) -> OpResult {
    if r.ok {
        Ok(r.json())
    } else {
        Err(OpError::failed(format!(
            "{name} failed: {}",
            r.stderr.trim().chars().take(400).collect::<String>()
        )))
    }
}

// -------------------------------------------------------------------------------------------------------------------------------
// nas_user
// -------------------------------------------------------------------------------------------------------------------------------

pub fn user(ctx: &Ctx, act: &NasUserAct) -> OpResult {
    need_accounts(ctx)?;
    match act {
        NasUserAct::UserAdd {
            name,
            uid,
            group,
            groups: more,
            home,
            shell,
            comment,
        } => {
            if ctx.enforce && *uid < id_min(ctx) {
                return Err(OpError::refused("uid below the NAS range"));
            }
            usable_group(ctx, group)?;
            for g in more {
                usable_group(ctx, g)?;
            }
            if let Some(h) = home {
                home_ok(ctx, h.as_path())?;
            }
            if let Some(existing) = passwd(ctx).into_iter().find(|p| p.name == name.as_str()) {
                // an account that is there already is answered, never changed, and only when it is the NAS's own
                managed_user(ctx, name)?;
                return Ok(serde_json::json!({"ok": true, "exists": true, "uid": existing.uid}));
            }
            if passwd(ctx).iter().any(|p| p.uid == *uid) {
                return Err(OpError::failed(format!("uid {uid} is in use")));
            }
            ensure_nas_group(ctx)?;
            let mut all: Vec<&str> = more.iter().map(|g| g.as_str()).collect();
            if ctx.enforce {
                all.push(NAS_GROUP);
            }
            let mut a: Vec<String> = vec![
                "-u".into(),
                uid.to_string(),
                "-g".into(),
                group.as_str().into(),
            ];
            if !all.is_empty() {
                a.push("-G".into());
                a.push(all.join(","));
            }
            match home {
                Some(h) => a.extend(["-d".into(), h.as_str().into(), "-m".into()]),
                // no home asked for: none is created (a NAS account owns shares, not a home below /home)
                None => a.push("-M".into()),
            }
            a.extend([
                "-s".into(),
                shell
                    .as_ref()
                    .map_or("/sbin/nologin", |s| s.as_str())
                    .into(),
            ]);
            if let Some(c) = comment {
                a.extend(["-c".into(), c.as_str().into()]);
            }
            a.push(name.as_str().into());
            let r = run_tool(
                &own::san_tool(ctx, "useradd"),
                &a,
                None,
                None,
                &[],
                TOOL_SECS,
            )?;
            ok_or_fail("useradd", r)
        }
        NasUserAct::UserUpdate {
            name,
            group,
            groups: more,
            home,
            shell,
            comment,
        } => {
            managed_user(ctx, name)?;
            usable_group(ctx, group)?;
            for g in more {
                usable_group(ctx, g)?;
            }
            if let Some(h) = home {
                home_ok(ctx, h.as_path())?;
            }
            let mut a: Vec<String> = vec!["-g".into(), group.as_str().into()];
            if !more.is_empty() {
                let mut all: Vec<&str> = more.iter().map(|g| g.as_str()).collect();
                if ctx.enforce {
                    all.push(NAS_GROUP);
                }
                a.extend(["-G".into(), all.join(",")]);
            }
            if let Some(h) = home {
                a.extend(["-d".into(), h.as_str().into()]);
            }
            if let Some(s) = shell {
                a.extend(["-s".into(), s.as_str().into()]);
            }
            if let Some(c) = comment {
                a.extend(["-c".into(), c.as_str().into()]);
            }
            a.push(name.as_str().into());
            let r = run_tool(
                &own::san_tool(ctx, "usermod"),
                &a,
                None,
                None,
                &[],
                TOOL_SECS,
            )?;
            ok_or_fail("usermod", r)
        }
        NasUserAct::UserRemove { name, smb } => {
            let Some(pw) = passwd(ctx).into_iter().find(|p| p.name == name.as_str()) else {
                // removing what is not there is done
                return Ok(serde_json::json!({"ok": true, "absent": true}));
            };
            managed_user(ctx, name)?;
            if *smb {
                let _ = tool(ctx, "smbpasswd", &["-x", name.as_str()]);
            }
            // the home goes with the account only when it lies in the NAS's own tree
            let remove_home = !ctx.enforce || below_roots(ctx, Path::new(&pw.home)).is_ok();
            let mut a = vec![];
            if remove_home {
                a.push("-r");
            }
            a.push(name.as_str());
            ok_or_fail("userdel", tool(ctx, "userdel", &a)?)
        }
        NasUserAct::UserLock { name, lock, smb } => {
            managed_user(ctx, name)?;
            let r = tool(
                ctx,
                "usermod",
                &[if *lock { "-L" } else { "-U" }, name.as_str()],
            )?;
            let out = ok_or_fail("usermod", r)?;
            if *smb {
                let _ = tool(
                    ctx,
                    "smbpasswd",
                    &[if *lock { "-d" } else { "-e" }, name.as_str()],
                );
            }
            Ok(out)
        }
        NasUserAct::SetPassword {
            name,
            password,
            unix,
            smb,
        } => {
            managed_user(ctx, name)?;
            set_password(ctx, name, password, *unix, *smb)
        }
        NasUserAct::SmbAdd { name } => {
            managed_user(ctx, name)?;
            ok_or_fail(
                "smbpasswd",
                tool(ctx, "smbpasswd", &["-a", "-n", name.as_str()])?,
            )
        }
        NasUserAct::SmbSwitch { name, enable } => {
            managed_user(ctx, name)?;
            let f = if *enable { "-e" } else { "-d" };
            ok_or_fail("smbpasswd", tool(ctx, "smbpasswd", &[f, name.as_str()])?)
        }
        NasUserAct::SmbDelete { name } => {
            managed_user(ctx, name)?;
            ok_or_fail("smbpasswd", tool(ctx, "smbpasswd", &["-x", name.as_str()])?)
        }
        NasUserAct::SmbQuery { name } => match name {
            Some(n) => {
                managed_user(ctx, n)?;
                Ok(tool(ctx, "pdbedit", &["-L", "-u", n.as_str()])?.json())
            }
            None => Ok(tool(ctx, "pdbedit", &["-L", "-v"])?.json()),
        },
        NasUserAct::GroupAdd { name, gid, members } => group_add(ctx, name, *gid, members),
        NasUserAct::GroupRemove { name } => {
            if !groups(ctx).iter().any(|g| g.name == name.as_str()) {
                return Ok(serde_json::json!({"ok": true, "absent": true}));
            }
            managed_group(ctx, name)?;
            ok_or_fail("groupdel", tool(ctx, "groupdel", &[name.as_str()])?)
        }
        NasUserAct::GroupMember { group, user, add } => {
            managed_user(ctx, user)?;
            managed_group(ctx, group)?;
            let r = if *add {
                tool(ctx, "usermod", &["-aG", group.as_str(), user.as_str()])?
            } else {
                tool(ctx, "gpasswd", &["-d", user.as_str(), group.as_str()])?
            };
            ok_or_fail(if *add { "usermod" } else { "gpasswd" }, r)
        }
        NasUserAct::SshKeys { name, keys } => {
            let pw = managed_user(ctx, name)?;
            ssh_keys(ctx, &pw, keys.iter().map(|k| k.as_str()).collect())
        }
    }
}

fn ensure_nas_group(ctx: &Ctx) -> Result<(), OpError> {
    if groups(ctx).iter().any(|g| g.name == NAS_GROUP) {
        return Ok(());
    }
    ok_or_fail("groupadd", tool(ctx, "groupadd", &["-r", NAS_GROUP])?).map(|_| ())
}

fn set_password(
    ctx: &Ctx,
    name: &NasName,
    password: &NasPassword,
    unix: bool,
    smb: bool,
) -> OpResult {
    let pw = password.expose();
    if unix {
        let r = tool_in(
            ctx,
            "chpasswd",
            &[],
            &format!("{}:{pw}\n", name.as_str()),
            pw,
        )?;
        ok_or_fail("chpasswd", r)?;
    }
    if smb {
        let r = tool_in(
            ctx,
            "smbpasswd",
            &["-a", "-s", name.as_str()],
            &format!("{pw}\n{pw}\n"),
            pw,
        )?;
        ok_or_fail("smbpasswd", r)?;
    }
    Ok(serde_json::json!({"ok": true}))
}

fn group_add(ctx: &Ctx, name: &NasName, gid: Option<u32>, members: &[NasName]) -> OpResult {
    if name.as_str() == NAS_GROUP || name.as_str().starts_with("horcrux-") {
        return Err(OpError::refused(
            "that group name belongs to Horcrux itself",
        ));
    }
    let all = groups(ctx);
    if let Some(g) = all.iter().find(|g| g.name == name.as_str()) {
        managed_group(ctx, name)?;
        for m in members {
            let _ = group_member(ctx, name, m);
        }
        return Ok(serde_json::json!({"ok": true, "exists": true, "gid": g.gid}));
    }
    let want = match gid {
        Some(g) => {
            if ctx.enforce && g < id_min(ctx) {
                return Err(OpError::refused("gid below the NAS range"));
            }
            Some(g)
        }
        // the daemon places a new group in the NAS range itself: a group below it could not be changed again
        None if ctx.enforce => Some(
            all.iter()
                .map(|g| g.gid)
                .filter(|g| *g >= id_min(ctx) && *g < 60000)
                .max()
                .map_or(id_min(ctx), |m| m + 1),
        ),
        None => None,
    };
    let mut a: Vec<String> = vec![];
    if let Some(g) = want {
        a.extend(["-g".into(), g.to_string()]);
    }
    a.push(name.as_str().into());
    let r = run_tool(
        &own::san_tool(ctx, "groupadd"),
        &a,
        None,
        None,
        &[],
        TOOL_SECS,
    )?;
    let out = ok_or_fail("groupadd", r)?;
    for m in members {
        let _ = group_member(ctx, name, m);
    }
    Ok(out)
}

fn group_member(ctx: &Ctx, group: &NasName, user: &NasName) -> Result<(), OpError> {
    managed_user(ctx, user)?;
    ok_or_fail(
        "usermod",
        tool(ctx, "usermod", &["-aG", group.as_str(), user.as_str()])?,
    )
    .map(|_| ())
}

// -------------------------------------------------------------------------------------------------------------------------------
// Paths
// -------------------------------------------------------------------------------------------------------------------------------

/// `path` lies below a NAS root. A path that is, contains or lies in `/`, `/etc`, `/var/lib/horcrux` (and the other places a NAS has no
/// business in) is refused even if a root were listed there. Returns the root it lies below.
pub(super) fn below_roots(ctx: &Ctx, path: &Path) -> Result<PathBuf, OpError> {
    crate::paths::plain(path).map_err(OpError::refused)?;
    for f in crate::nas_policy::FORBIDDEN_ROOTS {
        let f = Path::new(f);
        if path == f || f.starts_with(path) || (f != Path::new("/") && path.starts_with(f)) {
            return Err(OpError::refused(format!(
                "{} is, contains or lies in {}",
                path.display(),
                f.display()
            )));
        }
    }
    ctx.policy
        .nas
        .roots
        .iter()
        .find(|r| path.starts_with(r))
        .cloned()
        .ok_or_else(|| OpError::refused("path is not below a NAS root (nas.roots)"))
}

fn home_ok(ctx: &Ctx, home: &Path) -> Result<(), OpError> {
    if !ctx.enforce {
        return Ok(());
    }
    below_roots(ctx, home).map(|_| ())
}

/// A name or a number as an id: a number is taken as it is, a name is looked up in `passwd` or `group`.
fn resolve_id(ctx: &Ctx, who: &NasOwner, group: bool) -> Result<u32, OpError> {
    let s = who.as_str();
    let id = match s.parse::<u32>() {
        Ok(n) => n,
        Err(_) if group => groups(ctx)
            .iter()
            .find(|g| g.name == s)
            .map(|g| g.gid)
            .ok_or_else(|| OpError::failed(format!("no group {s}")))?,
        Err(_) => passwd(ctx)
            .iter()
            .find(|p| p.name == s)
            .map(|p| p.uid)
            .ok_or_else(|| OpError::failed(format!("no account {s}")))?,
    };
    if ctx.enforce {
        let service = s.parse::<u32>().is_err() && SERVICE_NAMES.contains(&s);
        if !(id >= id_min(ctx) || service) || id == u32::MAX {
            return Err(OpError::refused(
                "owner or group is not a NAS account or group (id below the NAS range)",
            ));
        }
    }
    Ok(id)
}

const O_READ: i32 = nix::libc::O_RDONLY | nix::libc::O_NONBLOCK | nix::libc::O_NOCTTY;

pub fn path_acl(
    ctx: &Ctx,
    path: &Path,
    owner: Option<&NasOwner>,
    group: Option<&NasOwner>,
    mode: Option<u32>,
    recursive: bool,
    acl: Option<&AclChange>,
) -> OpResult {
    if ctx.enforce {
        below_roots(ctx, path)?;
        if let Some(AclChange::CopyFrom { src }) = acl {
            below_roots(ctx, src.as_path())?;
        }
    }
    if let Some(m) = mode {
        if m > 0o7777 || m & 0o6000 != 0 {
            return Err(OpError::refused("mode with a setuid or setgid bit"));
        }
    }
    let uid = owner.map(|o| resolve_id(ctx, o, false)).transpose()?;
    let gid = group.map(|g| resolve_id(ctx, g, true)).transpose()?;
    let target = below(ctx, path.to_str().unwrap_or("/"));
    let f = own::open_nosym(&target, O_READ, 0).map_err(|e| {
        OpError::failed(format!("{}: {e} (links are not followed)", path.display()))
    })?;
    let st = nix::sys::stat::fstat(f.as_raw_fd()).map_err(|e| OpError::failed(e.to_string()))?;
    let kind = st.st_mode & nix::libc::S_IFMT;
    if kind != nix::libc::S_IFREG && kind != nix::libc::S_IFDIR {
        return Err(OpError::refused("not a regular file or directory"));
    }
    let is_dir = kind == nix::libc::S_IFDIR;
    let mut changed = 0u64;
    if uid.is_some() || gid.is_some() || mode.is_some() {
        apply(f.as_raw_fd(), uid, gid, mode)?;
        changed += 1;
        if recursive && is_dir {
            changed += walk(f.as_raw_fd(), uid, gid, mode, 0)?;
        }
    }
    if let Some(a) = acl {
        run_acl(ctx, &f, a, recursive && is_dir)?;
    }
    Ok(serde_json::json!({"ok": true, "changed": changed}))
}

fn apply(fd: RawFd, uid: Option<u32>, gid: Option<u32>, mode: Option<u32>) -> Result<(), OpError> {
    if uid.is_some() || gid.is_some() {
        nix::unistd::fchown(
            fd,
            uid.map(nix::unistd::Uid::from_raw),
            gid.map(nix::unistd::Gid::from_raw),
        )
        .map_err(|e| OpError::failed(format!("chown: {e}")))?;
    }
    if let Some(m) = mode {
        nix::sys::stat::fchmod(fd, nix::sys::stat::Mode::from_bits_truncate(m))
            .map_err(|e| OpError::failed(format!("chmod: {e}")))?;
    }
    Ok(())
}

const MAX_DEPTH: u32 = 128;
const MAX_ENTRIES: u64 = 20_000_000;

/// Every entry below the directory, by handles relative to it. Links are never followed (they are skipped: `chown -R` of this
/// kind changes what a link points at only through the link itself, which a swap could aim anywhere). Other file types are skipped.
fn walk(
    dir: RawFd,
    uid: Option<u32>,
    gid: Option<u32>,
    mode: Option<u32>,
    depth: u32,
) -> Result<u64, OpError> {
    if depth > MAX_DEPTH {
        return Err(OpError::failed("directory tree too deep"));
    }
    let mut names: Vec<std::ffi::CString> = vec![];
    for e in std::fs::read_dir(format!("/proc/self/fd/{dir}"))
        .map_err(|e| OpError::failed(e.to_string()))?
    {
        let e = e.map_err(|e| OpError::failed(e.to_string()))?;
        use std::os::unix::ffi::OsStrExt;
        if let Ok(c) = std::ffi::CString::new(e.file_name().as_bytes()) {
            names.push(c);
        }
    }
    let mut n = 0u64;
    for name in names {
        let kind = match nix::sys::stat::fstatat(
            Some(dir),
            name.as_c_str(),
            nix::fcntl::AtFlags::AT_SYMLINK_NOFOLLOW,
        ) {
            Ok(s) => s.st_mode & nix::libc::S_IFMT,
            Err(_) => continue,
        };
        let flags = match kind {
            nix::libc::S_IFDIR => O_READ | nix::libc::O_DIRECTORY,
            nix::libc::S_IFREG => O_READ,
            _ => continue,
        } | nix::libc::O_NOFOLLOW
            | nix::libc::O_CLOEXEC;
        // SAFETY: openat with a NUL-terminated name relative to a descriptor this function holds
        let fd = unsafe { nix::libc::openat(dir, name.as_ptr(), flags) };
        if fd < 0 {
            continue; // gone or swapped for a link since the listing: skipped
        }
        // SAFETY: a new descriptor nothing else owns
        let f = unsafe { std::fs::File::from_raw_fd(fd) };
        let now = nix::sys::stat::fstat(fd).map(|s| s.st_mode & nix::libc::S_IFMT);
        if now != Ok(kind) {
            continue;
        }
        apply(fd, uid, gid, mode)?;
        n += 1;
        if n > MAX_ENTRIES {
            return Err(OpError::failed("too many entries"));
        }
        if kind == nix::libc::S_IFDIR {
            n += walk(fd, uid, gid, mode, depth + 1)?;
        }
        drop(f);
    }
    Ok(n)
}

fn run_acl(
    ctx: &Ctx,
    handle: &std::fs::File,
    acl: &AclChange,
    recursive: bool,
) -> Result<(), OpError> {
    let fd = handle.as_raw_fd();
    let via = format!("/proc/self/fd/{fd}");
    let secs = if recursive { 3600 } else { TOOL_SECS };
    let run = |name: &str, a: Vec<String>, input: Option<&[u8]>, keep: &[RawFd]| {
        let r = run_tool(&own::san_tool(ctx, name), &a, input, None, keep, secs)?;
        ok_or_fail(name, r).map(|_| ())
    };
    let rec = |mut a: Vec<String>| {
        if recursive {
            a.insert(0, "-R".into());
        }
        a
    };
    match acl {
        AclChange::Modify { spec } => run(
            "setfacl",
            rec(vec!["-m".into(), spec.as_str().into(), via]),
            None,
            &[fd],
        ),
        AclChange::RemoveAll {} => run("setfacl", rec(vec!["-b".into(), via]), None, &[fd]),
        AclChange::RemoveEntry { group, name } => run(
            "setfacl",
            vec![
                "-x".into(),
                format!(
                    "{}:{}",
                    if *group { "group" } else { "user" },
                    name.as_str()
                ),
                via,
            ],
            None,
            &[fd],
        ),
        AclChange::CopyFrom { src } => {
            let s = own::open_nosym(&below(ctx, src.as_str()), O_READ, 0)
                .map_err(|e| OpError::failed(format!("{}: {e}", src.as_str())))?;
            let sfd = s.as_raw_fd();
            let got = run_tool(
                &own::san_tool(ctx, "getfacl"),
                &[
                    "--omit-header".into(),
                    "--absolute-names".into(),
                    format!("/proc/self/fd/{sfd}"),
                ],
                None,
                None,
                &[sfd],
                TOOL_SECS,
            )?;
            if !got.ok {
                return Err(OpError::failed("could not read the source ACL"));
            }
            run(
                "setfacl",
                vec!["--set-file=-".into(), via],
                Some(got.stdout.as_bytes()),
                &[fd],
            )
        }
        AclChange::Nfs4Add { spec } => run(
            "nfs4_setfacl",
            vec!["-a".into(), spec.as_str().into(), via],
            None,
            &[fd],
        ),
        AclChange::Nfs4Reset {} => run(
            "nfs4_setfacl",
            vec!["-s".into(), "A::OWNER@:rwatTnNcCoy".into(), via],
            None,
            &[fd],
        ),
    }
}

/// `~/.ssh/authorized_keys` of an account, made with handles relative to its home (the account can rearrange its own home, so no
/// path is followed: a link for `.ssh` or the file is refused).
fn ssh_keys(ctx: &Ctx, pw: &Pw, keys: Vec<&str>) -> OpResult {
    if ctx.enforce {
        below_roots(ctx, Path::new(&pw.home))?;
    }
    let home = own::open_nosym(
        &below(ctx, &pw.home),
        nix::libc::O_RDONLY | nix::libc::O_DIRECTORY,
        0,
    )
    .map_err(|e| OpError::failed(format!("home: {e}")))?;
    let h = home.as_raw_fd();
    let cs = |n: &str| std::ffi::CString::new(n.as_bytes()).expect("no NUL");
    let open_at = |dir: RawFd, n: &str, fl: i32, mode: u32| -> Result<std::fs::File, OpError> {
        let c = cs(n);
        // SAFETY: openat with a NUL-terminated name relative to a descriptor held here
        let fd = unsafe {
            nix::libc::openat(
                dir,
                c.as_ptr(),
                fl | nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC,
                mode,
            )
        };
        if fd < 0 {
            return Err(OpError::failed(format!(
                "{n}: {}",
                std::io::Error::last_os_error()
            )));
        }
        // SAFETY: a new descriptor nothing else owns
        Ok(unsafe { std::fs::File::from_raw_fd(fd) })
    };
    let c = cs(".ssh");
    // SAFETY: mkdirat with a NUL-terminated name
    unsafe { nix::libc::mkdirat(h, c.as_ptr(), 0o700) };
    let ssh = open_at(h, ".ssh", nix::libc::O_RDONLY | nix::libc::O_DIRECTORY, 0)?;
    let (u, g) = (
        Some(nix::unistd::Uid::from_raw(pw.uid)),
        Some(nix::unistd::Gid::from_raw(pw.gid)),
    );
    nix::unistd::fchown(ssh.as_raw_fd(), u, g).map_err(|e| OpError::failed(e.to_string()))?;
    nix::sys::stat::fchmod(
        ssh.as_raw_fd(),
        nix::sys::stat::Mode::from_bits_truncate(0o700),
    )
    .map_err(|e| OpError::failed(e.to_string()))?;
    let tmp = "authorized_keys.hx-new";
    let ct = cs(tmp);
    // SAFETY: unlinkat of a name in the directory held here
    unsafe { nix::libc::unlinkat(ssh.as_raw_fd(), ct.as_ptr(), 0) };
    let mut f = open_at(
        ssh.as_raw_fd(),
        tmp,
        nix::libc::O_WRONLY | nix::libc::O_CREAT | nix::libc::O_EXCL,
        0o600,
    )?;
    let mut body = keys.join("\n");
    body.push('\n');
    f.write_all(body.as_bytes())
        .map_err(|e| OpError::failed(e.to_string()))?;
    nix::unistd::fchown(f.as_raw_fd(), u, g).map_err(|e| OpError::failed(e.to_string()))?;
    nix::sys::stat::fchmod(
        f.as_raw_fd(),
        nix::sys::stat::Mode::from_bits_truncate(0o600),
    )
    .map_err(|e| OpError::failed(e.to_string()))?;
    let dst = cs("authorized_keys");
    // SAFETY: renameat inside the directory held here
    let r =
        unsafe { nix::libc::renameat(ssh.as_raw_fd(), ct.as_ptr(), ssh.as_raw_fd(), dst.as_ptr()) };
    if r != 0 {
        return Err(OpError::failed(format!(
            "rename: {}",
            std::io::Error::last_os_error()
        )));
    }
    Ok(serde_json::json!({"ok": true}))
}
