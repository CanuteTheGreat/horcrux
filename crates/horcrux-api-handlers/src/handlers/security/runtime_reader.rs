//! The reader of the sensor's output file (security.runtime): one reader per file, its position kept together with the file's
//! identity.
//!
//! Design. The helper writes `JSON lines` to one file per start of the sensor (`generation`); it may rotate the file to `NAME.1`.
//! The reader holds the OPEN file, the inode, the byte offset and the generation as one value, so
//!
//! * asking for the same generation again (an idempotent `sensor_start`, a status that is read twice) changes nothing;
//! * a rotated file is read to its end through the descriptor before the new file of the same name is opened at its start;
//! * a new generation (a restarted sensor, a new file) drains the old file, then reads the new one from its start, once;
//! * a file that got shorter (truncation) is read from its start;
//! * the position (generation, inode, offset) is saved in the API's own directory after the lines were handled, so a restart of
//!   the API continues where it stopped: the file is found again by inode (as `NAME` or as `NAME.1`); a sensor this API never
//!   read (no saved position, or another generation or file) is read from its END, so an old file is not replayed.
//!
//! Every line carries a key (generation, inode, byte offset of the line) that the event store uses to refuse a second copy.
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// A line of the output and where it came from: (generation, inode, byte offset of the line's first byte).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Followed {
    pub key: (u64, u64, u64),
    pub text: String,
}

/// What is saved between two runs of the API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    pub generation: u64,
    pub ino: u64,
    pub offset: u64,
}

/// Where a reader starts in a file it has not read before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attach {
    /// A sensor this process started: its file is new, read it from the start.
    Begin,
    /// A sensor that was already running: continue the saved position, else from the end.
    Adopt,
}

struct Cursor {
    generation: u64,
    file: File,
    ino: u64,
    offset: u64,
    carry: Vec<u8>,
}

impl Cursor {
    fn open(generation: u64, path: &Path, at: Option<u64>, end: bool) -> Option<Cursor> {
        let file = File::open(path).ok()?;
        let m = file.metadata().ok()?;
        let offset = match (at, end) {
            (Some(o), _) => o.min(m.len()),
            (None, true) => m.len(),
            (None, false) => 0,
        };
        tracing::debug!(
            target: "runtime_reader",
            "open generation={generation} path={} ino={} offset={offset} len={}",
            path.display(),
            m.ino(),
            m.len()
        );
        Some(Cursor {
            generation,
            file,
            ino: m.ino(),
            offset,
            carry: Vec::new(),
        })
    }

    /// Everything complete up to the end of the file as it is now.
    fn read(&mut self, out: &mut Vec<Followed>) {
        let Ok(m) = self.file.metadata() else {
            return;
        };
        if m.len() < self.offset {
            tracing::debug!(
                target: "runtime_reader",
                "truncated generation={} ino={} offset={} len={}: from the start",
                self.generation, self.ino, self.offset, m.len()
            );
            self.offset = 0;
            self.carry.clear();
        }
        loop {
            if self.file.seek(SeekFrom::Start(self.offset)).is_err() {
                return;
            }
            let mut buf = Vec::new();
            let _ = (&mut self.file).take(8 << 20).read_to_end(&mut buf);
            if buf.is_empty() {
                return;
            }
            let base = self.offset - self.carry.len() as u64;
            self.offset += buf.len() as u64;
            self.carry.extend_from_slice(&buf);
            let mut start = 0usize;
            while let Some(i) = self.carry[start..].iter().position(|b| *b == b'\n') {
                let l = &self.carry[start..start + i];
                tracing::debug!(
                    target: "runtime_reader",
                    "line generation={} ino={} offset={} bytes={} head={:?}",
                    self.generation,
                    self.ino,
                    base + start as u64,
                    l.len(),
                    String::from_utf8_lossy(&l[..l.len().min(48)])
                );
                out.push(Followed {
                    key: (self.generation, self.ino, base + start as u64),
                    text: String::from_utf8_lossy(l).into_owned(),
                });
                start += i + 1;
            }
            self.carry.drain(..start);
        }
    }
}

/// The one reader of one output file.
pub struct Follower {
    cur: Option<Cursor>,
    path: PathBuf,
    saved: Option<PathBuf>,
}

impl Follower {
    /// `saved`: where the position is kept (None: not at all).
    pub fn new(saved: Option<PathBuf>) -> Follower {
        Follower {
            cur: None,
            path: PathBuf::new(),
            saved,
        }
    }

    pub fn generation(&self) -> Option<u64> {
        self.cur.as_ref().map(|c| c.generation)
    }

    fn load(&self) -> Option<Saved> {
        serde_json::from_slice(&std::fs::read(self.saved.as_ref()?).ok()?).ok()
    }

