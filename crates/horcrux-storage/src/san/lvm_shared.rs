//! Shared LVM on a SAN LUN: lvmlockd with sanlock leases on the LUN itself.
//!
//! Every node runs `lvmlockd` + `sanlock` with a cluster-unique sanlock
//! `host_id` (1..2000, see [`super::pick_host_id`]). Horcrux owns
//! `/etc/lvm/lvmlocal.conf` on such nodes (`use_lvmlockd = 1` and the
//! host id) and, only on test beds without a watchdog device,
//! `/etc/sanlock/sanlock.conf`. The VG is created once with
//! `vgcreate --shared --locktype sanlock`, every node runs
//! `vgchange --lockstart`, and LVs are activated exclusively (`-aey`) on
//! the node that uses them, so two nodes can never write one LV at once.
//!
//! Removing a volume can first zero it (`wipe_removed`) and/or discard its
//! extents (`discard_removed`), per storage.

use super::hx;
use horcrux_helper::proto::{LvmName, Op, SanConf};
use std::time::Duration;

pub const HEADER: &str =
    "# Managed by Horcrux (shared LVM on SAN storage). Do not edit: changes are overwritten.";
pub const LVMLOCAL_PATH: &str = "/etc/lvm/lvmlocal.conf";
pub const SANLOCK_CONF_PATH: &str = "/etc/sanlock/sanlock.conf";

/// Write `lvmlocal.conf` for this node's sanlock host id (the helper renders and owns it); true when it changed.
pub async fn write_lvmlocal(host_id: u16) -> Result<bool, String> {
    let v = hx::call(Op::SanConfWrite {
        conf: SanConf::Lvmlocal { host_id },
    })
    .await?;
    Ok(v["changed"].as_bool().unwrap_or(false))
}

/// `sanlock.conf`: written only when the watchdog is off, removed (the packaged one restored) when it is on.
pub async fn write_sanlock(watchdog: bool) -> Result<bool, String> {
    let v = hx::call(Op::SanConfWrite {
        conf: SanConf::Sanlock { watchdog },
    })
    .await?;
    Ok(v["changed"].as_bool().unwrap_or(false))
}

/// `vgs --noheadings -o vg_name,vg_lock_type,vg_lock_args <vg>` -> lock type
/// (`sanlock`, `dlm`, `none`/empty).
pub fn parse_vg_lock_type(text: &str, vg: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let mut it = l.split_whitespace();
        (it.next() == Some(vg)).then(|| it.next().unwrap_or("none").to_string())
    })
}

/// What to do to a volume before `lvremove`, per the storage's options.
/// Each entry is a full argv.
pub fn removal_steps(lv_path: &str, wipe: bool, discard: bool) -> Vec<Vec<String>> {
    let mut v = Vec::new();
    if wipe {
        // BLKZEROOUT: the kernel writes zeroes (or uses WRITE SAME/ZEROES).
        v.push(vec![
            "blkdiscard".into(),
            "--zeroout".into(),
            lv_path.into(),
        ]);
    }
    if discard {
        v.push(vec!["blkdiscard".into(), lv_path.into()]);
    }
    v
}

/// Is `blkdiscard`'s failure only "the device cannot discard"? Then the
/// removal goes on (discard is best effort; a wipe failure is not).
pub fn discard_unsupported(stderr: &str) -> bool {
    stderr.contains("Operation not supported") || stderr.contains("BLKDISCARD ioctl failed")
}

fn vgn(s: &str) -> Result<LvmName, String> {
    LvmName::new(s).map_err(hx::bad)
}

fn fail(what: &str, r: &super::iscsi::Run) -> String {
    format!("{what}: {}", r.stderr.trim())
}

/// The VG's lock type, `None` when the VG is not visible here.
pub async fn vg_lock_type(vg: &str, t: Duration) -> Result<Option<String>, String> {
    let r = hx::raw(Op::LvmVgLockType {
        vg: vgn(vg)?,
        timeout_secs: hx::secs(t),
    })
    .await?;
    if !r.ok {
        return Ok(None);
    }
    Ok(parse_vg_lock_type(&r.stdout, vg))
}

