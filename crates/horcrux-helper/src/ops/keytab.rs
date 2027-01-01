//! Kerberos keytabs and the machine account of a joined host.
//!
//! Whose keys: the realm of the principal must be a listed directory domain (`directory_domains`; empty = no keytab change).
//! Keytabs: a request names a keytab (`KeytabName`), never a path. `system` is `/etc/krb5.keytab` (listed, and written by `net ads keytab`
//! only); every other name is one file
//! `<name>.keytab` in `/etc/horcrux/keytabs`, a directory of root closed to the API account (0700). The directory is checked (no
//! link, not the API's, not writable by group or others) before the tool starts, so a refusal leaves the tool's log empty. A keytab
//! is never edited in place: `ktutil` writes a new file next to it (0600) that replaces the old one with a rename.
//! The only secret is the principal's password; it goes to `ktutil` on standard input (the script that `ktutil` reads), never into an
//! argument, the environment, a file or the answer (it is cut out of whatever the tool says). Principal, key version and
//! encryption types are typed and cannot end an input line of the script.
//!
//! Machine account: `directory_machine` runs one fixed `net` verb, and only on a host that is joined (the domain policy is not
//! empty and `net ads testjoin` says so).
use super::directory::run_with_stdin;
use super::{own, Ctx, OpError, OpResult};
use crate::proto::{DirectoryPassword, KeytabName, KrbEnctype, KrbPrincipal, MachineVerb};
use serde_json::json;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

const SECS: u64 = 60;
pub const SYSTEM: &str = "system";

fn keytab_dir(ctx: &Ctx) -> PathBuf {
    ctx.store.root.join("etc/horcrux/keytabs")
}

/// The directory and the file of a keytab, after the directory passed its checks (made, for `create`).
fn locate(ctx: &Ctx, name: &KeytabName, create: bool) -> Result<(PathBuf, PathBuf), OpError> {
    let etc = ctx.store.root.join("etc");
    let (dir, file) = if name.as_str() == SYSTEM {
        (etc.clone(), etc.join("krb5.keytab"))
    } else {
        (
            keytab_dir(ctx),
            keytab_dir(ctx).join(format!("{}.keytab", name.as_str())),
        )
    };
    if ctx.enforce {
        crate::paths::closed_dir(&ctx.policy, std::slice::from_ref(&etc), &dir, create)
            .map_err(OpError::refused)?;
    } else if create {
        std::fs::create_dir_all(&dir)
            .map_err(|e| OpError::failed(format!("{}: {e}", dir.display())))?;
    }
    if create && dir != etc {
        // a directory only root gets into
        let m = std::fs::metadata(&dir)
            .map_err(|e| OpError::failed(format!("{}: {e}", dir.display())))?;
        if m.mode() & 0o077 != 0 {
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| OpError::failed(format!("{}: {e}", dir.display())))?;
        }
    }
    if let Ok(m) = std::fs::symlink_metadata(&file) {
        if !m.is_file() || (ctx.enforce && ctx.policy.untrusted.contains(&m.uid())) {
            return Err(OpError::refused(format!(
                "{} is not a plain keytab file of root",
                file.display()
            )));
        }
    }
    Ok((dir, file))
}

/// The system keytab is written by `net ads keytab` only: the helper's unit keeps `/etc` read-only, and a keytab is replaced by a
/// rename in its own directory.
fn not_system(name: &KeytabName) -> Result<(), OpError> {
    if name.as_str() == SYSTEM {
        return Err(OpError::refused(
            "the system keytab is written by the machine account verbs only; name a keytab of the helper's directory",
        ));
    }
    Ok(())
}

/// The policy decides whose keys a keytab may hold: the realm of the principal is a listed directory domain.
fn realm_listed(ctx: &Ctx, principal: &KrbPrincipal) -> Result<(), OpError> {
    if !ctx.enforce {
        return Ok(());
    }
    let realm = principal.as_str().rsplit('@').next().unwrap_or("");
    if super::directory::listed(ctx, realm) {
        Ok(())
    } else {
        Err(OpError::refused(
            "the realm of the principal is absent from the directory_domains policy",
        ))
    }
}

fn tmp_of(dir: &Path, file: &Path) -> PathBuf {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    dir.join(format!(
        ".{}.new-{}-{n}",
        file.file_name()
            .and_then(|f| f.to_str())
            .unwrap_or("keytab"),
        // temp-name-ok: lives beside the keytab in the helper's own root-only directory and is renamed over it; nobody else can create names there
        std::process::id()
    ))
}