    /// Write the position (only when it changed).
    pub fn save(&self) {
        let (Some(p), Some(c)) = (&self.saved, &self.cur) else {
            return;
        };
        let s = Saved {
            generation: c.generation,
            ino: c.ino,
            offset: c.offset - c.carry.len() as u64,
        };
        if self.load().as_ref() == Some(&s) {
            return;
        }
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let tmp = p.with_extension("tmp");
        if std::fs::write(&tmp, serde_json::to_vec(&s).unwrap_or_default()).is_ok() {
            let _ = std::fs::rename(&tmp, p);
        }
    }

    /// Follow `output` for `generation`. The same generation again is a no-op (the position is never reset); another one drains the
    /// file that was read until now and opens the new one.
    pub fn follow(&mut self, generation: u64, output: &str, how: Attach, out: &mut Vec<Followed>) {
        let path = PathBuf::from(output);
        if let Some(c) = &self.cur {
            if c.generation == generation && self.path == path {
                tracing::debug!(target: "runtime_reader", "keep generation={generation} ino={} offset={}", c.ino, c.offset);
                return;
            }
        }
        if let Some(mut old) = self.cur.take() {
            tracing::debug!(
                target: "runtime_reader",
                "switch from generation={} to generation={generation}: the old file is read to its end",
                old.generation
            );
            old.read(out);
        }
        self.path = path.clone();
        self.cur = match how {
            Attach::Begin => Cursor::open(generation, &path, None, false),
            Attach::Adopt => self.resume(generation, &path),
        };
    }

    fn resume(&self, generation: u64, path: &Path) -> Option<Cursor> {
        if let Some(s) = self.load().filter(|s| s.generation == generation) {
            let ino_of = |p: &Path| std::fs::metadata(p).ok().map(|m| m.ino());
            if ino_of(path) == Some(s.ino) {
                tracing::debug!(target: "runtime_reader", "resume generation={generation} ino={} offset={}", s.ino, s.offset);
                return Cursor::open(generation, path, Some(s.offset), false);
            }
            let rotated = rotated_name(path);
            if ino_of(&rotated) == Some(s.ino) {
                tracing::debug!(target: "runtime_reader", "resume in the rotated file generation={generation} ino={} offset={}", s.ino, s.offset);
                return Cursor::open(generation, &rotated, Some(s.offset), false);
            }
            tracing::debug!(target: "runtime_reader", "saved file {} is gone: the new file is read from its start", s.ino);
            return Cursor::open(generation, path, None, false);
        }
        Cursor::open(generation, path, None, true)
    }

    /// New lines since the last call. A rotated file is read to its end, then the file of the same name from its start.
    pub fn poll(&mut self, out: &mut Vec<Followed>) {
        let Some(c) = self.cur.as_mut() else {
            return;
        };
        c.read(out);
        let now = std::fs::metadata(&self.path).ok().map(|m| m.ino());
        if let Some(ino) = now.filter(|i| *i != c.ino) {
            let g = c.generation;
            tracing::debug!(target: "runtime_reader", "rotated generation={g}: ino {} -> {ino}", c.ino);
            self.cur = Cursor::open(g, &self.path, None, false);
            if let Some(c) = self.cur.as_mut() {
                c.read(out);
            }
        }
    }

    /// The sensor is gone: read what is left, then let go.
    pub fn finish(&mut self, out: &mut Vec<Followed>) {
        if let Some(mut c) = self.cur.take() {
            tracing::debug!(target: "runtime_reader", "finish generation={}", c.generation);
            c.read(out);
        }
    }
}

