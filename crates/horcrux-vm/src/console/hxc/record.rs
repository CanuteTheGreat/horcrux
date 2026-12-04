//! Opt-in console session recording (docs/design/horcrux-console.md, C5).
//!
//! A VM whose display settings ask for it (`VmDisplay::record_console`) has
//! every Horcrux Console session written to `[console.recording] dir`: the
//! H.264 access units the session sends (host-encoded or guest-encoded,
//! exactly what the viewer saw), remuxed without transcoding by the node's
//! FFmpeg into Matroska with wall-clock timestamps, plus a JSON sidecar (who,
//! which VM, which session, when, how much). The viewer is told (`hello`
//! `recording: true`, a "REC" mark in every client) and every recording is
//! audited; recordings are listed, downloaded and deleted through the API
//! (Sys.Audit / Sys.Modify on `/`) and removed after `retention_days` or
//! when they exceed `max_total_mib`, oldest first.
use horcrux_common::console::RecordingSettings;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{sync_channel, SyncSender, TrySendError};

/// The sidecar of one recording (`<id>.json`) and the list entry.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RecordingInfo {
    pub id: String,
    pub vm: String,
    pub user: String,
    pub session: String,
    /// RFC 3339
    pub started: String,
    pub ended: Option<String>,
    pub frames: u64,
    pub bytes: u64,
    /// Frames the writer could not take in time (0 in practice).
    #[serde(default)]
    pub dropped: u64,
    /// Size of the video file on disk.
    #[serde(default)]
    pub file_bytes: u64,
    /// Still being written (the session runs).
    #[serde(default)]
    pub active: bool,
}

/// A valid recording id: `<unix seconds>-<session id>` (no path parts).
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 80
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn video_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.mkv"))
}

fn meta_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.json"))
}

/// The video file of recording `id` (None: no such recording).
pub fn file_of(s: &RecordingSettings, id: &str) -> Option<PathBuf> {
    if !valid_id(id) {
        return None;
    }
    let p = video_path(Path::new(&s.dir), id);
    p.exists().then_some(p)
}

/// One session's recording, written by its own thread so the session
/// never waits for the disk.
pub struct Recorder {
    tx: Option<SyncSender<Vec<u8>>>,
    thread: Option<std::thread::JoinHandle<()>>,
    info: RecordingInfo,
    dir: PathBuf,
}

impl Recorder {
    /// Start recording `session` of `vm` for `user` with the node's FFmpeg.
    pub fn start(
        s: &RecordingSettings,
        ffmpeg: &str,
        vm: &str,
        user: &str,
        session: &str,
    ) -> Result<Recorder, String> {
        let dir = PathBuf::from(&s.dir);
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        }
        let now = chrono::Utc::now();
        let id = format!("{}-{}", now.timestamp(), session);
        let info = RecordingInfo {
            id: id.clone(),
            vm: vm.to_string(),
            user: user.to_string(),
            session: session.to_string(),
            started: now.to_rfc3339(),
            ended: None,
            frames: 0,
            bytes: 0,
            dropped: 0,
            file_bytes: 0,
            active: true,
        };
        write_meta(&dir, &info)?;
        let out = video_path(&dir, &id);
        let mut child = Command::new(ffmpeg)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-use_wallclock_as_timestamps",
                "1",
                "-f",
                "h264",
                "-i",
                "pipe:0",
                "-c",
                "copy",
                "-f",
                "matroska",
                "-y",
            ])
            .arg(&out)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("{ffmpeg}: {e}"))?;
        let mut stdin = child.stdin.take().ok_or("ffmpeg has no stdin")?;
        // ~10 s of frames at 60 fps before anything is dropped
        let (tx, rx) = sync_channel::<Vec<u8>>(600);
        let thread = std::thread::Builder::new()
            .name("hxc-record".into())
            .spawn(move || {
                for au in rx {
                    if stdin.write_all(&au).is_err() {
                        break;
                    }
                }
                drop(stdin);
                finish_child(child);
            })
            .map_err(|e| e.to_string())?;
        Ok(Recorder {
            tx: Some(tx),
            thread: Some(thread),
            info,
            dir,
        })
    }

    pub fn id(&self) -> &str {
        &self.info.id
    }

    /// One H.264 access unit (Annex B), as sent to the viewer.
    pub fn write(&mut self, au: &[u8]) {
        let Some(tx) = &self.tx else { return };
        match tx.try_send(au.to_vec()) {
            Ok(()) => {
                self.info.frames += 1;
                self.info.bytes += au.len() as u64;
            }
            Err(TrySendError::Full(_)) => self.info.dropped += 1,
            Err(TrySendError::Disconnected(_)) => self.tx = None,
        }
    }

    /// Close the file and write the final sidecar.
    pub fn finish(mut self) -> RecordingInfo {
        self.close()
    }

    fn close(&mut self) -> RecordingInfo {
        self.tx = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        self.info.ended = Some(chrono::Utc::now().to_rfc3339());
        self.info.active = false;
        self.info.file_bytes = std::fs::metadata(video_path(&self.dir, &self.info.id))
            .map(|m| m.len())
            .unwrap_or(0);
        if let Err(e) = write_meta(&self.dir, &self.info) {
            tracing::warn!("console recording {}: {e}", self.info.id);
        }
        self.info.clone()
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        if self.info.active {
            self.close();
        }
    }
}

