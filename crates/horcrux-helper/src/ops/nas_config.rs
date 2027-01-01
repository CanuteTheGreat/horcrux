//! Include files of the NAS services (`config_install`, `config_remove`).
//!
//! The NAS crate renders the text; the helper decides whether it may be installed. Each service has a fixed directory and extension
//! (`ConfigTarget`), a policy switch (`nas.config`), a closed list of directives it accepts, and the service's own checker. What is not
//! on the list is refused, not passed on: a Samba share with `root preexec`, an NFS export of `/`, an nginx `alias /etc/`, a proftpd
//! `ExecScript` or an rsync `pre-xfer exec` would each be a root shell for whoever can send this request. A path in a text must lie
//! below the policy's `nas.roots`.
//!
//! The file is written beside its final name and renamed into place (0644 root, 0600 for the files with secrets). Then the checker
//! runs (`testparm -s`, `nginx -t`, `proftpd -t`, `sshd -t`, `exportfs -ra`); when it refuses, the previous file is put back.
use super::nas::{below, below_roots, run_tool};
use super::{own, Ctx, OpError, OpResult};
use crate::proto::{ConfigName, ConfigTarget, ConfigText};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

const CHECK_SECS: u64 = 60;

struct Place {
    dir: &'static str,
    ext: &'static str,
    mode: u32,
}

fn place(t: ConfigTarget) -> Place {
    let (dir, ext, mode) = match t {
        ConfigTarget::Samba => ("/etc/samba/horcrux.d", ".conf", 0o644),
        ConfigTarget::NfsExports => ("/etc/exports.d", ".exports", 0o644),
        ConfigTarget::NfsConf => ("/etc/nfs.conf.d", ".conf", 0o644),
        ConfigTarget::Nginx => ("/etc/nginx/conf.d", ".conf", 0o644),
        ConfigTarget::NginxUsers => ("/etc/nginx/htpasswd", "", 0o644),
        ConfigTarget::Proftpd => ("/etc/proftpd/conf.d", ".conf", 0o644),
        ConfigTarget::ProftpdUsers => ("/etc/proftpd", ".passwd", 0o640),
        ConfigTarget::Netatalk => ("/etc/netatalk/horcrux.d", ".conf", 0o644),
        ConfigTarget::Avahi => ("/etc/avahi/services", ".service", 0o644),
        ConfigTarget::Rsyncd => ("/etc/rsyncd.d", ".conf", 0o644),
        ConfigTarget::RsyncSecrets => ("/etc/rsyncd.d", ".secrets", 0o640),
        ConfigTarget::Sshd => ("/etc/ssh/sshd_config.d", ".conf", 0o644),
    };
    Place { dir, ext, mode }
}

/// Files with password material are group-readable by the API account (it edits the list), never by others.
fn api_group(ctx: &Ctx, t: ConfigTarget) -> Option<u32> {
    match t {
        ConfigTarget::ProftpdUsers | ConfigTarget::RsyncSecrets => ctx.policy.api.map(|a| a.1),
        _ => None,
    }
}

fn file_of(ctx: &Ctx, t: ConfigTarget, name: &ConfigName) -> (PathBuf, PathBuf) {
    let p = place(t);
    let dir = below(ctx, p.dir);
    let file = dir.join(format!("{}{}", name.as_str(), p.ext));
    (dir, file)
}

fn gate(ctx: &Ctx, t: ConfigTarget) -> Result<(), OpError> {
    if ctx.enforce && !ctx.policy.nas.config.contains(&t) {
        return Err(OpError::refused(format!(
            "{t:?} include files are not enabled in the policy (nas.config)"
        )));
    }
    Ok(())
}

