//! Backup work that needs rights the API account does not have (writing archives into the backup directories, unpacking them,
//! copying VM disks) goes through the privileged helper's typed operations (`horcrux-helper`, family 3): a root API runs them
//! in-process, an API that runs as its own account asks the helper daemon. Nothing here composes a command line.
use horcrux_common::{Error, Result};
use horcrux_helper::client::{backend, HelperError};
use horcrux_helper::proto::{AbsPath, ArchiveCompression, Code, Op, ProtoError};
use std::path::Path;

pub(crate) fn map_err(e: HelperError) -> Error {
    if !e.unreachable && matches!(e.code, Code::Refused | Code::NeedsRoot) {
        return Error::NodeLacks {
            reason: "helper-policy",
            message: e.message,
            hint: "Backup paths the helper policy (/etc/horcrux/helper/policy.toml, backup_roots) does not allow are refused; see docs/HORCRUX-PRIVILEGES.md."
                .into(),
        };
    }
    if super::archive::is_out_of_space(&e.message) {
        return Error::Conflict(
            "the backup storage ran out of space while writing the backup; free up space or choose another storage and try again"
                .to_string(),
        );
    }
    Error::System(e.message)
}

pub(crate) fn bad(e: ProtoError) -> Error {
    Error::Validation(e.to_string())
}

/// One operation, blocking (callers on async code use `spawn_blocking`).
pub(crate) fn call(op: Op) -> Result<serde_json::Value> {
    backend().call(op).map_err(map_err)
}

pub(crate) async fn call_async(op: Op) -> Result<serde_json::Value> {
    tokio::task::spawn_blocking(move || call(op))
        .await
        .map_err(|e| Error::System(format!("backup helper call: {e}")))?
}

pub(crate) fn abs(p: &Path) -> Result<AbsPath> {
    AbsPath::new(&p.to_string_lossy()).map_err(bad)
}

pub(crate) fn compression(c: &super::Compression) -> ArchiveCompression {
    match c {
        super::Compression::Gzip => ArchiveCompression::Gzip,
        super::Compression::Lzo => ArchiveCompression::Lzo,
        super::Compression::Zstd => ArchiveCompression::Zstd,
        super::Compression::None | super::Compression::Dedup => ArchiveCompression::None,
    }
}

/// A scratch directory (`.stage-*` or `.unpack-*`) the helper makes for the API.
pub(crate) async fn scratch(path: &Path) -> Result<()> {
    call_async(Op::BackupScratch { path: abs(path)? })
        .await
        .map(|_| ())
}

pub(crate) fn scratch_remove_blocking(path: &Path) {
    if let Ok(p) = abs(path) {
        let _ = call(Op::BackupScratchRemove { path: p });
    }
}

/// Remove an archive (or its `.partial`).
pub(crate) async fn delete(path: &Path) -> Result<()> {
    call_async(Op::BackupDelete { path: abs(path)? })
        .await
        .map(|_| ())
}