/// `x/sensor.jsonl` -> `x/sensor.jsonl.1` (the name the helper rotates to).
pub fn rotated_name(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".1");
    PathBuf::from(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn lab(name: &str) -> (PathBuf, PathBuf) {
        let d = std::env::temp_dir().join(format!("hx-reader-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        (d.join("out.jsonl"), d.join("pos.json"))
    }
    fn append(p: &Path, t: &str) {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)
            .unwrap()
            .write_all(t.as_bytes())
            .unwrap();
    }
    fn texts(v: &[Followed]) -> Vec<&str> {
        v.iter().map(|f| f.text.as_str()).collect()
    }
    fn poll(f: &mut Follower) -> Vec<Followed> {
        let mut o = vec![];
        f.poll(&mut o);
        o
    }

    #[test]
    fn an_idempotent_start_or_a_transient_status_does_not_reread() {
        let (out, pos) = lab("idem");
        append(&out, "a\nb\n");
        let mut f = Follower::new(Some(pos));
        let mut o = vec![];
        f.follow(1, out.to_str().unwrap(), Attach::Begin, &mut o);
        f.poll(&mut o);
        assert_eq!(texts(&o), ["a", "b"]);
        // the start answers the running sensor again (same generation), the status adoption as well: nothing is read twice
        for how in [Attach::Begin, Attach::Adopt, Attach::Begin] {
            let mut o = vec![];
            f.follow(1, out.to_str().unwrap(), how, &mut o);
            f.poll(&mut o);
            assert!(o.is_empty(), "{o:?}");
        }
        append(&out, "c\n");
        assert_eq!(texts(&poll(&mut f)), ["c"]);
    }

    #[test]
    fn two_ticks_are_one_reader() {
        let (out, pos) = lab("ticks");
        append(&out, "a\n");
        let mut f = Follower::new(Some(pos));
        let mut all = vec![];
        f.follow(1, out.to_str().unwrap(), Attach::Begin, &mut all);
        for _ in 0..3 {
            f.poll(&mut all);
            f.follow(1, out.to_str().unwrap(), Attach::Adopt, &mut all);
            f.poll(&mut all);
        }
        append(&out, "b\n");
        for _ in 0..3 {
            f.poll(&mut all);
        }
        assert_eq!(texts(&all), ["a", "b"]);
        // every line has its own key
        assert_ne!(all[0].key, all[1].key);
    }

    #[test]
    fn a_restart_of_the_api_continues_where_it_stopped() {
        let (out, pos) = lab("restart");
        append(&out, "a\nb\n");
        let mut f = Follower::new(Some(pos.clone()));
        let mut o = vec![];
        f.follow(7, out.to_str().unwrap(), Attach::Begin, &mut o);
        f.poll(&mut o);
        f.save();
        assert_eq!(o.len(), 2);
        drop(f);
        // lines arrive while the API is down
        append(&out, "c\npart");
        let mut g = Follower::new(Some(pos.clone()));
        let mut o = vec![];
        g.follow(7, out.to_str().unwrap(), Attach::Adopt, &mut o);
        g.poll(&mut o);
        assert_eq!(texts(&o), ["c"]);
        g.save();
        // the partial line is still the next one
        append(&out, "ial\n");
        assert_eq!(texts(&poll(&mut g)), ["partial"]);
        // without a saved position (or another generation) a running sensor is adopted at its end
        let (out2, _) = lab("restart2");
        append(&out2, "old\n");
        let mut h = Follower::new(Some(pos));
        let mut o = vec![];
        h.follow(8, out2.to_str().unwrap(), Attach::Adopt, &mut o);
        h.poll(&mut o);
        assert!(o.is_empty());
        append(&out2, "new\n");
        assert_eq!(texts(&poll(&mut h)), ["new"]);
    }

    #[test]
    fn a_rotated_file_is_read_to_its_end_first() {
        let (out, pos) = lab("rotate");
        append(&out, "a\n");
        let mut f = Follower::new(Some(pos.clone()));
        let mut o = vec![];
        f.follow(1, out.to_str().unwrap(), Attach::Begin, &mut o);
        f.poll(&mut o);
        // lines are written, then the file is rotated before the reader polls, and the new file has lines too
        append(&out, "b\nc\n");
        std::fs::rename(&out, rotated_name(&out)).unwrap();
        append(&out, "d\n");
        let mut o = vec![];
        f.poll(&mut o);
        assert_eq!(texts(&o), ["b", "c", "d"]);
        append(&out, "e\n");
        assert_eq!(texts(&poll(&mut f)), ["e"]);
        // and across a restart of the API: saved in the file that was rotated meanwhile
        f.save();
        append(&out, "f\n");
        std::fs::rename(&out, rotated_name(&out)).unwrap();
        append(&out, "g\n");
        let mut g = Follower::new(Some(pos));
        let mut o = vec![];
        g.follow(1, out.to_str().unwrap(), Attach::Adopt, &mut o);
        g.poll(&mut o);
        assert_eq!(texts(&o), ["f", "g"]);
    }

    #[test]
    fn a_truncated_file_is_read_from_its_start() {
        let (out, pos) = lab("trunc");
        append(&out, "aaaa\nbbbb\n");
        let mut f = Follower::new(Some(pos));
        let mut o = vec![];
        f.follow(1, out.to_str().unwrap(), Attach::Begin, &mut o);
        f.poll(&mut o);
        std::fs::write(&out, "c\n").unwrap();
        assert_eq!(texts(&poll(&mut f)), ["c"]);
    }

    #[test]
    fn a_new_generation_is_read_once_from_its_start() {
        let (out, pos) = lab("gen");
        append(&out, "a\n");
        let mut f = Follower::new(Some(pos));
        let mut o = vec![];
        f.follow(1, out.to_str().unwrap(), Attach::Begin, &mut o);
        f.poll(&mut o);
        // the old sensor wrote one more line, then a new start replaced the file
        append(&out, "last\n");
        std::fs::remove_file(&out).unwrap();
        append(&out, "x\ny\n");
        let mut o = vec![];
        f.follow(2, out.to_str().unwrap(), Attach::Begin, &mut o);
        f.poll(&mut o);
        assert_eq!(texts(&o), ["last", "x", "y"]);
        // asked for again (idempotent) or polled: once only
        let mut o = vec![];
        f.follow(2, out.to_str().unwrap(), Attach::Begin, &mut o);
        f.poll(&mut o);
        f.poll(&mut o);
        assert!(o.is_empty());
    }
}