/// Create the shared VG on `dev` (once, from one node). The helper only does it on a disk that passes its guard.
pub async fn create_shared_vg(vg: &str, dev: &str, t: Duration) -> Result<(), String> {
    let r = hx::raw(Op::LvmVgCreateShared {
        vg: vgn(vg)?,
        device: horcrux_helper::proto::AbsPath::new(dev).map_err(hx::bad)?,
        timeout_secs: hx::secs(t),
    })
    .await?;
    if !r.ok {
        return Err(fail("vgcreate --shared", &r));
    }
    Ok(())
}

/// Join this node to the VG's lockspace (idempotent).
pub async fn lockstart(vg: &str, t: Duration) -> Result<(), String> {
    let r = hx::raw(Op::LvmLock {
        vg: vgn(vg)?,
        start: true,
        timeout_secs: hx::secs(t),
    })
    .await?;
    if r.ok || r.stderr.contains("already started") || r.stdout.contains("already started") {
        Ok(())
    } else {
        Err(fail("vgchange --lockstart", &r))
    }
}

/// Leave the VG's lockspace on this node (storage removed here).
pub async fn lockstop(vg: &str, t: Duration) -> Result<(), String> {
    let r = hx::raw(Op::LvmLock {
        vg: vgn(vg)?,
        start: false,
        timeout_secs: hx::secs(t),
    })
    .await?;
    if r.ok {
        Ok(())
    } else {
        Err(fail("vgchange --lockstop", &r))
    }
}

async fn activate(vg: &str, lv: &str, active: bool, t: Duration) -> Result<(), String> {
    let r = hx::raw(Op::LvmActivate {
        vg: vgn(vg)?,
        lv: vgn(lv)?,
        active,
        timeout_secs: hx::secs(t),
    })
    .await?;
    if r.ok {
        Ok(())
    } else {
        Err(fail(
            &format!("lvchange {} {vg}/{lv}", if active { "-aey" } else { "-an" }),
            &r,
        ))
    }
}

/// Activate an LV exclusively on this node (`-aey`); a shared VG refuses while another node holds it.
pub async fn activate_exclusive(vg: &str, lv: &str, t: Duration) -> Result<(), String> {
    activate(vg, lv, true, t).await
}

pub async fn deactivate(vg: &str, lv: &str, t: Duration) -> Result<(), String> {
    activate(vg, lv, false, t).await
}

/// Zero and/or discard an active LV before it is removed (the helper refuses an LV that is open or a running VM's).
pub async fn scrub_before_remove(
    lv_path: &str,
    wipe: bool,
    discard: bool,
    t: Duration,
) -> Result<(), String> {
    if !wipe && !discard {
        return Ok(());
    }
    // `/dev/<vg>/<lv>`
    let mut it = lv_path.trim_start_matches("/dev/").splitn(2, '/');
    let (vg, lv) = (it.next().unwrap_or(""), it.next().unwrap_or(""));
    hx::call(Op::LvmScrub {
        vg: vgn(vg)?,
        lv: vgn(lv)?,
        wipe,
        discard,
        timeout_secs: hx::secs(t),
    })
    .await
    .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vg_lock_type_parse() {
        let t = "  vg_san   sanlock\n  vg_local\n";
        assert_eq!(parse_vg_lock_type(t, "vg_san").as_deref(), Some("sanlock"));
        assert_eq!(parse_vg_lock_type(t, "vg_local").as_deref(), Some("none"));
        assert_eq!(parse_vg_lock_type(t, "vg_x"), None);
    }

    #[test]
    fn removal_order() {
        assert!(removal_steps("/dev/vg/lv", false, false).is_empty());
        assert_eq!(
            removal_steps("/dev/vg/lv", true, true),
            vec![
                vec![
                    "blkdiscard".to_string(),
                    "--zeroout".into(),
                    "/dev/vg/lv".into()
                ],
                vec!["blkdiscard".to_string(), "/dev/vg/lv".into()],
            ]
        );
        assert!(discard_unsupported(
            "blkdiscard: /dev/vg/lv: BLKDISCARD ioctl failed: Operation not supported"
        ));
        assert!(!discard_unsupported("blkdiscard: cannot open /dev/vg/lv"));
    }
}