pub fn install(ctx: &Ctx, target: ConfigTarget, name: &ConfigName, text: &ConfigText) -> OpResult {
    gate(ctx, target)?;
    check_text(ctx, target, text.as_str())
        .map_err(|why| OpError::refused(format!("text refused: {why}")))?;
    let (dir, file) = file_of(ctx, target, name);
    closed_dir(&dir)?;
    let old = match std::fs::symlink_metadata(&file) {
        Ok(m) if m.file_type().is_file() => Some(std::fs::read(&file).map_err(io)?),
        Ok(_) => return Err(OpError::refused("the include file is not a regular file")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(io(e)),
    };
    let gid = api_group(ctx, target);
    write_atomic(
        &dir,
        &file,
        text.as_str().as_bytes(),
        place(target).mode,
        gid,
    )?;
    let undo = |ctx: &Ctx| {
        match &old {
            Some(b) => {
                let _ = write_atomic(&dir, &file, b, place(target).mode, gid);
            }
            None => {
                let _ = std::fs::remove_file(&file);
            }
        }
        let _ = apply(ctx, target);
    };
    if let Err(e) = bootstrap(ctx, target, &file).and_then(|_| check(ctx, target)) {
        undo(ctx);
        return Err(e);
    }
    Ok(
        serde_json::json!({"ok": true, "path": file.display().to_string().replacen(&ctx.store.root.display().to_string(), "", 1)}),
    )
}

pub fn remove(ctx: &Ctx, target: ConfigTarget, name: &ConfigName) -> OpResult {
    gate(ctx, target)?;
    let (dir, file) = file_of(ctx, target, name);
    match std::fs::symlink_metadata(&file) {
        Ok(m) if m.file_type().is_file() => {
            closed_dir(&dir)?;
            std::fs::remove_file(&file).map_err(io)?;
            let _ = apply(ctx, target);
            Ok(serde_json::json!({"ok": true, "removed": true}))
        }
        Ok(_) => Err(OpError::refused("the include file is not a regular file")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Ok(serde_json::json!({"ok": true, "removed": false}))
        }
        Err(e) => Err(io(e)),
    }
}

fn io(e: std::io::Error) -> OpError {
    OpError::failed(e.to_string())
}

/// The directory exists, is a real directory and nobody but the helper's own account can rename things in it.
fn closed_dir(dir: &Path) -> Result<(), OpError> {
    if !dir.exists() {
        std::fs::create_dir_all(dir).map_err(io)?;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755));
    }
    let m = std::fs::symlink_metadata(dir).map_err(io)?;
    if !m.file_type().is_dir()
        || m.uid() != nix::unistd::geteuid().as_raw()
        || m.mode() & 0o022 != 0
    {
        return Err(OpError::refused(format!(
            "{} is not a directory of this account closed to others",
            dir.display()
        )));
    }
    Ok(())
}

fn write_atomic(
    dir: &Path,
    file: &Path,
    bytes: &[u8],
    mode: u32,
    gid: Option<u32>,
) -> Result<(), OpError> {
    let tmp = dir.join(format!(
        ".{}.hx-new",
        file.file_name().and_then(|n| n.to_str()).unwrap_or("x")
    ));
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(&tmp)
        .map_err(io)?;
    f.write_all(bytes).map_err(io)?;
    if let Some(g) = gid {
        std::os::unix::fs::fchown(&f, None, Some(g)).map_err(io)?;
    }
    f.set_permissions(std::fs::Permissions::from_mode(mode))
        .map_err(io)?;
    f.sync_all().map_err(io)?;
    std::fs::rename(&tmp, file).map_err(io)
}

/// Make the service read the file: the main configuration gets one `include` line (once), written the same atomic way.
fn bootstrap(ctx: &Ctx, target: ConfigTarget, file: &Path) -> Result<(), OpError> {
    let (main, line) = match target {
        ConfigTarget::Samba => (
            "/etc/samba/smb.conf",
            format!("include = {}", logical(ctx, file)),
        ),
        ConfigTarget::Netatalk => (
            "/etc/netatalk/afp.conf",
            format!("include = {}", logical(ctx, file)),
        ),
        ConfigTarget::Rsyncd => (
            "/etc/rsyncd.conf",
            format!("&include {}", logical(ctx, file)),
        ),
        _ => return Ok(()),
    };
    let path = below(ctx, main);
    let cur = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(io(e)),
    };
    if cur.lines().any(|l| l.trim() == line) {
        return Ok(());
    }
    let mut next = cur;
    if !next.is_empty() && !next.ends_with('\n') {
        next.push('\n');
    }
    next.push_str(&format!("\n# Horcrux NAS\n{line}\n"));
    let dir = path.parent().unwrap_or(Path::new("/")).to_path_buf();
    if !dir.exists() {
        std::fs::create_dir_all(&dir).map_err(io)?;
    }
    write_atomic(&dir, &path, next.as_bytes(), 0o644, None)
}

fn logical(ctx: &Ctx, p: &Path) -> String {
    p.strip_prefix(&ctx.store.root)
        .map(|r| format!("/{}", r.display()))
        .unwrap_or_else(|_| p.display().to_string())
}

