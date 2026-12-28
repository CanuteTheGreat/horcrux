//! Append-only, hash-chained audit log of every decision (one JSON object per line), with an anchor for its head.
//!
//! * Each line carries `prev` = sha256 of the previous line, so an edited or removed line in the middle is detectable.
//! * The chain alone cannot see the END being cut off, or the whole file being deleted. So the head (sequence number and
//!   hash of the last line) is also kept in a small second file, `<log>.anchor`, signed with HMAC-SHA256 under a random
//!   key in `<log>.key` (both mode 0600, root only). `verify` compares the two: a dropped last line, a missing log, a
//!   replaced log, an edited or deleted anchor are all reported. The anchor is written BEFORE the line it announces
//!   ("pending") and again after it, so a crash between the two is told apart from an attack.
//! * The log has a size limit. When it is reached, the file is renamed to `<log>.1` (older ones move up, the oldest of
//!   `keep` is deleted) and the next line carries on the sequence and the chain, so `verify` walks all kept files as
//!   one chain. The anchor records the sequence number the oldest kept line must have (`floor`), so deleting an old file
//!   by hand is noticed, while retention is not.
//! * Lines that cannot be read are counted and reported (`Report::unreadable`), never skipped silently.
//!
//! What this proves: edits, cuts and deletions by anybody who does not hold the key are DETECTABLE. Root on the host can
//! read the key and rewrite everything (log, anchor and key together); that is accepted on purpose, because root also
//! controls the rules the log is about. The chain hash itself is the plain sha256 of the line (not keyed), so logs
//! written before the anchor existed stay valid; the first append after an update adopts such a log with an
//! `anchor-start` line.
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub ts: u64,
    pub seq: u64,
    /// apply | undo | refused | service | ask-created | ask-answered | ask-expired | vsock | audit-integrity | ...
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

/// Size at which the live log is rotated, and how many ROTATED files (`.1` ... `.N`) are kept next to it.
pub const DEFAULT_MAX_BYTES: u64 = 8 << 20;
pub const DEFAULT_KEEP: usize = 6;
/// The longest line `append` will look back over to find the head of the log.
const MAX_LINE: u64 = 4 << 20;

pub struct AuditLog {
    path: PathBuf,
    max_bytes: u64,
    keep: usize,
    /// appends that could not be written (disk full, read-only): the caller may ignore a single one, the count is shown
    failed: AtomicU64,
}

pub const GENESIS: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// What `verify` found. `problems` empty = the log is complete and unedited as far as anybody without the key can tell.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct Report {
    /// readable and unreadable lines in all kept files
    pub lines: usize,
    pub head_seq: u64,
    /// sequence numbers of lines that are not valid events (they stay in the chain)
    pub unreadable: Vec<u64>,
    /// `audit-integrity` events the log itself recorded earlier (history, not a current problem)
    pub integrity_events: usize,
    pub problems: Vec<String>,
}

/// A problem found by `verify` (the first one; `verify_report` lists all).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem(pub String);
impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

fn clean(s: &str, max: usize) -> String {
    // guest-influenced text never goes in raw: no control characters, bounded
    s.chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .take(max)
        .collect()
}

