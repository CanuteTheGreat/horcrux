//! Words that must not reach a log file: the id and the random name of a DISPOSABLE domain.
//!
//! A disposable domain "leaves nothing behind" (docs/DOMAINS.md). Its id (`dom` + 10 hex) and its random name
//! (`disposable-xxxxxx`) are registered here when the domain is made; every log writer of the API (tracing, the audit file,
//! the access log file) passes its bytes through [`apply`] first, which replaces each registered word with
//! [`REPLACEMENT`]. The registered words stay for the life of the process (a line about the domain that is written
//! after it was deleted is redacted as well); a restart empties the set, but by then every earlier line was written
//! redacted.
use std::borrow::Cow;
use std::collections::{HashSet, VecDeque};
use std::sync::RwLock;

pub const REPLACEMENT: &str = "disposable-domain";
/// Bound of the set (every log write scans for each word, so the set stays small): a host that creates more disposable domains
/// than this between two restarts forgets the oldest, which by then no log line is being written about.
const MAX_WORDS: usize = 2_000;

static WORDS: RwLock<Option<(HashSet<String>, VecDeque<String>)>> = RwLock::new(None);

/// Register words (an id, a name, a tap device name) of a disposable domain. Words shorter than 6 bytes are ignored.
pub fn register<I, S>(words: I)
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut g = WORDS.write().unwrap();
    let (set, order) = g.get_or_insert_with(Default::default);
    for w in words {
        let w = w.as_ref();
        if w.len() >= 6 && set.insert(w.to_string()) {
            order.push_back(w.to_string());
        }
    }
    while order.len() > MAX_WORDS {
        if let Some(old) = order.pop_front() {
            set.remove(&old);
        }
    }
}

/// Number of registered words (tests).
pub fn count() -> usize {
    WORDS.read().unwrap().as_ref().map_or(0, |(s, _)| s.len())
}

/// `bytes` with every registered word replaced. Returns the input untouched (no copy) when there is no registered word in it.
pub fn apply(bytes: &[u8]) -> Cow<'_, [u8]> {
    let g = WORDS.read().unwrap();
    let Some((set, _)) = g.as_ref() else {
        return Cow::Borrowed(bytes);
    };
    if set.is_empty() {
        return Cow::Borrowed(bytes);
    }
    let mut out: Option<Vec<u8>> = None;
    for w in set {
        let cur: &[u8] = out.as_deref().unwrap_or(bytes);
        if find(cur, w.as_bytes()).is_some() {
            out = Some(replace_all(cur, w.as_bytes(), REPLACEMENT.as_bytes()));
        }
    }
    match out {
        Some(v) => Cow::Owned(v),
        None => Cow::Borrowed(bytes),
    }
}

/// True when `s` names a registered word (a store that keeps per-VM rows skips such a key: a disposable domain has no history).
pub fn contains(s: &str) -> bool {
    matches!(apply_str(s), Cow::Owned(_))
}

/// `apply` for text.
pub fn apply_str(s: &str) -> Cow<'_, str> {
    match apply(s.as_bytes()) {
        Cow::Borrowed(_) => Cow::Borrowed(s),
        Cow::Owned(v) => Cow::Owned(String::from_utf8_lossy(&v).into_owned()),
    }
}

fn find(h: &[u8], n: &[u8]) -> Option<usize> {
    if n.is_empty() || h.len() < n.len() {
        return None;
    }
    h.windows(n.len()).position(|w| w == n)
}

fn replace_all(h: &[u8], n: &[u8], r: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(h.len());
    let mut i = 0;
    while i < h.len() {
        if h[i..].starts_with(n) {
            out.extend_from_slice(r);
            i += n.len();
        } else {
            out.push(h[i]);
            i += 1;
        }
    }
    out
}

/// A writer that redacts what it is given before it reaches `W` (stdout for the daemon's `tracing` output, which the
/// service manager sends to its log file or the journal).
pub struct Redacting<W: std::io::Write>(pub W);

impl<W: std::io::Write> std::io::Write for Redacting<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write_all(&apply(buf))?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

/// `MakeWriter` of [`Redacting`] stdout, for `tracing_subscriber::fmt().with_writer(..)`.
#[derive(Clone, Copy, Default)]
pub struct RedactedStdout;

impl RedactedStdout {
    pub fn make(&self) -> Redacting<std::io::Stdout> {
        Redacting(std::io::stdout())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registered_words_are_replaced_and_nothing_else() {
        register(["dom0123456789", "disposable-a1b2c3", "x"]);
        let s = apply_str("POST /api/domains/dom0123456789/start by disposable-a1b2c3 ok");
        assert_eq!(
            s,
            "POST /api/domains/disposable-domain/start by disposable-domain ok"
        );
        assert_eq!(apply_str("nothing to see"), "nothing to see");
        // a one-letter word is never registered
        assert_eq!(apply_str("x marks"), "x marks");
        let mut w = Redacting(Vec::new());
        use std::io::Write;
        w.write_all(b"line dom0123456789\n").unwrap();
        assert_eq!(w.0, b"line disposable-domain\n");
    }
}