/// The service's own checker after an install (or a removal), as far as it has one.
fn check(ctx: &Ctx, target: ConfigTarget) -> Result<(), OpError> {
    let run = |name: &str, args: Vec<String>| -> Result<(), OpError> {
        let r = run_tool(
            &own::san_tool(ctx, name),
            &args,
            None,
            None,
            &[],
            CHECK_SECS,
        )?;
        if r.ok {
            Ok(())
        } else {
            Err(OpError::failed(format!(
                "{name}: the service refuses this configuration: {}",
                r.stderr.trim().chars().take(400).collect::<String>()
            )))
        }
    };
    match target {
        ConfigTarget::Samba => run(
            "testparm",
            vec![
                "-s".into(),
                "--suppress-prompt".into(),
                below(ctx, "/etc/samba/smb.conf").display().to_string(),
            ],
        ),
        ConfigTarget::Nginx | ConfigTarget::NginxUsers => run("nginx", vec!["-t".into()]),
        ConfigTarget::Proftpd | ConfigTarget::ProftpdUsers => run(
            "proftpd",
            vec![
                "-t".into(),
                "-c".into(),
                below(ctx, "/etc/proftpd/proftpd.conf")
                    .display()
                    .to_string(),
            ],
        ),
        ConfigTarget::Sshd => run("sshd", vec!["-t".into()]),
        ConfigTarget::NfsExports => apply(ctx, target),
        _ => Ok(()),
    }
}

/// What makes a removed or restored file take effect without a service restart (exports only).
fn apply(ctx: &Ctx, target: ConfigTarget) -> Result<(), OpError> {
    if target != ConfigTarget::NfsExports {
        return Ok(());
    }
    let r = run_tool(
        &own::san_tool(ctx, "exportfs"),
        &["-ra".to_string()],
        None,
        None,
        &[],
        CHECK_SECS,
    )?;
    if r.ok {
        Ok(())
    } else {
        Err(OpError::failed(format!(
            "exportfs: {}",
            r.stderr.trim().chars().take(400).collect::<String>()
        )))
    }
}

// -------------------------------------------------------------------------------------------------------------------------------
// The texts
// -------------------------------------------------------------------------------------------------------------------------------

fn check_text(ctx: &Ctx, t: ConfigTarget, text: &str) -> Result<(), String> {
    if text.contains('\r') {
        return Err("carriage return".into());
    }
    let paths = |p: &str| path_ok(ctx, p);
    match t {
        ConfigTarget::Samba => ini(text, |_, k, v| samba_key(k, v, &paths)),
        ConfigTarget::Netatalk => ini(text, |_, k, v| netatalk_key(k, v, &paths)),
        ConfigTarget::Rsyncd => ini(text, |_, k, v| rsync_key(k, v, &paths)),
        ConfigTarget::NfsConf => ini(text, nfsconf_key),
        ConfigTarget::NfsExports => exports(text, &paths),
        ConfigTarget::Nginx => nginx(text, &paths),
        ConfigTarget::Proftpd => proftpd(text, &paths),
        ConfigTarget::Sshd => sshd(text, &paths),
        ConfigTarget::Avahi => avahi(text),
        ConfigTarget::NginxUsers => user_lines(text, |f| {
            f.len() == 2
                && name_like(f[0])
                && !f[1].is_empty()
                && f[1].len() <= 200
                && f[1]
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"$./=+_-{}".contains(&c))
        }),
        ConfigTarget::ProftpdUsers => user_lines(text, |f| {
            f.len() == 7
                && name_like(f[0])
                && f[1]
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"$./=+_-".contains(&c))
                && [f[2], f[3]].iter().all(|n| {
                    n.parse::<u32>()
                        .is_ok_and(|n| !ctx.enforce || n >= ctx.policy.nas.id_min)
                })
                && !f[4].contains(|c: char| c.is_control())
                && paths(f[5])
                && matches!(
                    f[6],
                    "/bin/false" | "/sbin/nologin" | "/usr/sbin/nologin" | "/usr/bin/false"
                )
        }),
        ConfigTarget::RsyncSecrets => user_lines(text, |f| {
            f.len() >= 2 && name_like(f[0]) && !f[1..].join(":").is_empty()
        }),
    }
}

fn name_like(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b'@'))
}

fn user_lines(text: &str, ok: impl Fn(&[&str]) -> bool) -> Result<(), String> {
    for (i, l) in text.lines().enumerate() {
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        let f: Vec<&str> = l.split(':').collect();
        if !ok(&f) {
            return Err(format!("line {} is not an entry of this file", i + 1));
        }
    }
    Ok(())
}

/// A path inside a text lies below a NAS root (always true when the policy is not enforced).
fn path_ok(ctx: &Ctx, p: &str) -> bool {
    if !ctx.enforce {
        return true;
    }
    p.starts_with('/') && below_roots(ctx, Path::new(p.trim_end_matches('/'))).is_ok()
}

type Paths<'a> = &'a dyn Fn(&str) -> bool;

