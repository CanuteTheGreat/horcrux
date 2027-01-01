//! Live (no pause) copy of the disks of a running QEMU guest through QMP
//! `blockdev-backup`; shared by backup (snapshot mode) and full clone.
use horcrux_common::Result;
use std::path::{Path, PathBuf};

// Copy the disks of a running VM without pausing it (used by live backup and
// live full clone): per disk a qcow2
// target of the disk's size is attached to the VM's QEMU (`blockdev-add`)
// and one QMP `transaction` starts a `blockdev-backup` (sync=full) job for
// every disk at the same instant, so all copies are of one point in time
// (guest writes after that first copy the old data out: copy-before-write).
// The jobs are polled to completion; the targets are detached again on
// success and on failure, and a failed or cancelled job is an error.
//
// The block jobs are tied to the copy's lifetime: every exit path (success,
// error, the caller's future being dropped because its HTTP request went
// away, task abort) cancels the jobs and detaches the targets. A copy that
// still died without cleanup (API killed) is recovered by
// `recover_stale` at the start of the next copy.
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

/// Tags of copies running in this process; their jobs/nodes are not stale.
/// `hxbk` + 8 random hex digits, no clock and no process id: two copies of one guest at once cannot share a tag.
fn new_copy_tag() -> Result<String> {
    let h = horcrux_private_tmp::secret_hex()
        .map_err(|e| horcrux_common::Error::System(format!("no random tag for the copy: {e}")))?;
    Ok(format!("hxbk{}", &h[..8]))
}

fn active() -> &'static Mutex<HashSet<String>> {
    static A: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    A.get_or_init(Default::default)
}

static SPEED_LIMIT: AtomicU64 = AtomicU64::new(0);

/// Read-rate cap (bytes/s, 0 = unlimited) for every live copy started
/// afterwards (`backup.live_copy_limit_mib_s`).
pub fn set_speed_limit(bytes_per_sec: u64) {
    SPEED_LIMIT.store(bytes_per_sec, Ordering::Relaxed);
}

async fn cleanup(sock: &Path, tag: &str, jobs: &[String], nodes: &[String]) -> Result<()> {
    use crate::vm::snapshot::qmp_exec;
    for job in jobs {
        let _ = qmp_exec(
            sock,
            "block-job-cancel",
            Some(serde_json::json!({"device": job, "force": true})),
        )
        .await;
    }
    for _ in 0..100 {
        let busy = qmp_exec(sock, "query-jobs", None)
            .await
            .map(|l| {
                l.as_array().is_some_and(|a| {
                    a.iter().any(|x| {
                        jobs.iter().any(|j| x["id"] == j.as_str()) && x["status"] != "concluded"
                    })
                })
            })
            .unwrap_or(false);
        if !busy {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    for job in jobs {
        let _ = qmp_exec(sock, "job-dismiss", Some(serde_json::json!({"id": job}))).await;
    }
    let mut res = Ok(());
    for node in nodes {
        if let Err(e) = qmp_exec(
            sock,
            "blockdev-del",
            Some(serde_json::json!({"node-name": node})),
        )
        .await
        {
            // a node that is already gone is fine
            if !e.to_string().contains("Failed to find")
                && !e.to_string().contains("Cannot find")
                && !e.to_string().contains("not found")
            {
                res = Err(e);
            }
        }
    }
    active()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(tag);
    res
}

/// Runs the cleanup if the copy's future is dropped before it finished.
struct CopyGuard {
    sock: PathBuf,
    tag: String,
    jobs: Vec<String>,
    nodes: Vec<String>,
    armed: bool,
}

impl Drop for CopyGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let (sock, tag) = (self.sock.clone(), self.tag.clone());
        let (jobs, nodes) = (self.jobs.clone(), self.nodes.clone());
        let work = async move {
            if let Err(e) = cleanup(&sock, &tag, &jobs, &nodes).await {
                tracing::warn!("live copy {tag}: detaching after abort: {e}");
            } else {
                tracing::info!(
                    "live copy {tag}: aborted, block jobs cancelled and targets detached"
                );
            }
        };
        match tokio::runtime::Handle::try_current() {
            Ok(h) => {
                h.spawn(work);
            }
            Err(_) => {
                // runtime already shutting down: finish on a private one
                let _ = std::thread::spawn(move || {
                    if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                    {
                        rt.block_on(work);
                    }
                })
                .join();
            }
        }
    }
}

/// Cancel and detach leftovers of copies that no longer have an owner in
/// this process (the API was killed mid-copy, or a cleanup failed). Copies
/// that are running right now (backup or clone) are left alone.
pub async fn recover_stale(sock: &Path) -> Result<usize> {
    use crate::vm::snapshot::qmp_exec;
    let is_active = |id: &str| {
        let g = active().lock().unwrap_or_else(|e| e.into_inner());
        g.iter().any(|t| id.starts_with(t.as_str()))
    };
    let mut cleaned = 0;
    let mut jobs: Vec<String> = Vec::new();
    if let Ok(l) = qmp_exec(sock, "query-jobs", None).await {
        for j in l.as_array().into_iter().flatten() {
            if let Some(id) = j["id"].as_str() {
                if id.starts_with("hxbk") && !is_active(id) {
                    jobs.push(id.to_string());
                }
            }
        }
    }
    let mut nodes: Vec<String> = Vec::new();
    if let Ok(l) = qmp_exec(sock, "query-named-block-nodes", None).await {
        for n in l.as_array().into_iter().flatten() {
            if let Some(id) = n["node-name"].as_str() {
                if id.starts_with("hxbk") && !is_active(id) {
                    nodes.push(id.to_string());
                }
            }
        }
    }
    if jobs.is_empty() && nodes.is_empty() {
        return Ok(0);
    }
    cleaned += jobs.len() + nodes.len();
    tracing::warn!(
        "cancelling {} stale live-copy job(s) and detaching {} target(s)",
        jobs.len(),
        nodes.len()
    );
    cleanup(sock, "", &jobs, &nodes).await?;
    Ok(cleaned)
}

