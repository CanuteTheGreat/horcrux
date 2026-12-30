//! Storage changes go through the privileged helper's typed operations (`horcrux-helper`, family 3): a root API runs them
//! in-process, an API that runs as its own account asks the helper daemon. Nothing here composes a command line.
use horcrux_common::{Error, Result};
use horcrux_helper::client::{backend, HelperError};
use horcrux_helper::proto::{
    AbsPath, Code, GlusterWhat, ImageFormat, LvName, LvmActivation, LvmWhat, MountHost, MountShare,
    MountSpec, Op, ProtoError, SnapLabel, VgName, ZfsName, ZfsQuery,
};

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

pub(crate) fn abs(p: &str) -> Result<AbsPath> {
    AbsPath::new(p).map_err(bad)
}

pub(crate) fn host(s: &str) -> Result<MountHost> {
    MountHost::new(s).map_err(bad)
}

pub(crate) fn share(s: &str) -> Result<MountShare> {
    MountShare::new(s).map_err(bad)
}

/// A new qcow2 volume of `size_gb` GiB.
pub(crate) async fn image_create_qcow2(path: &str, size_gb: u64) -> Result<()> {
    call(Op::ImageCreate {
        path: abs(path)?,
        format: ImageFormat::Qcow2,
        size_bytes: size_gb.saturating_mul(1024 * 1024 * 1024),
        backing: None,
        backing_format: None,
        vm_id: None,
    })
    .await
    .map(|_| ())
}

/// The virtual size, in bytes, of an image (`qemu-img info`).
pub(crate) async fn image_virtual_size(path: &str) -> Result<u64> {
    let v = call(Op::ImageInfo { path: abs(path)? }).await?;
    v["text"]
        .as_str()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(t).ok())
        .and_then(|v| v["virtual-size"].as_u64())
        .ok_or_else(|| Error::System(format!("no virtual size for {path}")))
}

/// A qcow2 image on top of `backing` (a copy-on-write snapshot file).
pub(crate) async fn image_on_top_of(path: &str, backing: &str) -> Result<()> {
    let size = image_virtual_size(backing).await?;
    call(Op::ImageCreate {
        path: abs(path)?,
        format: ImageFormat::Qcow2,
        size_bytes: size,
        backing: Some(abs(backing)?),
        backing_format: Some(ImageFormat::Qcow2),
        vm_id: None,
    })
    .await
    .map(|_| ())
}

pub(crate) async fn image_delete(path: &str) -> Result<()> {
    call(Op::ImageDelete { path: abs(path)? }).await.map(|_| ())
}

/// A qcow2 internal snapshot: taken, or applied.
pub(crate) async fn image_snapshot(path: &str, snap: &str, apply: bool) -> Result<()> {
    call(Op::ImageSnapshot {
        path: abs(path)?,
        snap: SnapLabel::new(snap).map_err(bad)?,
        apply,
        delete: false,
    })
    .await
    .map(|_| ())
}

pub(crate) async fn mount(spec: MountSpec, target: &str) -> Result<()> {
    call(Op::Mount {
        spec,
        target: abs(target)?,
    })
    .await
    .map(|_| ())
}

pub(crate) async fn umount(target: &str) -> Result<()> {
    call(Op::Umount {
        target: abs(target)?,
    })
    .await
    .map(|_| ())
}

pub(crate) async fn gluster(server: &str, what: GlusterWhat) -> Result<String> {
    let v = call(Op::GlusterQuery {
        server: host(server)?,
        what,
    })
    .await?;
    Ok(v["text"].as_str().unwrap_or_default().to_string())
}

/// Whether the node can write below `dir` (a mount just made): a 1 MiB image made and removed by the helper.
pub(crate) async fn write_probe(dir: &str) -> Result<()> {
    let p = format!(
        "{}/.horcrux-probe-{}.img",
        dir.trim_end_matches('/'),
        uuid::Uuid::new_v4()
    );
    call(Op::ImageCreate {
        path: abs(&p)?,
        format: ImageFormat::Raw,
        size_bytes: 1024 * 1024,
        backing: None,
        backing_format: None,
        vm_id: None,
    })
    .await?;
    image_delete(&p).await
}

/// A fresh directory for a trial mount, below the mount root the helper's policy names by default.
pub(crate) fn test_mount_dir(kind: &str) -> String {
    let base = std::env::var("HORCRUX_DATA_DIR").unwrap_or_else(|_| "/var/lib/horcrux".into());
    format!(
        "{}/mnt/test/{}-{}",
        base.trim_end_matches('/'),
        kind,
        uuid::Uuid::new_v4()
    )
}

pub(crate) fn vg(s: &str) -> Result<VgName> {
    VgName::new(s).map_err(bad)
}

pub(crate) fn lv(s: &str) -> Result<LvName> {
    LvName::new(s).map_err(bad)
}

pub(crate) async fn lvm_query(q: LvmWhat) -> Result<String> {
    let v = call(Op::LvmQuery { query: q }).await?;
    Ok(v["text"].as_str().unwrap_or_default().to_string())
}

pub(crate) fn lvm_query_blocking(q: LvmWhat) -> Result<String> {
    let v = blocking(Op::LvmQuery { query: q })?;
    Ok(v["text"].as_str().unwrap_or_default().to_string())
}

pub(crate) async fn lv_activate(vgn: &str, lvn: &str, mode: LvmActivation) -> Result<()> {
    call(Op::LvActivate {
        vg: vg(vgn)?,
        lv: lv(lvn)?,
        mode,
    })
    .await
    .map(|_| ())
}
// ---- Ceph RBD ----

pub(crate) fn rbd_pool(s: &str) -> Result<horcrux_helper::proto::RbdPoolPath> {
    horcrux_helper::proto::RbdPoolPath::new(s).map_err(bad)
}

pub(crate) fn rbd_name(s: &str) -> Result<horcrux_helper::proto::RbdName> {
    horcrux_helper::proto::RbdName::new(s).map_err(bad)
}

pub(crate) fn snap(s: &str) -> Result<SnapLabel> {
    SnapLabel::new(s).map_err(bad)
}

/// A read-only Ceph question; the tool's own text.
pub(crate) async fn ceph_query(q: horcrux_helper::proto::CephQuery) -> Result<String> {
    let v = call(Op::CephQuery { query: q }).await?;
    Ok(v["text"].as_str().unwrap_or_default().to_string())
}

pub(crate) fn ceph_query_blocking(q: horcrux_helper::proto::CephQuery) -> Result<String> {
    let v = blocking(Op::CephQuery { query: q })?;
    Ok(v["text"].as_str().unwrap_or_default().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What `run_tool` used to prove for the storage tools: a failure reaches the caller with the tool's own words.
    #[test]
    fn run_tool_reports_what_failed_and_why() {
        let failed = map_err(HelperError {
            code: Code::Failed,
            message: "zfs snapshot: pool is busy".into(),
            unreachable: false,
        });
        assert!(failed.to_string().contains("pool is busy"), "{failed}");
        let refused = map_err(HelperError {
            code: Code::Refused,
            message: "hxsys is not below a ZFS root the policy allows".into(),
            unreachable: false,
        });
        assert!(
            refused.to_string().contains("not below a ZFS root"),
            "{refused}"
        );
        let gone = map_err(HelperError {
            code: Code::Failed,
            message: "hx-no-such-storage-tool: not found".into(),
            unreachable: true,
        });
        assert!(
            gone.to_string().contains("hx-no-such-storage-tool"),
            "{gone}"
        );
    }
}