/// `[section]` and `key = value` lines, comments with `#` or `;`. A line continued with `\` is refused.
fn ini(
    text: &str,
    mut f: impl FnMut(&str, &str, &str) -> Result<(), String>,
) -> Result<(), String> {
    let mut section = String::new();
    for (i, raw) in text.lines().enumerate() {
        let l = raw.trim();
        let at = |m: String| format!("line {}: {m}", i + 1);
        if l.is_empty() || l.starts_with('#') || l.starts_with(';') {
            continue;
        }
        if l.ends_with('\\') {
            return Err(at("a continued line".into()));
        }
        if let Some(s) = l.strip_prefix('[') {
            let s = s
                .strip_suffix(']')
                .ok_or_else(|| at("a section without ]".into()))?;
            if s.is_empty()
                || s.len() > 80
                || s.contains(['[', ']'])
                || s.chars().any(|c| c.is_control())
            {
                return Err(at("a section name".into()));
            }
            section = s.to_ascii_lowercase();
            continue;
        }
        let (k, v) = l
            .split_once('=')
            .ok_or_else(|| at("neither a section nor key = value".into()))?;
        let key: String = k
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
            .to_ascii_lowercase();
        f(&section, &key, v.trim()).map_err(at)?;
    }
    Ok(())
}

fn shell_ok(v: &str) -> bool {
    matches!(
        v,
        "/sbin/nologin"
            | "/usr/sbin/nologin"
            | "/bin/false"
            | "/usr/bin/false"
            | "/bin/bash"
            | "/bin/sh"
    )
}

fn samba_key(k: &str, v: &str, paths: Paths) -> Result<(), String> {
    const KEYS: &[&str] = &[
        "workgroup",
        "serverstring",
        "netbiosname",
        "security",
        "maptoguest",
        "loglevel",
        "serverminprotocol",
        "servermaxprotocol",
        "localmaster",
        "domainmaster",
        "winssupport",
        "loadprinters",
        "printing",
        "printcapname",
        "disablespoolss",
        "spotlight",
        "realm",
        "encryptpasswords",
        "templateshell",
        "templatehomedir",
        "winbindusedefaultdomain",
        "winbindenumusers",
        "winbindenumgroups",
        "winbindofflinelogon",
        "winbindrefreshtickets",
        "kerberosmethod",
        "passwordserver",
        "browseable",
        "browsable",
        "readonly",
        "writable",
        "writeable",
        "guestok",
        "public",
        "validusers",
        "invaliduser",
        "invalidusers",
        "hostsallow",
        "hostsdeny",
        "oplocks",
        "casesensitive",
        "comment",
        "inheritpermissions",
        "inheritacls",
        "createmask",
        "directorymask",
        "forcecreatemode",
        "forcedirectorymode",
        "storedosattributes",
        "mapacl",
        "easupport",
        "readlist",
        "writelist",
        "vetofiles",
        "hidedotfiles",
        "hidefiles",
        "smbencrypt",
        "serversigning",
        "restrictanonymous",
        "unixcharset",
    ];
    const PREFIX: &[&str] = &[
        "fruit:",
        "recycle:",
        "full_audit:",
        "shadow:",
        "acl_xattr:",
        "idmapconfig",
    ];
    const VFS: &[&str] = &[
        "fruit",
        "streams_xattr",
        "recycle",
        "full_audit",
        "shadow_copy2",
        "acl_xattr",
        "zfsacl",
        "catia",
        "btrfs",
        "readahead",
        "aio_pthread",
    ];
    match k {
        "path" | "shadow:basedir" => paths(v)
            .then_some(())
            .ok_or_else(|| format!("{k}: not below a NAS root"))?,
        "vfsobjects" => {
            if let Some(bad) = v.split_whitespace().find(|o| !VFS.contains(o)) {
                return Err(format!("vfs objects: {bad} is not allowed"));
            }
        }
        "templateshell" if !shell_ok(v) => return Err("template shell".into()),
        "dedicatedkeytabfile" if v != "/etc/krb5.keytab" => {
            return Err("dedicated keytab file".into())
        }
        "dedicatedkeytabfile" => {}
        "shadow:snapdir" if v != ".zfs/snapshot" && v != ".snapshots" => {
            return Err("shadow:snapdir".into())
        }
        "recycle:repository" if v.starts_with('/') || v.contains("..") => {
            return Err("recycle:repository".into())
        }
        _ => {
            if !KEYS.contains(&k) && !PREFIX.iter().any(|p| k.starts_with(p)) {
                return Err(format!("the parameter \"{k}\" is not accepted"));
            }
        }
    }
    Ok(())
}