/// The entries of a keytab file as `ktutil` lists them: `(slot, principal)`.
fn entries(ctx: &Ctx, file: &Path) -> Result<Vec<(usize, String)>, OpError> {
    if std::fs::symlink_metadata(file).is_err() {
        return Ok(Vec::new());
    }
    let tool = own::san_tool(ctx, "ktutil");
    let script = format!("read_kt {}\nlist\nquit\n", file.display());
    let raw = run_with_stdin(&tool, &[], script.as_bytes(), "", 30)?;
    if !raw.ok {
        return Err(OpError::failed(format!("ktutil: {}", raw.stderr.trim())));
    }
    Ok(raw
        .stdout
        .lines()
        .filter_map(|l| {
            let t: Vec<&str> = l.split_whitespace().collect();
            let slot = t.first()?.parse::<usize>().ok()?;
            (t.len() >= 3).then(|| (slot, t[t.len() - 1].to_string()))
        })
        .collect())
}

/// Run a finished `ktutil` script that ends in `write_kt TMP`, then put TMP in place of FILE.
fn commit(ctx: &Ctx, script: &str, secret: &str, file: &Path, tmp: &Path) -> Result<(), OpError> {
    let _ = std::fs::remove_file(tmp);
    let tool = own::san_tool(ctx, "ktutil");
    let raw = run_with_stdin(&tool, &[], script.as_bytes(), secret, SECS);
    let done = match raw {
        Ok(r) if r.ok => std::fs::metadata(tmp)
            .map(|m| m.is_file() && m.len() > 0)
            .unwrap_or(false),
        Ok(r) => {
            let _ = std::fs::remove_file(tmp);
            return Err(OpError::failed(format!(
                "ktutil failed: {}",
                r.stderr.trim()
            )));
        }
        Err(e) => {
            let _ = std::fs::remove_file(tmp);
            return Err(e);
        }
    };
    if !done {
        let _ = std::fs::remove_file(tmp);
        return Err(OpError::failed("ktutil wrote no keytab"));
    }
    std::fs::set_permissions(tmp, std::fs::Permissions::from_mode(0o600))
        .and_then(|_| std::fs::rename(tmp, file))
        .map_err(|e| {
            let _ = std::fs::remove_file(tmp);
            OpError::failed(format!("{}: {e}", file.display()))
        })?;
    Ok(())
}

/// Set the keys of `principal` in the named keytab: the entries it already has there are replaced.
pub fn install(
    ctx: &Ctx,
    name: &KeytabName,
    principal: &KrbPrincipal,
    password: &DirectoryPassword,
    kvno: u8,
    enctypes: &[KrbEnctype],
) -> OpResult {
    if kvno == 0 {
        return Err(OpError::refused("the key version must be 1 to 255"));
    }
    if enctypes.is_empty() || enctypes.len() > 5 {
        return Err(OpError::refused("one to five encryption types"));
    }
    for (i, e) in enctypes.iter().enumerate() {
        if enctypes[..i].contains(e) {
            return Err(OpError::refused("an encryption type is listed twice"));
        }
    }
    not_system(name)?;
    realm_listed(ctx, principal)?;
    let (dir, file) = locate(ctx, name, true)?;
    let old: Vec<usize> = entries(ctx, &file)?
        .into_iter()
        .filter(|(_, p)| p == principal.as_str())
        .map(|(s, _)| s)
        .collect();
    let tmp = tmp_of(&dir, &file);
    let mut script = String::new();
    if std::fs::symlink_metadata(&file).is_ok() {
        script.push_str(&format!("read_kt {}\n", file.display()));
        // last slot first: a delete renumbers the ones behind it
        for s in old.iter().rev() {
            script.push_str(&format!("delete_entry {s}\n"));
        }
    }
    for e in enctypes {
        script.push_str(&format!(
            "add_entry -password -p {} -k {kvno} -e {}\n{}\n",
            principal.as_str(),
            e.as_str(),
            password.expose()
        ));
    }
    script.push_str(&format!("write_kt {}\nquit\n", tmp.display()));
    commit(ctx, &script, password.expose(), &file, &tmp)?;
    Ok(
        json!({"ok": true, "name": name.as_str(), "principal": principal.as_str(), "replaced": old.len()}),
    )
}

