//! What the NAS asks the privileged helper for, and the one place it runs an unprivileged query.
//!
//! * accounts, paths and include files: the helper operations `nas_user`, `path_acl`, `config_install`, `config_remove`;
//! * services: `ServiceControl` (a unit the helper's policy lists) or, for a root API that runs the operations itself, by name;
//! * `probe`: unprivileged, read-only queries of a fixed list of programs. Nothing here changes the system.
use horcrux_common::{Error, Result};
use horcrux_helper::client;
use horcrux_helper::proto::{
    AclChange, ConfigName, ConfigTarget, ConfigText, NasName, NasOwner, NasUserAct, Op,
    ServiceName, ServiceUnit, ServiceVerb,
};
use serde_json::Value;
use std::process::Output;

/// One helper call off the async executor.
pub async fn call(op: Op) -> Result<Value> {
    tokio::task::spawn_blocking(move || client::backend().call(op))
        .await
        .map_err(|e| Error::Internal(e.to_string()))?
        .map_err(|e| Error::Internal(e.to_string()))
}

pub fn name(s: &str) -> Result<NasName> {
    NasName::new(s).map_err(|e| Error::Validation(e.to_string()))
}

pub async fn user(act: NasUserAct) -> Result<Value> {
    call(Op::NasUser { act }).await
}

/// Owner, group, mode and ACL of a path (below the NAS roots of the helper's policy).
pub async fn path_acl(
    path: &str,
    owner: Option<&str>,
    group: Option<&str>,
    mode: Option<u32>,
    recursive: bool,
    acl: Option<AclChange>,
) -> Result<()> {
    let own = |s: Option<&str>| {
        s.map(|s| NasOwner::new(s).map_err(|e| Error::Validation(e.to_string())))
            .transpose()
    };
    call(Op::PathAcl {
        path: horcrux_helper::proto::AbsPath::new(path)
            .map_err(|e| Error::Validation(e.to_string()))?,
        owner: own(owner)?,
        group: own(group)?,
        mode,
        recursive,
        acl,
    })
    .await
    .map(|_| ())
}

/// Parse an octal mode string (`755`, `0640`).
pub fn octal(mode: &str) -> Result<u32> {
    u32::from_str_radix(mode.trim_start_matches('0'), 8)
        .ok()
        .or((mode.trim_matches('0').is_empty()).then_some(0))
        .ok_or_else(|| Error::Validation(format!("not an octal mode: {mode}")))
}

pub async fn install(target: ConfigTarget, name: &str, text: &str) -> Result<()> {
    call(Op::ConfigInstall {
        target,
        name: ConfigName::new(name).map_err(|e| Error::Validation(e.to_string()))?,
        text: ConfigText::new(text).map_err(|e| Error::Validation(e.to_string()))?,
    })
    .await
    .map(|_| ())
}

pub async fn remove(target: ConfigTarget, name: &str) -> Result<()> {
    call(Op::ConfigRemove {
        target,
        name: ConfigName::new(name).map_err(|e| Error::Validation(e.to_string()))?,
    })
    .await
    .map(|_| ())
}

/// Service control by init name. `Ok(true)` when the init system reported success (for `status`: active).
pub async fn service(unit: &str, verb: ServiceVerb) -> Result<bool> {
    let op = match serde_json::from_value::<ServiceUnit>(unit.into()) {
        Ok(unit) => Op::ServiceControl { unit, verb },
        Err(_) if client::is_remote() => {
            return Err(Error::Internal(format!(
                "{unit} is not a unit the helper controls"
            )))
        }
        Err(_) => Op::ServiceControlLocal {
            name: ServiceName::new(unit).map_err(|e| Error::Validation(e.to_string()))?,
            verb,
        },
    };
    let v = call(op).await?;
    Ok(v["ok"] == true)
}

pub async fn running(unit: &str) -> bool {
    service(unit, ServiceVerb::Status).await.unwrap_or(false)
}

/// The programs `probe` may run: queries that change nothing.
const PROBE: &[&str] = &[
    "smbstatus",
    "smbd",
    "rpcinfo",
    "showmount",
    "exportfs",
    "getfacl",
    "nfs4_getfacl",
    "afpstats",
    "macusers",
    "netatalk",
    "afpd",
    "proftpd",
    "testparm",
    "ftpwho",
    "ftpcount",
    "nginx",
    "du",
    "find",
    "lsblk",
    "zpool",
    "df",
    "ps",
    "plutil",
    "plistutil",
    "smartctl",
];

/// Run one of the fixed query programs and return its output (the single place of the NAS crate that starts a program).
pub async fn probe(program: &str, args: &[&str]) -> std::io::Result<Output> {
    if !PROBE.contains(&program) {
        return Err(std::io::Error::other(format!(
            "{program} is not a probe program"
        )));
    }
    // `smartctl` is a probe only for the device scan; reading a disk's data and every test go through the helper
    if program == "smartctl" && args != ["--scan", "--json"] {
        return Err(std::io::Error::other(
            "smartctl is a probe for --scan --json only",
        ));
    }
    tokio::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .await
}

pub async fn probe_ok(program: &str, args: &[&str]) -> bool {
    probe(program, args)
        .await
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Is a process with this name running? Read from `/proc` (what `pgrep NAME` asks; no program is started). `exact` = `pgrep -x`.
pub fn process_running(name: &str, exact: bool) -> bool {
    let want: String = name.chars().take(15).collect();
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return false;
    };
    for e in dir.flatten() {
        let n = e.file_name();
        if !n.to_string_lossy().bytes().all(|c| c.is_ascii_digit()) {
            continue;
        }
        if let Ok(comm) = std::fs::read_to_string(e.path().join("comm")) {
            let comm = comm.trim_end();
            if (exact && comm == want) || (!exact && comm.contains(&want)) {
                return true;
            }
        }
    }
    false
}

/// SIGTERM to a session process of a NAS daemon: only a process whose name is one of `comms` (a pid taken from a list the daemon
/// printed could be reused by anything else by now). The system call is the caller's own: it works when the account may signal it.
pub fn terminate_session(pid: u32, comms: &[&str]) -> Result<()> {
    let comm = std::fs::read_to_string(format!("/proc/{pid}/comm"))
        .map_err(|e| Error::NotFound(format!("process {pid}: {e}")))?;
    if !comms.iter().any(|c| comm.trim_end().contains(c)) {
        return Err(Error::Validation(format!(
            "process {pid} is not a {} session",
            comms.join("/")
        )));
    }
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(pid as i32),
        nix::sys::signal::Signal::SIGTERM,
    )
    .map_err(|e| Error::Internal(format!("Failed to terminate {pid}: {e}")))
}

/// A share or module name as an include file name: lowercase letters, digits, `-`, `_`.
pub fn file_name(s: &str) -> String {
    s.to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(40)
        .collect()
}

/// `smartctl -j -a DEVICE` through the helper (reading S.M.A.R.T. data of a disk needs root): the tool's stdout and exit code.
pub async fn smart_info(device: &str) -> Result<(i32, String)> {
    use horcrux_helper::proto::{AbsPath, SmartVerb};
    let v = call(Op::DiskSmart {
        device: AbsPath::new(device).map_err(|e| Error::Validation(e.to_string()))?,
        verb: SmartVerb::Info {},
    })
    .await?;
    Ok((
        v["code"].as_i64().unwrap_or(-1) as i32,
        v["stdout"].as_str().unwrap_or_default().to_string(),
    ))
}