fn netatalk_key(k: &str, v: &str, paths: Paths) -> Result<(), String> {
    const KEYS: &[&str] = &[
        "hostname",
        "mimicmodel",
        "uamlist",
        "savepassword",
        "setpassword",
        "zeroconf",
        "spotlight",
        "loglevel",
        "fcelistener",
        "fcecoalesce",
        "timemachine",
        "volsizelimit",
        "validusers",
        "invalidusers",
        "rolist",
        "rwlist",
        "hostsallow",
        "hostsdeny",
        "cnidscheme",
        "fileperm",
        "directoryperm",
        "umask",
        "ea",
        "vetofiles",
        "volumename",
        "readonly",
        "followsymlinks",
        "maxconnections",
        "sleeptime",
        "disconnecttime",
        "serverquantum",
        "afplisten",
        "afpport",
        "signature",
        "vfs",
        "appledouble",
        "convertappledouble",
        "unixcharset",
        "maccharset",
        "passwd",
        "vol",
        "volcharset",
        "dbpath",
    ];
    match k {
        "path" | "voldbpath" | "dbpath" => paths(v)
            .then_some(())
            .ok_or_else(|| format!("{k}: not below a NAS root"))?,
        _ if KEYS.contains(&k) => {}
        _ => return Err(format!("the parameter \"{k}\" is not accepted")),
    }
    Ok(())
}

fn rsync_key(k: &str, v: &str, paths: Paths) -> Result<(), String> {
    const KEYS: &[&str] = &[
        "comment",
        "readonly",
        "writeonly",
        "list",
        "hostsallow",
        "hostsdeny",
        "authusers",
        "maxconnections",
        "dontcompress",
        "timeout",
        "transferlogging",
        "logformat",
        "numericids",
        "usechroot",
        "port",
        "address",
        "maxverbosity",
        "incomingchmod",
        "outgoingchmod",
        "exclude",
        "include",
        "filter",
        "refuseoptions",
        "read only",
        "syslogfacility",
        "pidfile",
        "lockfile",
    ];
    match k {
        "path" => paths(v)
            .then_some(())
            .ok_or_else(|| "path: not below a NAS root".to_string()),
        "secretsfile" => {
            (v.starts_with("/etc/rsyncd.d/") && v.ends_with(".secrets") && !v.contains(".."))
                .then_some(())
                .ok_or_else(|| "secrets file".to_string())
        }
        "uid" | "gid" => matches!(v, "nobody" | "nogroup" | "rsync")
            .then_some(())
            .ok_or_else(|| format!("{k}: only nobody, nogroup or rsync")),
        "logfile" => (v.starts_with("/var/log/") && !v.contains(".."))
            .then_some(())
            .ok_or_else(|| "log file".to_string()),
        _ if KEYS.contains(&k) => Ok(()),
        _ => Err(format!("the parameter \"{k}\" is not accepted")),
    }
}

fn nfsconf_key(section: &str, k: &str, v: &str) -> Result<(), String> {
    let ok = match section {
        "nfsd" => matches!(
            k,
            "threads"
                | "vers3"
                | "vers4"
                | "vers4.0"
                | "vers4.1"
                | "vers4.2"
                | "tcp"
                | "udp"
                | "lease-time"
                | "grace-time"
                | "rdma"
        ),
        "mountd" | "statd" | "lockd" => matches!(k, "port" | "threads" | "managegids"),
        _ => false,
    };
    if !ok {
        return Err(format!("[{section}] {k} is not accepted"));
    }
    if !v.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'.') {
        return Err(format!("{k}: value"));
    }
    Ok(())
}

/// `/etc/exports` syntax: `path client(options) client(options) ...` per line.
fn exports(text: &str, paths: Paths) -> Result<(), String> {
    const OPTS: &[&str] = &[
        "rw",
        "ro",
        "sync",
        "async",
        "root_squash",
        "no_root_squash",
        "all_squash",
        "no_all_squash",
        "secure",
        "insecure",
        "no_subtree_check",
        "subtree_check",
        "wdelay",
        "no_wdelay",
        "crossmnt",
        "nohide",
        "hide",
        "fsid=root",
        "acl",
        "no_acl",
    ];
    for (i, l) in text.lines().enumerate() {
        let l = l.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        let at = |m: &str| format!("line {}: {m}", i + 1);
        let mut it = l.split_whitespace();
        let path = it.next().ok_or_else(|| at("empty"))?;
        if path.contains('\\') || !paths(path) {
            return Err(at("the path is not below a NAS root"));
        }
        let mut clients = 0;
        for c in it {
            clients += 1;
            let (host, opts) = match c.split_once('(') {
                Some((h, o)) => (
                    h,
                    o.strip_suffix(')')
                        .ok_or_else(|| at("a client without )"))?,
                ),
                None => (c, ""),
            };
            if host.is_empty()
                || host.len() > 253
                || !host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-*?/:[]@".contains(&b))
            {
                return Err(at("a client name"));
            }
            for o in opts.split(',').filter(|o| !o.is_empty()) {
                let numeric = |p: &str| {
                    o.strip_prefix(p)
                        .is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
                };
                let sec = o.strip_prefix("sec=").is_some_and(|s| {
                    s.split(':')
                        .all(|m| matches!(m, "sys" | "krb5" | "krb5i" | "krb5p"))
                });
                if !(OPTS.contains(&o)
                    || numeric("anonuid=")
                    || numeric("anongid=")
                    || numeric("fsid=")
                    || sec)
                {
                    return Err(at(&format!("the option {o} is not accepted")));
                }
            }
        }
        if clients == 0 {
            return Err(at("no client"));
        }
    }
    Ok(())
}