pub fn remove(ctx: &Ctx, name: &KeytabName, principal: &KrbPrincipal) -> OpResult {
    not_system(name)?;
    realm_listed(ctx, principal)?;
    let (dir, file) = locate(ctx, name, false)?;
    let all = entries(ctx, &file)?;
    let total = all.len();
    let slots: Vec<usize> = all
        .into_iter()
        .filter(|(_, p)| p == principal.as_str())
        .map(|(s, _)| s)
        .collect();
    if slots.is_empty() {
        return Ok(json!({"ok": true, "removed": 0}));
    }
    if slots.len() == total {
        // nothing is left: no keytab, rather than a file without entries
        std::fs::remove_file(&file)
            .map_err(|e| OpError::failed(format!("{}: {e}", file.display())))?;
        return Ok(json!({"ok": true, "removed": slots.len()}));
    }
    let tmp = tmp_of(&dir, &file);
    let mut script = format!("read_kt {}\n", file.display());
    for s in slots.iter().rev() {
        script.push_str(&format!("delete_entry {s}\n"));
    }
    script.push_str(&format!("write_kt {}\nquit\n", tmp.display()));
    commit(ctx, &script, "", &file, &tmp)?;
    Ok(json!({"ok": true, "removed": slots.len()}))
}

pub fn list(ctx: &Ctx, name: &KeytabName) -> OpResult {
    if ctx.enforce && ctx.policy.directory_domains.is_empty() {
        return Err(OpError::refused("directory_domains policy is empty"));
    }
    let (_, file) = locate(ctx, name, false)?;
    let principals: Vec<String> = entries(ctx, &file)?.into_iter().map(|(_, p)| p).collect();
    Ok(json!({"ok": true, "entries": principals}))
}

/// One fixed `net` verb on the machine account.
pub fn machine(ctx: &Ctx, verb: &MachineVerb) -> OpResult {
    if ctx.enforce && ctx.policy.directory_domains.is_empty() {
        return Err(OpError::refused("directory_domains policy is empty"));
    }
    let tool = own::san_tool(ctx, "net");
    // the target of a keytab copy is checked before the tool starts
    let target = match verb {
        MachineVerb::KeytabCreate { name } if name.as_str() != SYSTEM => {
            Some(locate(ctx, name, true)?)
        }
        _ => None,
    };
    if !matches!(verb, MachineVerb::CacheFlush {})
        && !own::run_raw(&tool, &["ads", "testjoin"], 30)?.ok
    {
        return Err(OpError::refused("this host is not joined to a domain"));
    }
    let raw = match verb {
        MachineVerb::DnsRegister {} => {
            own::run_raw(&tool, &["ads", "dns", "register"], SECS as u32)?
        }
        MachineVerb::DnsUnregister {} => {
            own::run_raw(&tool, &["ads", "dns", "unregister"], SECS as u32)?
        }
        MachineVerb::ChangeTrustPw {} => {
            own::run_raw(&tool, &["ads", "changetrustpw"], SECS as u32)?
        }
        MachineVerb::CacheFlush {} => own::run_raw(&tool, &["cache", "flush"], 30)?,
        MachineVerb::KeytabAdd { principal } => own::run_raw(
            &tool,
            &["ads", "keytab", "add", principal.as_str()],
            SECS as u32,
        )?,
        MachineVerb::KeytabCreate { .. } => {
            let raw = own::run_raw(&tool, &["ads", "keytab", "create", "-P"], SECS as u32)?;
            if raw.ok {
                if let Some((dir, file)) = target {
                    copy_system_keytab(ctx, &dir, &file)?;
                }
            }
            raw
        }
    };
    Ok(raw.json())
}

/// A copy of the system keytab as a new keytab (0600) that replaces `file` with a rename.
fn copy_system_keytab(ctx: &Ctx, dir: &Path, file: &Path) -> Result<(), OpError> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let src = ctx.store.root.join("etc/krb5.keytab");
    let bytes =
        std::fs::read(&src).map_err(|e| OpError::failed(format!("{}: {e}", src.display())))?;
    let tmp = tmp_of(dir, file);
    let _ = std::fs::remove_file(&tmp);
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(&tmp)
        .and_then(|mut f| f.write_all(&bytes).and_then(|_| f.sync_all()))
        .and_then(|_| std::fs::rename(&tmp, file))
        .map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            OpError::failed(format!("{}: {e}", file.display()))
        })
}
