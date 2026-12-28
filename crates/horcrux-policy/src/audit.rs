//! Append-only, hash-chained audit log of every decision (one JSON object per line).
//! Each line carries `prev` = sha256 of the previous line, so an edited or removed line is detectable (`verify`).
//! This proves tampering is DETECTABLE, not impossible: root on the host can rewrite the whole file.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub ts: u64,
    pub seq: u64,
    /// apply | undo | refused | service | ask-created | ask-answered | ask-expired | vsock | ...
    pub kind: String,
    pub from: String,
    pub to: String,
    pub service: String,
    /// allow | deny | ask | applied | refused ...
    pub decision: String,
    /// policy | user | default | rate-limit | validation | unknown-peer
    pub via: String,
    pub detail: String,
    pub prev: String,
}

pub struct AuditLog {
    path: PathBuf,
}

const GENESIS: &str = "0000000000000000000000000000000000000000000000000000000000000000";

fn clean(s: &str, max: usize) -> String {
    // guest-influenced text never goes in raw: no control characters, bounded
    s.chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .take(max)
        .collect()
}

impl AuditLog {
    pub fn new(path: impl Into<PathBuf>) -> AuditLog {
        AuditLog { path: path.into() }
    }
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Sequence number and chain head from the LAST line only (a line is under 1 KiB): an append must not read the whole log.
    fn last(f: &File) -> io::Result<(u64, String)> {
        use std::io::{Read, Seek, SeekFrom};
        let mut f = f.try_clone()?;
        let len = f.metadata()?.len();
        let take = len.min(16 * 1024);
        f.seek(SeekFrom::Start(len - take))?;
        let mut buf = Vec::with_capacity(take as usize);
        f.take(take).read_to_end(&mut buf)?;
        let text = String::from_utf8_lossy(&buf);
        let mut lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
        if len > take && !lines.is_empty() {
            lines.remove(0); // probably cut in the middle
        }
        let Some(last) = lines.last() else {
            return Ok((0, GENESIS.to_string()));
        };
        let seq = serde_json::from_str::<Event>(last)
            .map(|e| e.seq)
            .unwrap_or(0);
        Ok((seq, hex::encode(Sha256::digest(last.as_bytes()))))
    }

    /// Appends one event. Takes an exclusive file lock so the CLI and the API cannot fork the chain.
    #[allow(clippy::too_many_arguments)] // one flat record: every field is a short string and the call sites read as a table
    pub fn append(
        &self,
        kind: &str,
        from: &str,
        to: &str,
        service: &str,
        decision: &str,
        via: &str,
        detail: &str,
    ) -> io::Result<Event> {
        if let Some(p) = self.path.parent() {
            std::fs::create_dir_all(p)?;
        }
        let mut f = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(&self.path)?;
        f.lock()?;
        let (seq, prev) = Self::last(&f)?;
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let e = Event {
            ts,
            seq: seq + 1,
            kind: clean(kind, 32),
            from: clean(from, 64),
            to: clean(to, 64),
            service: clean(service, 32),
            decision: clean(decision, 16),
            via: clean(via, 16),
            detail: clean(detail, 300),
            prev,
        };
        let mut line = serde_json::to_string(&e).map_err(io::Error::other)?;
        line.push('\n');
        f.write_all(line.as_bytes())?;
        f.sync_data()?;
        Ok(e)
    }

    pub fn read(&self, limit: usize, since_seq: u64) -> io::Result<Vec<Event>> {
        let f = match File::open(&self.path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(e),
        };
        let mut all: Vec<Event> = BufReader::new(f)
            .lines()
            .map_while(Result::ok)
            .filter_map(|l| serde_json::from_str::<Event>(&l).ok())
            .filter(|e| e.seq > since_seq)
            .collect();
        if all.len() > limit {
            all.drain(..all.len() - limit);
        }
        Ok(all)
    }

    /// Ok(number of lines) or Err(line number of the first break in the chain).
    pub fn verify(&self) -> Result<usize, usize> {
        let Ok(f) = File::open(&self.path) else {
            return Ok(0);
        };
        let mut prev = GENESIS.to_string();
        let mut n = 0;
        for (i, l) in BufReader::new(f).lines().enumerate() {
            let Ok(l) = l else { return Err(i + 1) };
            let Ok(e) = serde_json::from_str::<Event>(&l) else {
                return Err(i + 1);
            };
            if e.prev != prev || e.seq != (i as u64) + 1 {
                return Err(i + 1);
            }
            prev = hex::encode(Sha256::digest(l.as_bytes()));
            n += 1;
        }
        Ok(n)
    }
}
