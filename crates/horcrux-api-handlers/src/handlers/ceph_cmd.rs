//! The privileged Ceph calls of the API as typed helper operations (`ceph_admin_read`, `ceph_admin`, `ceph_osd_local`): in this process
//! for a root API (the switch off, nothing changes), over the socket for an API that runs as its own account.
use horcrux_helper::client;
use horcrux_helper::proto::{CephAct, CephRead, Code, Op, OsdLocal};

/// What a helper operation answered when it did not succeed.
#[derive(Debug, Clone)]
pub struct CmdError {
    pub code: Code,
    pub message: String,
}

impl std::fmt::Display for CmdError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

async fn call(op: Op) -> Result<serde_json::Value, CmdError> {
    tokio::task::spawn_blocking(move || client::backend().call(op))
        .await
        .map_err(|e| CmdError {
            code: Code::Failed,
            message: e.to_string(),
        })?
        .map_err(|e| CmdError {
            code: e.code,
            message: e.message,
        })
}

/// The JSON `ceph VERB -f json` printed.
pub async fn read(verb: CephRead) -> Result<serde_json::Value, CmdError> {
    let r = call(Op::CephAdminRead { verb }).await?;
    serde_json::from_str(r["text"].as_str().unwrap_or_default()).map_err(|e| CmdError {
        code: Code::Failed,
        message: format!("ceph {}: unreadable JSON: {e}", verb.as_str()),
    })
}

/// One change of the cluster; the text the tool printed.
pub async fn act(act: CephAct) -> Result<String, CmdError> {
    let r = call(Op::CephAdmin { act }).await?;
    Ok(r["out"].as_str().unwrap_or_default().to_string())
}

/// One change to an OSD of this node.
pub async fn local(act: OsdLocal) -> Result<serde_json::Value, CmdError> {
    call(Op::CephOsdLocal { act }).await
}

/// Is the data directory of this OSD on this node?
pub async fn osd_here(osd: u16) -> Result<bool, CmdError> {
    Ok(local(OsdLocal::Present { osd }).await?["present"]
        .as_bool()
        .unwrap_or(false))
}