/// Statements `name args;` and blocks `name args { ... }` of an nginx file, `#` comments, quoted words.
fn nginx(text: &str, paths: Paths) -> Result<(), String> {
    const ANY: &[&str] = &[
        "server",
        "location",
        "listen",
        "server_name",
        "index",
        "autoindex",
        "autoindex_format",
        "autoindex_exact_size",
        "autoindex_localtime",
        "dav_methods",
        "dav_ext_methods",
        "dav_ext_lock",
        "dav_ext_lock_zone",
        "dav_access",
        "create_full_put_path",
        "client_max_body_size",
        "auth_basic",
        "auth_digest",
        "auth_pam",
        "auth_pam_service_name",
        "auth_ldap",
        "auth_ldap_servers",
        "ldap_server",
        "url",
        "binddn",
        "binddn_passwd",
        "base_dn",
        "filter",
        "require_group",
        "require",
        "connect_timeout",
        "group_attribute",
        "group_attribute_is_dn",
        "satisfy",
        "allow",
        "deny",
        "add_header",
        "ssl_protocols",
        "ssl_ciphers",
        "ssl_prefer_server_ciphers",
        "ssl_session_cache",
        "ssl_session_tickets",
        "ssl_session_timeout",
        "http2",
        "limit_req_zone",
        "limit_req",
        "starttls",
        "client_body_timeout",
    ];
    let toks = nginx_tokens(text)?;
    let mut depth = 0i32;
    let mut i = 0;
    while i < toks.len() {
        match toks[i].as_str() {
            "}" => {
                depth -= 1;
                if depth < 0 {
                    return Err("an unmatched }".into());
                }
                i += 1;
                continue;
            }
            ";" | "{" => return Err("a statement without a directive".into()),
            _ => {}
        }
        let name = toks[i].clone();
        let mut args = vec![];
        i += 1;
        while i < toks.len() && !matches!(toks[i].as_str(), ";" | "{" | "}") {
            args.push(toks[i].clone());
            i += 1;
        }
        let end = toks
            .get(i)
            .map(String::as_str)
            .ok_or("a statement without ; or {")?;
        if end == "}" {
            return Err("a statement without ;".into());
        }
        i += 1;
        if end == "{" {
            depth += 1;
        }
        let under =
            |p: &str, dirs: &[&str]| dirs.iter().any(|d| p.starts_with(d)) && !p.contains("..");
        let arg = |n: usize| args.get(n).map(String::as_str).unwrap_or("");
        match name.as_str() {
            "root" | "alias" => {
                if !(paths(arg(0)) || arg(0) == "/var/www/html") {
                    return Err(format!("{name}: not below a NAS root"));
                }
            }
            "client_body_temp_path" => {
                if !(under(arg(0), &["/var/lib/nginx/"]) || paths(arg(0))) {
                    return Err("client_body_temp_path".into());
                }
            }
            "auth_basic_user_file" | "auth_digest_user_file" => {
                if !under(arg(0), &["/etc/nginx/htpasswd/"]) {
                    return Err(format!("{name}: only files of /etc/nginx/htpasswd/"));
                }
            }
            "access_log" | "error_log" => {
                if !(arg(0) == "off" || under(arg(0), &["/var/log/nginx/"])) {
                    return Err(format!("{name}: only files of /var/log/nginx/"));
                }
            }
            "ssl_certificate"
            | "ssl_certificate_key"
            | "ssl_trusted_certificate"
            | "ssl_dhparam" => {
                if !under(
                    arg(0),
                    &["/etc/ssl/", "/etc/nginx/ssl/", "/etc/letsencrypt/"],
                ) {
                    return Err(format!(
                        "{name}: only /etc/ssl, /etc/nginx/ssl or /etc/letsencrypt"
                    ));
                }
            }
            n if ANY.contains(&n) => {}
            n => return Err(format!("the directive \"{n}\" is not accepted")),
        }
    }
    if depth != 0 {
        return Err("a block is not closed".into());
    }
    Ok(())
}

