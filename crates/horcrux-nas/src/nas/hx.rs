//! NAS storage changes go through the privileged helper's typed operations, by way of `privops::call` (the one helper call of the NAS
//! crate): a root API runs them in-process (the switch off: same tools, same command lines), an API that runs as its own account
//! asks the helper daemon.
use horcrux_common::{Error, Result};
use horcrux_helper::proto::{Op, ProtoError};

pub fn bad(e: ProtoError) -> Error {
    Error::Validation(e.to_string())
}

/// One operation on a worker thread (the tool runs blocking).
pub async fn call(op: Op) -> Result<serde_json::Value> {
    crate::nas::privops::call(op).await
}

/// The text of a read-only answer; a refusal or failure is `None` (what the old code did when the tool failed).
pub async fn text(op: Op) -> Option<String> {
    call(op)
        .await
        .ok()
        .map(|v| v["text"].as_str().unwrap_or_default().to_string())
}