fn line_hash(l: &str) -> String {
    hex::encode(Sha256::digest(l.as_bytes()))
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The signed head of the log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Anchor {
    v: u32,
    head_seq: u64,
    head: String,
    /// sequence number of the oldest line that must still be in the kept files
    floor: u64,
    /// a line announced but maybe not yet written (crash window): (seq, hash)
    pending_seq: u64,
    pending: String,
    mac: String,
}

impl Anchor {
    fn text(&self) -> String {
        format!(
            "horcrux-audit-anchor|{}|{}|{}|{}|{}|{}",
            self.v, self.head_seq, self.head, self.floor, self.pending_seq, self.pending
        )
    }
    fn sign(mut self, key: &[u8]) -> Anchor {
        self.mac = mac(key, &self.text());
        self
    }
    fn valid(&self, key: &[u8]) -> bool {
        self.v == 1 && {
            let mut m = Hmac::<Sha256>::new_from_slice(key).expect("hmac takes any key length");
            m.update(self.text().as_bytes());
            hex::decode(&self.mac).is_ok_and(|b| m.verify_slice(&b).is_ok())
        }
    }
}

fn mac(key: &[u8], text: &str) -> String {
    let mut m = Hmac::<Sha256>::new_from_slice(key).expect("hmac takes any key length");
    m.update(text.as_bytes());
    hex::encode(m.finalize().into_bytes())
}

/// What the files say about the head of the log.
struct Head {
    seq: u64,
    hash: String,
    /// the file did not end in a newline (a torn write): the next line must start on a fresh one
    torn: bool,
}

enum AnchorState {
    Missing,
    Altered,
    Ok(Anchor),
}

impl AuditLog {
    pub fn new(path: impl Into<PathBuf>) -> AuditLog {
        AuditLog::with_limits(path, DEFAULT_MAX_BYTES, DEFAULT_KEEP)
    }
    /// `max_bytes`: rotate before an append when the live file is at least this big; `keep` >= 1 rotated files are kept next to the live one.
    pub fn with_limits(path: impl Into<PathBuf>, max_bytes: u64, keep: usize) -> AuditLog {
        AuditLog {
            path: path.into(),
            max_bytes: max_bytes.max(1),
            keep: keep.max(1),
            failed: AtomicU64::new(0),
        }
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    /// How many appends failed since this process started.
    pub fn failed_appends(&self) -> u64 {
        self.failed.load(Ordering::Relaxed)
    }

    fn side(&self, ext: &str) -> PathBuf {
        let mut n = self.path.file_name().unwrap_or_default().to_os_string();
        n.push(ext);
        self.path.with_file_name(n)
    }
    fn rotated(&self, i: usize) -> PathBuf {
        self.side(&format!(".{i}"))
    }
    fn anchor_path(&self) -> PathBuf {
        self.side(".anchor")
    }
    fn key_path(&self) -> PathBuf {
        self.side(".key")
    }
    fn lock_path(&self) -> PathBuf {
        self.side(".lock")
    }

    /// The kept files, oldest first (the live file last), as far as they exist.
    fn files(&self) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = (1..=self.keep)
            .rev()
            .map(|i| self.rotated(i))
            .filter(|p| p.exists())
            .collect();
        if self.path.exists() {
            v.push(self.path.clone());
        }
        v
    }

    fn private_file(p: &Path) -> io::Result<File> {
        let mut o = OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        o.open(p)
    }

    fn key(&self, create: bool) -> io::Result<Option<Vec<u8>>> {
        match std::fs::read(self.key_path()) {
            Ok(k) if k.len() >= 32 => Ok(Some(k)),
            // a key file that is too short (a crash between creating and writing it): without a way out every append would
            // fail for good. A new key makes the old anchor unverifiable, which the next append writes down.
            Ok(_) if create => {
                std::fs::remove_file(self.key_path())?;
                self.key(true)
            }
            Ok(_) => Ok(None),
            Err(e) if e.kind() == io::ErrorKind::NotFound && create => {
                let k = format!(
                    "{}{}",
                    uuid::Uuid::new_v4().simple(),
                    uuid::Uuid::new_v4().simple()
                )
                .into_bytes();
                // create_new: two processes cannot both invent a key
                let mut o = OpenOptions::new();
                o.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    o.mode(0o600);
                }
                match o.open(self.key_path()) {
                    Ok(mut f) => {
                        f.write_all(&k)?;
                        f.sync_all()?;
                        Ok(Some(k))
                    }
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                        Ok(std::fs::read(self.key_path())
                            .ok()
                            .filter(|k| k.len() >= 32))
                    }
                    Err(e) => Err(e),
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn read_anchor(&self, key: &[u8]) -> AnchorState {
        match std::fs::read(self.anchor_path()) {
            Err(_) => AnchorState::Missing,
            Ok(b) => match serde_json::from_slice::<Anchor>(&b) {
                Ok(a) if a.valid(key) => AnchorState::Ok(a),
                _ => AnchorState::Altered,
            },
        }
    }

    fn write_anchor(&self, a: &Anchor) -> io::Result<()> {
        let tmp = self.side(".anchor.tmp");
        {
            let mut f = Self::private_file(&tmp)?;
            f.write_all(
                serde_json::to_string(a)
                    .map_err(io::Error::other)?
                    .as_bytes(),
            )?;
            f.sync_all()?;
        }
        std::fs::rename(tmp, self.anchor_path())
    }

    /// Sequence number and chain head from the LAST file that has a line, reading only its tail: an append must not read the
    /// whole log. The window starts at 16 KiB and grows (up to 4 MiB) until it holds a whole line, so a very long last line
    /// is neither mistaken for the line before it nor skipped. `None` = no kept file has a line.
    fn head(&self) -> io::Result<Option<Head>> {
        for p in self.files().iter().rev() {
            let mut f = File::open(p)?;
            let len = f.metadata()?.len();
            if len == 0 {
                continue;
            }
            let mut take = len.min(16 * 1024);
            loop {
                f.seek(SeekFrom::Start(len - take))?;
                let mut buf = Vec::with_capacity(take as usize);
                (&mut f).take(take).read_to_end(&mut buf)?;
                let torn = buf.last() != Some(&b'\n');
                let text = String::from_utf8_lossy(&buf);
                let mut lines: Vec<&str> = text.split('\n').filter(|l| !l.is_empty()).collect();
                if len > take && !lines.is_empty() {
                    lines.remove(0); // probably cut in the middle
                }
                let Some(last) = lines.last().copied() else {
                    if take < len && take < MAX_LINE {
                        take = (take * 4).min(len).min(MAX_LINE);
                        continue;
                    }
                    if take < len {
                        return Err(io::Error::other(
                            "the last line of the audit log is longer than 4 MiB",
                        ));
                    }
                    break; // only whitespace
                };
                // the sequence number of the last line that parses, plus the unreadable lines after it
                let mut tail_unreadable = 0u64;
                let mut seq = None;
                for l in lines.iter().rev() {
                    match serde_json::from_str::<Event>(l) {
                        Ok(e) => {
                            seq = Some(e.seq);
                            break;
                        }
                        Err(_) => tail_unreadable += 1,
                    }
                }
                if seq.is_none() && take < len && take < MAX_LINE {
                    take = (take * 4).min(len).min(MAX_LINE);
                    continue;
                }
                let seq = seq
                    .map(|s| s.saturating_add(tail_unreadable))
                    .unwrap_or(lines.len() as u64);
                return Ok(Some(Head {
                    seq,
                    hash: line_hash(last),
                    torn,
                }));
            }
        }
        Ok(None)
    }

    /// Move the live file to `.1` (and the rotated ones up by one); `.keep` is deleted. Returns true when a file was deleted.
    fn rotate(&self) -> io::Result<bool> {
        let oldest = self.rotated(self.keep);
        let dropped = oldest.exists();
        if dropped {
            std::fs::remove_file(&oldest)?;
        }
        for i in (1..self.keep).rev() {
            let from = self.rotated(i);
            if from.exists() {
                std::fs::rename(&from, self.rotated(i + 1))?;
            }
        }
        std::fs::rename(&self.path, self.rotated(1))?;
        Ok(dropped)
    }

    /// Appends one event. Takes an exclusive file lock so the CLI and the API cannot fork the chain. A failure is counted.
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
        let r = self.append_inner(kind, from, to, service, decision, via, detail);
        if r.is_err() {
            self.failed.fetch_add(1, Ordering::Relaxed);
        }
        r
    }

    #[allow(clippy::too_many_arguments)]
    fn append_inner(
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
        let lock = Self::lock_file(&self.lock_path())?;
        lock.lock()?;
        let key_existed = self.key_path().exists();
        let key = self
            .key(true)?
            .ok_or_else(|| io::Error::other("no audit key"))?;
        let head = self.head()?;
        let anchor = self.read_anchor(&key);
        // what the anchor says about the log we found; every difference is written INTO the log first
        let mut notes: Vec<(&str, String)> = vec![];
        match (&anchor, &head) {
            (AnchorState::Ok(a), h) => {
                let (hs, hh) = h
                    .as_ref()
                    .map(|h| (h.seq, h.hash.as_str()))
                    .unwrap_or((0, GENESIS));
                let at_head = a.head_seq == hs && a.head == hh;
                let at_pending = a.pending_seq != 0 && a.pending_seq == hs && a.pending == hh;
                if !at_head && !at_pending {
                    notes.push((
                        "audit-integrity",
                        format!(
                            "the log ends at #{hs} but its anchor says #{}: lines were cut off, the log was replaced, or it is missing",
                            a.head_seq
                        ),
                    ));
                }
                // a rotated file removed by hand, or a rotation that was interrupted between deleting the oldest file and
                // writing the anchor: either way the oldest line kept is not the one the anchor expects
                if let Some(f) = self.files().first().and_then(|p| first_seq(p)) {
                    if f != a.floor {
                        notes.push((
                            "audit-integrity",
                            format!(
                                "the oldest kept line is #{f} but the anchor expects #{}: a rotated file is missing or a rotation was interrupted",
                                a.floor
                            ),
                        ));
                    }
                }
            }
            (AnchorState::Altered, _) => notes.push((
                "audit-integrity",
                "the anchor of this log was altered or is not signed with this key".into(),
            )),
            (AnchorState::Missing, Some(_)) if key_existed => notes.push((
                "audit-integrity",
                "the anchor of this log is missing".into(),
            )),
            (AnchorState::Missing, None) if key_existed => notes.push((
                "audit-integrity",
                "the log and its anchor are missing".into(),
            )),
            // a log from before anchoring (no key yet): adopt it
            (AnchorState::Missing, Some(_)) => notes.push((
                "anchor-start",
                "log from before anchoring: from here on its head is signed; earlier lines are only chained".into(),
            )),
            (AnchorState::Missing, None) => {}
        }
        if head.as_ref().is_some_and(|h| h.torn) {
            notes.push((
                "audit-integrity",
                "the last line of the log was cut off in the middle (a crash while writing?)"
                    .into(),
            ));
        }
        let recorded = notes.iter().any(|(k, _)| *k == "audit-integrity");
        // rotation
        let len = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        let mut rotated_away = false;
        if len >= self.max_bytes {
            rotated_away = self.rotate()?;
        }
        let (mut seq, mut prev) = head
            .as_ref()
            .map(|h| (h.seq, h.hash.clone()))
            .unwrap_or((0, GENESIS.to_string()));
        if let (AnchorState::Ok(a), None) = (&anchor, &head) {
            // the log is gone: carry on from the anchor so the sequence does not restart (the note says why)
            seq = a.head_seq;
            prev = a.head.clone();
        }
        let first_new = seq.saturating_add(1);
        // the oldest line that must be kept: after a rotation that deleted a file, and after a recorded integrity event
        // (the event is IN the chain; the anchor then starts from what is really there)
        let floor = match &anchor {
            AnchorState::Ok(a) if !rotated_away && !recorded => a.floor,
            _ => self
                .files()
                .first()
                .and_then(|p| first_seq(p))
                .unwrap_or(first_new),
        };
        let ts = now();
        let mut items: Vec<Item> = notes.into_iter().map(|(k, d)| Item::note(k, d)).collect();
        items.push(Item {
            kind: kind.into(),
            from: from.into(),
            to: to.into(),
            service: service.into(),
            decision: decision.into(),
            via: via.into(),
            detail: detail.into(),
        });
        let mut out = String::new();
        let mut last_event = None;
        let mut final_hash = prev.clone();
        let torn = head.as_ref().is_some_and(|h| h.torn);
        for it in items {
            seq = seq
                .checked_add(1)
                .ok_or_else(|| io::Error::other("the audit sequence number is exhausted"))?;
            let e = Event {
                ts,
                seq,
                kind: clean(&it.kind, 32),
                from: clean(&it.from, 64),
                to: clean(&it.to, 64),
                service: clean(&it.service, 32),
                decision: clean(&it.decision, 16),
                via: clean(&it.via, 16),
                detail: clean(&it.detail, 300),
                prev: prev.clone(),
            };
            let line = serde_json::to_string(&e).map_err(io::Error::other)?;
            prev = line_hash(&line);
            final_hash = prev.clone();
            out.push_str(&line);
            out.push('\n');
            last_event = Some(e);
        }
        let e = last_event.expect("at least the requested event");
        let (old_seq, old_hash) = head
            .as_ref()
            .map(|h| (h.seq, h.hash.clone()))
            .unwrap_or((0, GENESIS.to_string()));
        // 1. announce, 2. write the line, 3. confirm
        let announce = Anchor {
            v: 1,
            head_seq: old_seq,
            head: old_hash,
            floor,
            pending_seq: seq,
            pending: final_hash.clone(),
            mac: String::new(),
        }
        .sign(&key);
        self.write_anchor(&announce)?;
        let mut f = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(&self.path)?;
        if torn {
            // a torn line stays where it is (it is evidence); the new line starts on its own line
            f.write_all(b"\n")?;
        }
        f.write_all(out.as_bytes())?;
        f.sync_data()?;
        let done = Anchor {
            v: 1,
            head_seq: seq,
            head: final_hash,
            floor,
            pending_seq: 0,
            pending: String::new(),
            mac: String::new(),
        }
        .sign(&key);
        self.write_anchor(&done)?;
        Ok(e)
    }

    /// A shared lock for a reader: an append (and a rotation) in progress in another process finishes before the files are
    /// read, so a rotation half way is never reported as a missing file. Best effort: a log that was never written has no
    /// lock file, and a reader without write access to the directory reads without it.
    fn shared_lock(&self) -> Option<File> {
        let f = OpenOptions::new().read(true).open(self.lock_path()).ok()?;
        f.lock_shared().ok()?;
        Some(f)
    }

    fn lock_file(p: &Path) -> io::Result<File> {
        OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(p)
    }

    /// The newest `limit` events with `seq > since_seq`, over all kept files, and the number of lines that could not be read.
    pub fn read_report(&self, limit: usize, since_seq: u64) -> io::Result<(Vec<Event>, usize)> {
        let _g = self.shared_lock();
        let mut all: Vec<Event> = vec![];
        let mut bad = 0usize;
        // newest file first; stop when enough is found
        for p in self.files().iter().rev() {
            let bytes = std::fs::read(p)?;
            let mut here: Vec<Event> = vec![];
            for l in bytes.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
                match std::str::from_utf8(l)
                    .ok()
                    .and_then(|s| serde_json::from_str::<Event>(s).ok())
                {
                    Some(e) => {
                        if e.seq > since_seq {
                            here.push(e)
                        }
                    }
                    None => bad += 1,
                }
            }
            here.extend(all);
            all = here;
            if all.len() >= limit {
                break;
            }
        }
        if all.len() > limit {
            all.drain(..all.len() - limit);
        }
        Ok((all, bad))
    }

    pub fn read(&self, limit: usize, since_seq: u64) -> io::Result<Vec<Event>> {
        self.read_report(limit, since_seq).map(|r| r.0)
    }

    /// Ok(number of lines) or the first problem. `verify_report` has the details.
    pub fn verify(&self) -> Result<usize, Problem> {
        let r = self.verify_report();
        match r.problems.first() {
            None => Ok(r.lines),
            Some(p) => Err(Problem(p.clone())),
        }
    }

    /// Walks every kept file as one chain and compares the end with the signed anchor. Read-only.
    pub fn verify_report(&self) -> Report {
        let _g = self.shared_lock();
        let mut r = Report::default();
        let files = self.files();
        let key = self.key(false).ok().flatten();
        let anchor = key.as_ref().map(|k| self.read_anchor(k));
        let mut prev: Option<String> = None;
        let mut seq = 0u64;
        let mut torn_problem: Option<usize> = None;
        for (fi, p) in files.iter().enumerate() {
            let bytes = match std::fs::read(p) {
                Ok(b) => b,
                Err(e) => {
                    r.problems.push(format!("{}: {e}", p.display()));
                    continue;
                }
            };
            for raw in bytes.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
                r.lines += 1;
                let text = String::from_utf8_lossy(raw).into_owned();
                let ev = std::str::from_utf8(raw)
                    .ok()
                    .and_then(|s| serde_json::from_str::<Event>(s).ok());
                match (&ev, prev.is_some()) {
                    (Some(e), false) => seq = e.seq,
                    (None, false) => seq = 0,
                    (_, true) => seq += 1,
                }
                match &ev {
                    None => {
                        r.unreadable.push(seq);
                        torn_problem = Some(r.problems.len());
                        r.problems
                            .push(format!("line #{seq} of {} cannot be read", p.display()));
                    }
                    Some(e) => {
                        // a half line from a crash is written down by the next append ("cut off in the middle"): that line
                        // explains the unreadable one before it, which then stays in `unreadable` but is no open problem
                        if e.kind == "audit-integrity" && e.detail.contains("cut off in the middle")
                        {
                            if let Some(i) = torn_problem.take() {
                                r.problems.remove(i);
                            }
                        } else if e.kind != "audit-integrity" {
                            torn_problem = None;
                        }
                        if e.kind == "audit-integrity" {
                            r.integrity_events += 1;
                        }
                        if let Some(pv) = &prev {
                            if &e.prev != pv {
                                r.problems
                                    .push(format!("the chain is broken at line #{seq}"));
                            }
                            if e.seq != seq {
                                r.problems
                                    .push(format!("line #{seq} says it is #{}", e.seq));
                            }
                        } else if fi == 0 {
                            // the oldest kept line: its predecessor was deleted by the rotation (or is GENESIS)
                        }
                    }
                }
                prev = Some(line_hash(&text));
            }
        }
        r.head_seq = seq;
        match (&key, &anchor) {
            (Some(_), Some(AnchorState::Ok(a))) => {
                let head = prev.clone().unwrap_or_else(|| GENESIS.to_string());
                let at_head = a.head_seq == seq && a.head == head;
                let at_pending = a.pending_seq != 0 && a.pending_seq == seq && a.pending == head;
                if !at_head && !at_pending {
                    if files.is_empty() {
                        r.problems.push(format!(
                            "the log file is missing (its anchor says it holds {} lines)",
                            a.head_seq
                        ));
                    } else {
                        r.problems.push(format!(
                            "the log ends at #{seq} but its anchor says #{}: the last lines were cut off or the log was replaced",
                            a.head_seq
                        ));
                    }
                }
                let first = files.first().and_then(|p| first_seq(p));
                if let Some(f) = first {
                    if f != a.floor {
                        r.problems.push(format!(
                            "the oldest kept line is #{f} but #{} was expected: a rotated file was removed",
                            a.floor
                        ));
                    }
                } else if a.head_seq > 0 && !files.is_empty() {
                    // files exist but are all empty
                    r.problems
                        .push("the log is empty but its anchor says it is not".into());
                }
            }
            (Some(_), Some(AnchorState::Altered)) => r
                .problems
                .push("the anchor was altered (its signature does not match)".into()),
            (Some(_), Some(AnchorState::Missing)) => {
                if r.lines > 0 {
                    r.problems.push("the anchor of this log is missing".into())
                }
            }
            (None, _) => {
                // no key: a log from before anchoring is fine until its first append adopts it; a key can only vanish by hand
                if self.anchor_path().exists() {
                    r.problems
                        .push("the anchor exists but the key to check it is missing".into());
                }
            }
            _ => {}
        }
        r
    }
}

/// One line to write.
struct Item {
    kind: String,
    from: String,
    to: String,
    service: String,
    decision: String,
    via: String,
    detail: String,
}

impl Item {
    /// A line the log writes about itself.
    fn note(kind: &str, detail: String) -> Item {
        Item {
            kind: kind.into(),
            from: "host".into(),
            to: String::new(),
            service: "audit".into(),
            decision: "alert".into(),
            via: "audit".into(),
            detail,
        }
    }
}

/// `seq` of the first parseable line of a file.
fn first_seq(p: &Path) -> Option<u64> {
    use std::io::BufRead;
    let f = File::open(p).ok()?;
    let mut r = std::io::BufReader::new(f);
    let mut l = String::new();
    // a first line that is longer than 64 KiB is not an event
    while r.by_ref().take(64 * 1024).read_line(&mut l).ok()? > 0 {
        if !l.trim().is_empty() {
            return serde_json::from_str::<Event>(l.trim_end())
                .ok()
                .map(|e| e.seq);
        }
        l.clear();
    }
    None
}