fn finish_child(mut child: Child) {
    match child.wait_with_output_stderr() {
        Ok(err) if !err.trim().is_empty() => {
            tracing::warn!("console recording: ffmpeg: {}", err.trim())
        }
        _ => {}
    }
    let _ = child.kill();
}

trait WaitStderr {
    fn wait_with_output_stderr(&mut self) -> std::io::Result<String>;
}

impl WaitStderr for Child {
    fn wait_with_output_stderr(&mut self) -> std::io::Result<String> {
        let mut err = String::new();
        if let Some(mut e) = self.stderr.take() {
            use std::io::Read;
            let _ = e.read_to_string(&mut err);
        }
        self.wait()?;
        Ok(err)
    }
}

fn write_meta(dir: &Path, info: &RecordingInfo) -> Result<(), String> {
    let p = meta_path(dir, &info.id);
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(info).unwrap_or_default())
        .and_then(|_| std::fs::rename(&tmp, &p))
        .map_err(|e| format!("{}: {e}", p.display()))
}

/// Every recording, newest first.
pub fn list(s: &RecordingSettings) -> Vec<RecordingInfo> {
    let dir = Path::new(&s.dir);
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut v: Vec<RecordingInfo> = rd
        .flatten()
        .filter(|e| e.path().extension().map(|x| x == "json").unwrap_or(false))
        .filter_map(|e| std::fs::read(e.path()).ok())
        .filter_map(|b| serde_json::from_slice::<RecordingInfo>(&b).ok())
        .filter(|i| valid_id(&i.id))
        .map(|mut i| {
            i.file_bytes = std::fs::metadata(video_path(dir, &i.id))
                .map(|m| m.len())
                .unwrap_or(0);
            i
        })
        .collect();
    v.sort_by(|a, b| b.started.cmp(&a.started));
    v
}

/// Remove recording `id` (video and sidecar). False: no such recording.
pub fn delete(s: &RecordingSettings, id: &str) -> bool {
    if !valid_id(id) {
        return false;
    }
    let dir = Path::new(&s.dir);
    let a = std::fs::remove_file(video_path(dir, id)).is_ok();
    let b = std::fs::remove_file(meta_path(dir, id)).is_ok();
    a || b
}

/// Apply the retention: recordings older than `retention_days`, then the
/// oldest while the total exceeds `max_total_mib`. Recordings still being
/// written are kept. Returns the removed ids.
pub fn sweep(s: &RecordingSettings, now: chrono::DateTime<chrono::Utc>) -> Vec<String> {
    let mut removed = Vec::new();
    let mut all = list(s);
    let cutoff = now - chrono::Duration::days(s.retention_days as i64);
    all.retain(|i| {
        let old = chrono::DateTime::parse_from_rfc3339(&i.started)
            .map(|t| t.with_timezone(&chrono::Utc) < cutoff)
            .unwrap_or(false);
        if old && !i.active && delete(s, &i.id) {
            removed.push(i.id.clone());
            return false;
        }
        true
    });
    let cap = s.max_total_mib as u64 * 1024 * 1024;
    let mut total: u64 = all.iter().map(|i| i.file_bytes).sum();
    // oldest first
    for i in all.iter().rev() {
        if total <= cap {
            break;
        }
        if !i.active && delete(s, &i.id) {
            total = total.saturating_sub(i.file_bytes);
            removed.push(i.id.clone());
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(dir: &Path) -> RecordingSettings {
        RecordingSettings {
            dir: dir.to_string_lossy().to_string(),
            ..Default::default()
        }
    }

    fn fake(dir: &Path, id: &str, started: chrono::DateTime<chrono::Utc>, bytes: usize) {
        std::fs::write(video_path(dir, id), vec![0u8; bytes]).unwrap();
        let info = RecordingInfo {
            id: id.into(),
            vm: "vm1".into(),
            user: "u".into(),
            session: "s".into(),
            started: started.to_rfc3339(),
            ended: Some(started.to_rfc3339()),
            frames: 1,
            bytes: bytes as u64,
            dropped: 0,
            file_bytes: 0,
            active: false,
        };
        write_meta(dir, &info).unwrap();
    }

    #[test]
    fn ids_cannot_name_other_files() {
        assert!(valid_id("1700000000-abc123"));
        assert!(!valid_id("../etc/passwd"));
        assert!(!valid_id("a/b"));
        assert!(!valid_id(""));
    }

    #[test]
    fn retention_by_age_then_size() {
        let d = tempfile::tempdir().unwrap();
        let mut s = settings(d.path());
        let now = chrono::Utc::now();
        fake(d.path(), "1-old", now - chrono::Duration::days(40), 10);
        fake(
            d.path(),
            "2-mid",
            now - chrono::Duration::days(2),
            700 * 1024,
        );
        fake(d.path(), "3-new", now, 700 * 1024);
        s.retention_days = 30;
        s.max_total_mib = 1;
        let removed = sweep(&s, now);
        assert_eq!(removed, vec!["1-old".to_string(), "2-mid".to_string()]);
        let left: Vec<String> = list(&s).into_iter().map(|i| i.id).collect();
        assert_eq!(left, vec!["3-new".to_string()]);
        assert!(file_of(&s, "3-new").is_some());
        assert!(file_of(&s, "../3-new").is_none());
        assert!(delete(&s, "3-new"));
        assert!(list(&s).is_empty());
    }
}