fn nginx_tokens(text: &str) -> Result<Vec<String>, String> {
    let mut out = vec![];
    let mut cur = String::new();
    let mut chars = text.chars().peekable();
    let flush = |cur: &mut String, out: &mut Vec<String>| {
        if !cur.is_empty() {
            out.push(std::mem::take(cur));
        }
    };
    while let Some(c) = chars.next() {
        match c {
            '#' => {
                flush(&mut cur, &mut out);
                for d in chars.by_ref() {
                    if d == '\n' {
                        break;
                    }
                }
            }
            '"' | '\'' => {
                // a quoted word is one word; nothing inside it is a directive
                let mut w = String::new();
                loop {
                    match chars.next() {
                        Some('\\') => {
                            chars.next();
                        }
                        Some(d) if d == c => break,
                        Some(d) => w.push(d),
                        None => return Err("a quote is not closed".into()),
                    }
                }
                flush(&mut cur, &mut out);
                out.push(format!("\u{1}{w}"));
            }
            ';' | '{' | '}' => {
                flush(&mut cur, &mut out);
                out.push(c.to_string());
            }
            c if c.is_whitespace() => flush(&mut cur, &mut out),
            '$' if chars.peek() == Some(&'{') => return Err("a variable in braces".into()),
            c => cur.push(c),
        }
    }
    flush(&mut cur, &mut out);
    // quoted words lose their marker: they are arguments only
    Ok(out
        .into_iter()
        .map(|t| t.trim_start_matches('\u{1}').to_string())
        .collect())
}

/// ProFTPD: `Directive args` lines, `<Block args>` ... `</Block>`.
fn proftpd(text: &str, paths: Paths) -> Result<(), String> {
    const ANY: &[&str] = &[
        "servername",
        "servertype",
        "port",
        "defaultaddress",
        "masqueradeaddress",
        "passiveports",
        "maxclients",
        "maxclientsperhost",
        "timeoutidle",
        "timeoutstalled",
        "timeoutlogin",
        "umask",
        "rootlogin",
        "requirevalidshell",
        "usereversedns",
        "useipv6",
        "serverident",
        "authorder",
        "hidefiles",
        "denyfilter",
        "allowforeignaddress",
        "allowoverwrite",
        "displaylogin",
        "displaychdir",
        "listoptions",
        "logformat",
        "useralias",
        "allowuser",
        "allowall",
        "denyall",
        "denyuser",
        "alloweveryone",
        "tlsengine",
        "tlsrequired",
        "tlsprotocol",
        "tlscipher",
        "tlsciphersuite",
        "tlsverifyclient",
        "tlsrenegotiate",
        "tlsoptions",
        "quotaengine",
        "maxinstances",
        "defaultserver",
        "order",
        "allowgroup",
        "denygroup",
        "requirevalidshell",
        "allowstorerestart",
        "allowretrievesrestart",
        "transferrate",
        "maxloginattempts",
        "showsymlinks",
        "ident lookups",
        "identlookups",
    ];
    let mut stack: Vec<String> = vec![];
    for (i, raw) in text.lines().enumerate() {
        let l = raw.trim();
        let at = |m: String| format!("line {}: {m}", i + 1);
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        if let Some(b) = l.strip_prefix("</") {
            let b = b
                .strip_suffix('>')
                .ok_or_else(|| at("a block end".into()))?
                .to_ascii_lowercase();
            if stack.pop().as_deref() != Some(b.as_str()) {
                return Err(at("a block end that does not match".into()));
            }
            continue;
        }
        if let Some(b) = l.strip_prefix('<') {
            let b = b
                .strip_suffix('>')
                .ok_or_else(|| at("a block start".into()))?;
            let mut w = b.split_whitespace();
            let name = w.next().unwrap_or("").to_ascii_lowercase();
            let arg = w.collect::<Vec<_>>().join(" ");
            match name.as_str() {
                "anonymous" | "directory" => {
                    let p = arg.trim_end_matches("/*");
                    if !(p.is_empty()
                        || p == "~"
                        || path_tilde(p)
                        || paths(p)
                        || arg == "/*"
                        || arg == "~/*")
                    {
                        return Err(at(format!("<{name}> path is not below a NAS root")));
                    }
                }
                "limit" | "ifmodule" | "global" | "virtualhost" => {}
                _ => return Err(at(format!("the block <{name}> is not accepted"))),
            }
            stack.push(name);
            continue;
        }
        let (d, rest) = l.split_once(char::is_whitespace).unwrap_or((l, ""));
        let rest = rest.trim();
        let d = d.to_ascii_lowercase();
        let quoted_free = |s: &str| s.trim_matches('"').to_string();
        match d.as_str() {
            "user" | "group" => {
                if !matches!(rest, "nobody" | "nogroup" | "ftp" | "proftpd") {
                    return Err(at(format!("{d}: only nobody, nogroup, ftp or proftpd")));
                }
            }
            "defaultroot" => {
                let p = rest.split_whitespace().next().unwrap_or("");
                if !(p == "~" || paths(p)) {
                    return Err(at("DefaultRoot is not below a NAS root".into()));
                }
            }
            "authuserfile" | "authgroupfile" => {
                if !(rest.starts_with("/etc/proftpd/")
                    && rest.ends_with(".passwd")
                    && !rest.contains(".."))
                {
                    return Err(at(format!("{d}: only /etc/proftpd/*.passwd")));
                }
            }
            "systemlog" | "transferlog" | "extendedlog" | "tlslog" | "quotalog" => {
                let p = rest.split_whitespace().next().unwrap_or("");
                if !(p.starts_with("/var/log/") && !p.contains("..")) {
                    return Err(at(format!("{d}: only files of /var/log/")));
                }
            }
            "tlsrsacertificatefile"
            | "tlsrsacertificatekeyfile"
            | "tlscacertificatefile"
            | "tlsecdsacertificatefile"
            | "tlsecdsacertificatekeyfile" => {
                if !(rest.starts_with("/etc/ssl/")
                    || rest.starts_with("/etc/proftpd/")
                    || rest.starts_with("/etc/letsencrypt/"))
                    || rest.contains("..")
                {
                    return Err(at(format!(
                        "{d}: only /etc/ssl, /etc/proftpd or /etc/letsencrypt"
                    )));
                }
            }
            "quotalimittable" | "quotatallytable" => {
                let f = quoted_free(rest);
                if !(f.starts_with("file:/etc/proftpd/") && !f.contains("..")) {
                    return Err(at(format!("{d}: only file:/etc/proftpd/...")));
                }
            }
            x if ANY.contains(&x) => {}
            x => return Err(at(format!("the directive \"{x}\" is not accepted"))),
        }
    }
    if !stack.is_empty() {
        return Err("a block is not closed".into());
    }
    Ok(())
}

