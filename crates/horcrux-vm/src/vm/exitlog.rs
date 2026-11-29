//! Why a VM's QEMU ended on its own, kept for the operator.
//!
//! A daemonized QEMU writes its error messages to its `-D` log only (see
//! `qemu::qemu_log`). When the start check or the status check finds the
//! process gone while the VM should be running, the reason is taken from that
//! log and stored next to the VM's other files (`<disk>.last-exit.json`), so
//! the API (`GET /api/vms/:id/last-exit`) and the VM page can say why it
//! stopped. The next start clears it.
use horcrux_common::VmLastExit;
use std::path::{Path, PathBuf};

/// At most this many QEMU message lines are kept.
const MAX_LINES: usize = 8;

pub fn path(disk: &Path) -> PathBuf {
    disk.with_extension("last-exit.json")
}

/// QEMU's own messages in a `-D` log, oldest first. QEMU prefixes them with
/// its program name (`qemu-system-x86_64: ...`, `qemu: hardware error: ...`);
/// the CPU register dump a hardware error appends and `-d guest_errors`
/// chatter are left out.
pub fn messages(log: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for l in log.lines() {
        let l = l.trim();
        if !l.starts_with("qemu") || out.iter().any(|o| o == l) {
            continue;
        }
        out.push(l.chars().take(400).collect());
    }
    if out.len() > MAX_LINES {
        // The first lines name the cause; the last say how it ended.
        let tail = out.split_off(out.len() - 2);
        out.truncate(MAX_LINES - 2);
        out.extend(tail);
    }
    out
}

/// The one-line reason: the first message without the program prefix.
pub fn reason(lines: &[String]) -> Option<String> {
    let first = lines.first()?;
    let r = match first.split_once(": ") {
        Some((prog, rest)) if prog.starts_with("qemu") && !rest.is_empty() => rest,
        _ => first.as_str(),
    };
    Some(r.to_string())
}

/// Build the record from QEMU's log text (None when it holds no message).
pub fn from_log(
    log_text: &str,
    log_path: &str,
    during_start: bool,
    has_passthrough: bool,
) -> Option<VmLastExit> {
    let lines = messages(log_text);
    let reason = reason(&lines)?;
    Some(VmLastExit {
        at: chrono::Utc::now().to_rfc3339(),
        reason,
        lines,
        during_start,
        has_passthrough,
        log: Some(log_path.to_string()),
    })
}

/// Read QEMU's log at `log_path` and keep the reason next to `disk`.
/// Returns what was stored (None: the log said nothing, e.g. the guest
/// powered itself off).
pub fn record(
    disk: &Path,
    log_path: &str,
    during_start: bool,
    has_passthrough: bool,
) -> Option<VmLastExit> {
    let text = std::fs::read(log_path)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    let e = from_log(&text, log_path, during_start, has_passthrough)?;
    if let Ok(j) = serde_json::to_vec_pretty(&e) {
        if let Err(err) = std::fs::write(path(disk), j) {
            tracing::warn!(
                "could not keep the exit reason at {}: {err}",
                path(disk).display()
            );
        }
    }
    Some(e)
}

pub fn read(disk: &Path) -> Option<VmLastExit> {
    std::fs::read(path(disk))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
}

pub fn clear(disk: &Path) {
    let _ = std::fs::remove_file(path(disk));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What QEMU 10 wrote when a VFIO DMA mapping failed.
    const VFIO_ABORT: &str = "qemu-system-x86_64: vfio_container_dma_map(0x55a796c5ece0, 0x384000000000, 0x8000000, 0x7f6713fff000) = -22 (Invalid argument)\n\
qemu: hardware error: vfio: DMA mapping failed, unable to continue\n\
CPU #0:\n\
RAX=00000000e0000000 RBX=0000000000000027 RCX=0000000000020004 RDX=0000000000000027\n\
ES =0030 0000000000000000 ffffffff 00c09300 DPL=0 DS   [-WA]\n\
XMM14=0000000000000000 0000000000000000 XMM15=0000000000000000 0000000000000000\n";

    #[test]
    fn the_cause_is_read_from_the_head_not_the_register_dump() {
        let l = messages(VFIO_ABORT);
        assert_eq!(l.len(), 2, "{l:?}");
        assert!(l[1].starts_with("qemu: hardware error: vfio: DMA mapping failed"));
        assert_eq!(
            reason(&l).unwrap(),
            "vfio_container_dma_map(0x55a796c5ece0, 0x384000000000, 0x8000000, 0x7f6713fff000) = -22 (Invalid argument)"
        );
        let e = from_log(VFIO_ABORT, "/run/x.qemu.log", true, true).unwrap();
        assert!(e.during_start && e.has_passthrough);
        assert_eq!(e.log.as_deref(), Some("/run/x.qemu.log"));
    }

    #[test]
    fn a_log_without_qemu_messages_is_no_reason() {
        assert!(from_log("", "l", false, false).is_none());
        assert!(from_log("Invalid read at addr 0x0, size 4\n", "l", false, false).is_none());
    }

    #[test]
    fn long_logs_keep_the_first_and_last_messages() {
        let text: String = (0..20)
            .map(|i| format!("qemu-system-x86_64: warning {i}\n"))
            .collect();
        let l = messages(&text);
        assert_eq!(l.len(), MAX_LINES);
        assert!(l[0].ends_with("warning 0"));
        assert!(l[MAX_LINES - 1].ends_with("warning 19"));
    }

    #[test]
    fn record_read_clear_round_trip() {
        let t = tempfile::tempdir().unwrap();
        let disk = t.path().join("vm1.qcow2");
        let log = t.path().join("vm1.qemu.log");
        std::fs::write(&log, VFIO_ABORT).unwrap();
        let e = record(&disk, &log.to_string_lossy(), false, true).unwrap();
        assert_eq!(read(&disk), Some(e));
        clear(&disk);
        assert_eq!(read(&disk), None);
        // An empty log stores nothing.
        std::fs::write(&log, "").unwrap();
        assert!(record(&disk, &log.to_string_lossy(), false, false).is_none());
        assert_eq!(read(&disk), None);
    }
}