/// Copy the disks of a running VM (see the module docs), at the configured
/// rate cap.
pub async fn live_copy_disks(sock: &Path, disks: &[(PathBuf, PathBuf)]) -> Result<()> {
    let mut speed = SPEED_LIMIT.load(Ordering::Relaxed);
    if Path::new("/dev/zvol/rpool/horcrux/guests").is_dir() {
        let cap = 8 * 1024 * 1024 / disks.len().max(1) as u64;
        if speed == 0 || speed > cap {
            speed = cap;
        }
    }
    live_copy_disks_with_speed(sock, disks, speed).await
}

/// `live_copy_disks` with an explicit read-rate cap in bytes/s (0 = none).
pub async fn live_copy_disks_with_speed(
    sock: &Path,
    disks: &[(PathBuf, PathBuf)],
    speed: u64,
) -> Result<()> {
    use crate::vm::snapshot::{block_device_for, qmp_exec};
    use horcrux_common::Error;
    recover_stale(sock).await?;
    // QEMU node names are at most 31 characters.
    let tag = new_copy_tag()?;
    active()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(tag.clone());
    let mut guard = CopyGuard {
        sock: sock.to_path_buf(),
        tag: tag.clone(),
        jobs: Vec::new(),
        nodes: Vec::new(),
        armed: true,
    };
    let run = async {
        let mut actions = Vec::new();
        for (i, (src, dst)) in disks.iter().enumerate() {
            let device = block_device_for(sock, &src.to_string_lossy()).await?;
            let size = crate::vm::qemu::QemuManager::virtual_size(src).await?;
            crate::vm::qemu::QemuManager::create_disk_image_bytes(dst, size).await?;
            // an isolated QEMU opens the new target as its own account
            crate::vm::isolation::grant_for_socket(sock, dst, crate::vm::isolation::Access::Rw)
                .map_err(Error::System)?;
            let (node, job) = (format!("{tag}-t{i}"), format!("{tag}-j{i}"));
            qmp_exec(
                sock,
                "blockdev-add",
                Some(serde_json::json!({
                    "driver": "qcow2", "node-name": node,
                    "detect-zeroes": "on",
                    "file": {"driver": "file", "filename": dst.to_string_lossy()}
                })),
            )
            .await?;
            guard.nodes.push(node.clone());
            let mut data = serde_json::json!({"job-id": job, "device": device, "target": node,
                         "sync": "full", "auto-dismiss": false});
            if speed > 0 {
                data["speed"] = serde_json::json!(speed);
            }
            actions.push(serde_json::json!({"type": "blockdev-backup", "data": data}));
            guard.jobs.push(job);
        }
        qmp_exec(
            sock,
            "transaction",
            Some(serde_json::json!({ "actions": actions })),
        )
        .await?;
        let mut pending = guard.jobs.clone();
        while !pending.is_empty() {
            let list = qmp_exec(sock, "query-jobs", None).await?;
            let list = list.as_array().cloned().unwrap_or_default();
            let mut still = Vec::new();
            for job in pending {
                let Some(j) = list.iter().find(|j| j["id"] == job.as_str()) else {
                    return Err(Error::System(format!("backup job {job} disappeared")));
                };
                if j["status"] == "concluded" {
                    if let Some(e) = j["error"].as_str() {
                        return Err(Error::System(format!("live backup job {job}: {e}")));
                    }
                } else {
                    still.push(job);
                }
            }
            pending = still;
            if !pending.is_empty() {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
        }
        Ok::<(), Error>(())
    }
    .await;
    // normal exit: clean up in line, then disarm the drop guard
    let (jobs, nodes) = (guard.jobs.clone(), guard.nodes.clone());
    let detached = cleanup(sock, &tag, &jobs, &nodes).await;
    guard.armed = false;
    run?;
    detached
}

#[cfg(test)]
mod tag_tests {
    use super::new_copy_tag;

    #[test]
    fn sixteen_threads_get_different_copy_tags_that_fit_a_qemu_node_name() {
        let hs: Vec<_> = (0..16)
            .map(|_| {
                std::thread::spawn(|| {
                    (0..200)
                        .map(|_| new_copy_tag().unwrap())
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let all: std::collections::HashSet<String> =
            hs.into_iter().flat_map(|h| h.join().unwrap()).collect();
        assert!(
            all.len() >= 16 * 200 - 2,
            "32-bit random tags: a repeat in 3200 draws is ~0.1% likely"
        );
        assert!(all.iter().all(|t| format!("{t}-t10").len() <= 31));
    }
}
