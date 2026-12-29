//! The SAN tools run in the privileged helper (family 3): typed operations, answered with the tool's own status and text.
use super::iscsi::Run;
use horcrux_helper::client::backend;
use horcrux_helper::proto::{Op, ProtoError};
use std::time::Duration;

pub fn secs(t: Duration) -> u32 {
    t.as_secs().clamp(1, 600) as u32
}

pub fn bad(e: ProtoError) -> String {
    e.to_string()
}

/// One operation (blocking tool run on a worker thread); the helper's refusal or failure text as the error.
pub async fn call(op: Op) -> Result<serde_json::Value, String> {
    tokio::task::spawn_blocking(move || backend().call(op).map_err(|e| e.message))
        .await
        .map_err(|e| format!("helper call: {e}"))?
}

/// An operation that answers with a tool run (`ok`, `stdout`, `stderr`).
pub async fn raw(op: Op) -> Result<Run, String> {
    let v = call(op).await?;
    Ok(Run {
        ok: v["ok"].as_bool().unwrap_or(false),
        stdout: v["stdout"].as_str().unwrap_or_default().to_string(),
        stderr: v["stderr"].as_str().unwrap_or_default().to_string(),
    })
}