fn path_tilde(p: &str) -> bool {
    p == "~"
}

/// `Match Group/User` blocks of an sshd drop-in, for SFTP accounts.
fn sshd(text: &str, paths: Paths) -> Result<(), String> {
    for (i, raw) in text.lines().enumerate() {
        let l = raw.trim();
        let at = |m: String| format!("line {}: {m}", i + 1);
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        let (d, rest) = l.split_once(char::is_whitespace).unwrap_or((l, ""));
        let rest = rest.trim();
        match d.to_ascii_lowercase().as_str() {
            "match" => {
                let ok = rest
                    .strip_prefix("Group ")
                    .or_else(|| rest.strip_prefix("User "))
                    .is_some_and(|names| {
                        names
                            .split(',')
                            .all(|n| crate::proto::NasName::new(n).is_ok())
                    });
                if !ok {
                    return Err(at("Match needs Group or User and plain names".into()));
                }
            }
            "chrootdirectory" => {
                let p = rest.replace("%u", "x").replace("%h", "x");
                if !paths(&p) && !paths(rest) {
                    return Err(at("ChrootDirectory is not below a NAS root".into()));
                }
            }
            "forcecommand" => {
                if rest != "internal-sftp" && !rest.starts_with("internal-sftp ") {
                    return Err(at("ForceCommand: only internal-sftp".into()));
                }
            }
            "x11forwarding"
            | "allowtcpforwarding"
            | "permittunnel"
            | "allowagentforwarding"
            | "permittty" => {
                if rest != "no" {
                    return Err(at(format!("{d}: only no")));
                }
            }
            x => return Err(at(format!("the keyword \"{x}\" is not accepted"))),
        }
    }
    Ok(())
}

/// The few tags of an Avahi service file, one tag per element, no entity, no external reference.
fn avahi(text: &str) -> Result<(), String> {
    if text.contains("<!ENTITY")
        || text.contains("<!ELEMENT")
        || text.contains("SYSTEM \"") && !text.contains("avahi-service.dtd")
    {
        return Err("a DTD of its own".into());
    }
    let mut rest = text;
    while let Some(p) = rest.find('<') {
        let end = rest[p..].find('>').ok_or("a tag without >")? + p;
        let tag = &rest[p + 1..end];
        let name = tag
            .trim_start_matches(['/', '?', '!'])
            .split(|c: char| c.is_whitespace() || c == '/' || c == '?')
            .next()
            .unwrap_or("");
        let ok = tag.starts_with('?')
            || tag.starts_with("!DOCTYPE service-group")
            || tag.starts_with("!--")
            || matches!(
                name,
                "service-group"
                    | "name"
                    | "service"
                    | "type"
                    | "subtype"
                    | "domain-name"
                    | "host-name"
                    | "port"
                    | "txt-record"
            );
        if !ok || (tag.starts_with("!--") && !tag.ends_with("--")) {
            return Err(format!("the element <{name}> is not accepted"));
        }
        rest = &rest[end + 1..];
    }
    Ok(())
}
