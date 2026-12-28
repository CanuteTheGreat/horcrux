//! Run QEMU as an account of its own instead of root. The code lives in `horcrux-isolate` (shared with the root helper, see
//! `horcrux-helper`); this module re-exports it under the old path and routes what needs root through the helper when horcrux-api
//! does not run as root (`HORCRUX_HELPER=on`): releasing grants, hot-plug grants. Starting and stopping QEMU and creating taps
//! go through `vm::qemu` the same way.
pub use horcrux_isolate::*;

use horcrux_helper::client::{backend, is_remote};
use horcrux_helper::proto::{AbsPath, Op, VmId};
use std::path::Path;

fn via_helper(op: Op) -> Result<(), String> {
    match backend().call(op) {
        Ok(_) => Ok(()),
        // a VM the helper did not start (not isolated, not running): nothing to grant or release, as before
        Err(e) if e.code == horcrux_helper::proto::Code::Refused => {
            tracing::debug!("helper: {}", e.message);
            Ok(())
        }
        Err(e) => Err(e.message),
    }
}

fn vm(id: &str) -> Option<VmId> {
    VmId::new(id).ok()
}

/// Remove every ACL entry a VM's account was given. Idempotent.
pub fn release(vm_id: &str) {
    if !is_remote() {
        return horcrux_isolate::release(vm_id);
    }
    if let Some(v) = vm(vm_id) {
        if let Err(e) = via_helper(Op::VmRelease { vm_id: v }) {
            tracing::warn!("VM {vm_id}: could not release its grants: {e}");
        }
    }
}

/// A VM that is gone for good: release its grants, forget its start status, give its account back.
pub fn forget(vm_id: &str) {
    if !is_remote() {
        return horcrux_isolate::forget(vm_id);
    }
    if let Some(v) = vm(vm_id) {
        if let Err(e) = via_helper(Op::VmForget { vm_id: v }) {
            tracing::warn!("VM {vm_id}: could not forget it: {e}");
        }
    }
    let _ = std::fs::remove_file(horcrux_isolate::status_file(vm_id));
}

fn access(a: Access) -> horcrux_helper::proto::Access {
    match a {
        Access::Ro => horcrux_helper::proto::Access::Ro,
        Access::Rw => horcrux_helper::proto::Access::Rw,
    }
}

pub fn grant_running(vm_id: &str, path: &Path, a: Access) -> Result<(), String> {
    if !is_remote() {
        return horcrux_isolate::grant_running(vm_id, path, a);
    }
    let p = AbsPath::new(&path.to_string_lossy()).map_err(|e| e.to_string())?;
    let v = vm(vm_id).ok_or("not a VM id")?;
    via_helper(Op::VmGrant {
        vm_id: v,
        path: p,
        access: access(a),
    })
}

pub fn grant_for_socket(qmp: &Path, path: &Path, a: Access) -> Result<(), String> {
    if !is_remote() {
        return horcrux_isolate::grant_for_socket(qmp, path, a);
    }
    let q = AbsPath::new(&qmp.to_string_lossy()).map_err(|e| e.to_string())?;
    let p = AbsPath::new(&path.to_string_lossy()).map_err(|e| e.to_string())?;
    via_helper(Op::VmGrantViaSocket {
        qmp: q,
        path: p,
        access: access(a),
    })
}

pub fn grant_usb_for_vm(vm_id: &str, vid_hex: &str, pid_hex: &str) -> Result<(), String> {
    if !is_remote() {
        return horcrux_isolate::grant_usb_for_vm(vm_id, vid_hex, pid_hex);
    }
    let h =
        |s: &str| u16::from_str_radix(s.trim_start_matches("0x"), 16).map_err(|e| e.to_string());
    let v = vm(vm_id).ok_or("not a VM id")?;
    via_helper(Op::VmGrantUsb {
        vm_id: v,
        vendor: h(vid_hex)?,
        product: h(pid_hex)?,
    })
}

/// The (uid, gid) a new tap of this VM must belong to when it is made in this process (a root API); `None` when the VM is not
/// isolated. In tests the fake `ip` expects the plain command.
pub fn tap_owner(vm_id: &str) -> Option<(u32, u32)> {
    if cfg!(test) || !horcrux_isolate::enabled() {
        return None;
    }
    horcrux_isolate::account_for(vm_id)
        .ok()
        .map(|a| (a.uid, a.gid))
}
