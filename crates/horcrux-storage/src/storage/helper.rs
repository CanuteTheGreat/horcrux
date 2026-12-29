//! Storage changes go through the privileged helper's typed operations (`horcrux-helper`, family 3): a root API runs them
//! in-process, an API that runs as its own account asks the helper daemon. Nothing here composes a command line.
use horcrux_common::{Error, Result};
use horcrux_helper::client::{backend, HelperError};
use horcrux_helper::proto::{Code, Op, ProtoError, ZfsName, ZfsQuery};

pub(crate) fn map_err(e: HelperError) -> Error {
    if !e.unreachable && matches!(e.code, Code::Refused | Code::NeedsRoot) {
        // the policy said no: a fact about this node's setup (like a VM start the helper refuses), not a fault of the API
        return Error::NodeLacks {
            reason: "helper-policy",
            message: e.message,
            hint: "Storage changes the helper policy (/etc/horcrux/helper/policy.toml) does not allow are refused; see docs/HORCRUX-PRIVILEGES.md."
                .into(),
        };
    }
    Error::System(e.message)
}

pub(crate) fn bad(e: ProtoError) -> Error {
    Error::Validation(e.to_string())
}

/// One operation, blocking (callers on async code use [`call`]).
pub(crate) fn blocking(op: Op) -> Result<serde_json::Value> {
    backend().call(op).map_err(map_err)
}

pub(crate) async fn call(op: Op) -> Result<serde_json::Value> {
    tokio::task::spawn_blocking(move || blocking(op))
        .await
        .map_err(|e| Error::System(format!("storage helper call: {e}")))?
}

/// A read-only ZFS question; the tool's own text.
pub(crate) fn query_blocking(q: ZfsQuery) -> Result<String> {
    let v = blocking(Op::ZfsQuery { query: q })?;
    Ok(v["text"].as_str().unwrap_or_default().to_string())
}

pub(crate) async fn query(q: ZfsQuery) -> Result<String> {
    let v = call(Op::ZfsQuery { query: q }).await?;
    Ok(v["text"].as_str().unwrap_or_default().to_string())
}

pub(crate) fn zfs_name(s: &str) -> Result<ZfsName> {
    ZfsName::new(s).map_err(bad)
}
