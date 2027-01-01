//! Calls to the privileged helper's typed storage operations from the VM code (clone, snapshot, resize, hot-plug clean-up). A root
//! API runs them in-process (switch off: the same tools as before); an API without root asks the helper daemon. Nothing here
//! composes a command line: every value goes into a typed operation that the helper validates again.
use horcrux_common::{Error, Result};
use horcrux_helper::client::{backend, HelperError};
use horcrux_helper::proto::{
    AbsPath, Code, ImageFormat, LvName, Op, ProtoError, SnapLabel, VgName, VmId, ZfsName,
};

fn map_err(e: HelperError) -> Error {
    if !e.unreachable && matches!(e.code, Code::Refused | Code::NeedsRoot) {
        return Error::NodeLacks {
            reason: "helper-policy",
            message: e.message,
            hint: "The helper policy (/etc/horcrux/helper/policy.toml) does not allow this storage change; see docs/HORCRUX-PRIVILEGES.md."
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
        .map_err(|e| Error::System(format!("helper call: {e}")))?
}

/// As [`call`], for an operation that runs for hours (the client's usual 900 s would cut it).
pub(crate) async fn call_within(op: Op, limit: std::time::Duration) -> Result<serde_json::Value> {
    tokio::task::spawn_blocking(move || backend().call_within(op, limit).map_err(map_err))
        .await
        .map_err(|e| Error::System(format!("helper call: {e}")))?
}

pub(crate) fn abs(p: impl AsRef<std::path::Path>) -> Result<AbsPath> {
    AbsPath::new(&p.as_ref().to_string_lossy()).map_err(bad)
}
pub(crate) fn vm_id(s: &str) -> Result<VmId> {
    VmId::new(s).map_err(bad)
}
pub(crate) fn snap(s: &str) -> Result<SnapLabel> {
    SnapLabel::new(s).map_err(bad)
}
pub(crate) fn zfs(s: &str) -> Result<ZfsName> {
    ZfsName::new(s).map_err(bad)
}
pub(crate) fn vg(s: &str) -> Result<VgName> {
    VgName::new(s).map_err(bad)
}
pub(crate) fn lv(s: &str) -> Result<LvName> {
    LvName::new(s).map_err(bad)
}

/// `qemu-img convert -O <format> src dst` (the new image is recorded for `vm`).
pub(crate) async fn convert(
    src: &std::path::Path,
    dst: &std::path::Path,
    format: ImageFormat,
    vm: Option<&str>,
    src_format: Option<ImageFormat>,
    from_snapshot: Option<&str>,
) -> Result<()> {
    call(Op::ImageConvert {
        src: abs(src)?,
        dst: abs(dst)?,
        format,
        vm_id: vm.map(vm_id).transpose()?,
        src_format: src_format.map(Into::into),
        from_snapshot: from_snapshot.map(snap).transpose()?,
        progress: false,
    })
    .await
    .map(|_| ())
}

/// The image's `qemu-img info` as JSON.
pub(crate) async fn image_info(path: &std::path::Path) -> Result<serde_json::Value> {
    let v = call(Op::ImageInfo { path: abs(path)? }).await?;
    v["text"]
        .as_str()
        .and_then(|t| serde_json::from_str(t).ok())
        .ok_or_else(|| Error::System(format!("no image info for {}", path.display())))
}
