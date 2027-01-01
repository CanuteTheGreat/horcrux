//! Changes the directory code makes to the machine go through the privileged helper's typed operations (`horcrux-helper`): a root
//! API runs them in-process (the switch off, today's behaviour), an API that runs as its own account asks the helper daemon.
//! Nothing here composes a command line. Questions are in `probe.rs`.
use horcrux_common::{Error, Result};
use horcrux_helper::client::{backend, HelperError};
use horcrux_helper::proto::{
    Code, DirectoryDomain, DirectoryOu, DirectoryPassword, DirectoryUser, KeytabName, KrbEnctype,
    KrbPrincipal, MachineVerb, Op, ProtoError, ServiceUnit, ServiceVerb,
};

pub(crate) fn map_err(e: HelperError) -> Error {
    if !e.unreachable && matches!(e.code, Code::Refused | Code::NeedsRoot) {
        // the policy said no: a fact about this node's setup, not a fault of the API
        return Error::NodeLacks {
            reason: "helper-policy",
            message: e.message,
            hint: "Directory changes the helper policy (/etc/horcrux/helper/policy.toml) does not allow (directory_domains, services) are refused; see docs/HORCRUX-PRIVILEGES.md."
                .into(),
        };
    }
    Error::System(e.message)
}

pub(crate) fn bad(e: ProtoError) -> Error {
    Error::Validation(e.to_string())
}

pub(crate) async fn call(op: Op) -> Result<serde_json::Value> {
    tokio::task::spawn_blocking(move || backend().call(op).map_err(map_err))
        .await
        .map_err(|e| Error::System(format!("directory helper call: {e}")))?
}

/// The tool's own answer of a `{ok, stdout, stderr}` reply: `Ok(stdout)` or its error text.
pub(crate) fn tool_result(v: &serde_json::Value, what: &str) -> Result<String> {
    if v["ok"] == true {
        Ok(v["stdout"].as_str().unwrap_or_default().to_string())
    } else {
        Err(Error::Internal(format!(
            "{what}: {}",
            v["stderr"].as_str().unwrap_or_default().trim()
        )))
    }
}

pub(crate) async fn join(
    domain: &str,
    user: &str,
    password: &str,
    ou: Option<&str>,
    no_dns_updates: bool,
) -> Result<()> {
    let v = call(Op::DirectoryJoin {
        domain: DirectoryDomain::new(domain).map_err(bad)?,
        admin_user: DirectoryUser::new(user).map_err(bad)?,
        password: DirectoryPassword::new(password).map_err(bad)?,
        computer_ou: ou.map(|o| DirectoryOu::new(o).map_err(bad)).transpose()?,
        no_dns_updates,
    })
    .await?;
    tool_result(&v, "Domain join failed").map(|_| ())
}

pub(crate) async fn leave() -> Result<()> {
    let v = call(Op::DirectoryLeave {}).await?;
    tool_result(&v, "Domain leave failed").map(|_| ())
}

pub(crate) async fn machine(verb: MachineVerb, what: &str) -> Result<()> {
    let v = call(Op::DirectoryMachine { verb }).await?;
    tool_result(&v, what).map(|_| ())
}

/// A service verb; `Ok(true)` when the init system says it worked (for `Status`: the service runs).
pub(crate) async fn service(unit: ServiceUnit, verb: ServiceVerb) -> Result<bool> {
    let v = call(Op::ServiceControl { unit, verb }).await?;
    Ok(v["ok"] == true)
}

/// The helper's name of a keytab path: `/etc/krb5.keytab` is `system`, `/etc/horcrux/keytabs/NAME.keytab` is `NAME`. Any other
/// path is not a keytab the helper keeps.
pub(crate) fn keytab_name(path: &str) -> Result<KeytabName> {
    if path == "/etc/krb5.keytab" {
        return KeytabName::new("system").map_err(bad);
    }
    path.strip_prefix("/etc/horcrux/keytabs/")
        .and_then(|n| n.strip_suffix(".keytab"))
        .ok_or_else(|| {
            Error::Validation(format!(
                "{path:?} is not a keytab Horcrux keeps: use /etc/krb5.keytab or /etc/horcrux/keytabs/NAME.keytab"
            ))
        })
        .and_then(|n| KeytabName::new(n).map_err(bad))
}

pub(crate) fn principal(p: &str) -> Result<KrbPrincipal> {
    KrbPrincipal::new(p).map_err(bad)
}

pub(crate) fn enctype(name: &str) -> Result<KrbEnctype> {
    serde_json::from_value(serde_json::Value::String(name.to_string()))
        .map_err(|_| Error::Validation(format!("unknown encryption type {name:?}")))
}

pub(crate) async fn keytab_install(
    keytab: &str,
    principal_name: &str,
    password: &str,
    enctypes: Vec<KrbEnctype>,
) -> Result<()> {
    call(Op::KeytabInstall {
        name: keytab_name(keytab)?,
        principal: principal(principal_name)?,
        password: DirectoryPassword::new(password).map_err(bad)?,
        kvno: 1,
        enctypes,
    })
    .await
    .map(|_| ())
}

pub(crate) async fn keytab_remove(keytab: &str, principal_name: &str) -> Result<()> {
    call(Op::KeytabRemove {
        name: keytab_name(keytab)?,
        principal: principal(principal_name)?,
    })
    .await
    .map(|_| ())
}

pub(crate) async fn keytab_list(keytab: &str) -> Result<Vec<String>> {
    let v = call(Op::KeytabList {
        name: keytab_name(keytab)?,
    })
    .await?;
    Ok(v["entries"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|e| e.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default())
}
