//! The questions of the node (policy `ask`) at a native viewer: "may this domain's clipboard or file leave, or come in?".
//!
//! The node holds the request and sends `{"t":"ask","id","dir","kind","summary","preview"}` on the `ctl` channel (only the node writes
//! that channel; the guest has no way to produce one). The viewer shows the question in its own box, outside the picture, and the
//! user's click is sent to `POST /api/console/<vm>/hxc/asks/<id>`; only that call lets anything through, once. Nothing else the client
//! does (a keypress into the picture, a click on a button the guest drew) is ever an answer. Deny, Escape, no answer in two minutes, a
//! closed viewer: the node delivers nothing.
use crate::net::Api;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

/// At most this many open questions per viewer (the node caps them too); more are dropped, which the node counts as a no.
pub const MAX_OPEN: usize = 4;
/// A bit longer than the node's 120 s.
pub const TTL: Duration = Duration::from_secs(125);
const MAX_TEXT: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    /// Out of the domain, onto the owner's screen.
    Out,
    /// From the owner's screen into the domain.
    In,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Clipboard,
    File,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ask {
    pub id: String,
    pub dir: Dir,
    pub kind: Kind,
    /// Host-computed ("text, 12 characters").
    pub summary: String,
    /// Guest or user text, to be drawn as plain text in its own marked box, never as part of the sentence.
    pub preview: String,
    pub at: Instant,
}

fn clean(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_control()
                || ('\u{202a}'..='\u{202e}').contains(&c)
                || ('\u{2066}'..='\u{2069}').contains(&c)
            {
                '\u{fffd}'
            } else {
                c
            }
        })
        .take(MAX_TEXT)
        .collect()
}

impl Ask {
    /// The sentence, built here from the host's own fields and the trust label (never from the guest's text).
    pub fn sentence(&self, who: &str) -> String {
        let verb = match (self.kind, self.dir) {
            (Kind::File, Dir::Out) => "send a file to your screen",
            (Kind::File, Dir::In) => "receive a file from your screen",
            (Kind::Clipboard, Dir::Out) => "copy text to your clipboard",
            (Kind::Clipboard, Dir::In) => "paste text from your clipboard",
        };
        format!("{who} would like to {verb}? {}", self.summary)
    }
}

#[derive(Debug, Default)]
pub struct AskQueue {
    q: Vec<Ask>,
    pub dropped: u64,
}

impl AskQueue {
    /// A `ctl` message; true when it was a well-formed question that is now queued.
    pub fn push(&mut self, m: &Value, now: Instant) -> bool {
        if m["t"] != "ask" {
            return false;
        }
        let Some(id) = m["id"].as_str().filter(|i| {
            (8..=64).contains(&i.len()) && i.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
        }) else {
            self.dropped += 1;
            return false;
        };
        if self.q.len() >= MAX_OPEN || self.q.iter().any(|a| a.id == id) {
            self.dropped += 1;
            return false;
        }
        self.q.push(Ask {
            id: id.to_string(),
            dir: if m["dir"] == "in" { Dir::In } else { Dir::Out },
            kind: if m["kind"] == "file" {
                Kind::File
            } else {
                Kind::Clipboard
            },
            summary: clean(m["summary"].as_str().unwrap_or("")),
            preview: clean(m["preview"].as_str().unwrap_or("")),
            at: now,
        });
        true
    }

    pub fn front(&self) -> Option<&Ask> {
        self.q.first()
    }

    /// The open questions, oldest first (additive, for the mobile apps' list).
    pub fn items(&self) -> &[Ask] {
        &self.q
    }

    /// Remove the question `id` (it was answered); false when there is none.
    pub fn remove(&mut self, id: &str) -> bool {
        let n = self.q.len();
        self.q.retain(|a| a.id != id);
        self.q.len() != n
    }

    pub fn len(&self) -> usize {
        self.q.len()
    }

    pub fn is_empty(&self) -> bool {
        self.q.is_empty()
    }

    /// Remove the front question (it was answered). Returns it.
    pub fn take_front(&mut self) -> Option<Ask> {
        (!self.q.is_empty()).then(|| self.q.remove(0))
    }

    /// Forget questions older than [`TTL`]; true when the front changed.
    pub fn expire(&mut self, now: Instant) -> bool {
        let n = self.q.len();
        self.q.retain(|a| now.saturating_duration_since(a.at) < TTL);
        self.q.len() != n
    }

    pub fn clear(&mut self) {
        self.q.clear();
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// The node took the answer (`result` as it says: delivered, denied, ...).
    Sent(String),
    /// 403: only the owner of the domain may answer. The request stays a no.
    OnlyOwner,
    /// The node could not be reached or did not know the question (expired). It stays a no.
    Failed(String),
}

/// Send the user's click.
pub async fn answer(api: &Api, vm: &str, id: &str, allow: bool) -> Answer {
    let body = json!({"answer": if allow {"allow"} else {"deny"}});
    match api
        .post_status(&format!("/console/{vm}/hxc/asks/{id}"), body)
        .await
    {
        Ok((200, v)) => Answer::Sent(v["result"].as_str().unwrap_or("").to_string()),
        Ok((403, _)) => Answer::OnlyOwner,
        Ok((s, v)) => Answer::Failed(format!("{s} {v}")),
        Err(e) => Answer::Failed(e),
    }
}

pub const ONLY_OWNER: &str =
    "Only the owner of this domain may answer this question. It stays unanswered (no).";

#[cfg(test)]
mod tests {
    use super::*;

    fn m(id: &str) -> Value {
        json!({"t":"ask","id":id,"dir":"out","kind":"clipboard","summary":"text, 5 characters","preview":"hello"})
    }

    #[test]
    fn a_good_question_is_queued_and_read_by_host_fields() {
        let mut q = AskQueue::default();
        let now = Instant::now();
        assert!(q.push(&m("0123456789abcdef"), now));
        let a = q.front().unwrap();
        assert_eq!((a.dir, a.kind), (Dir::Out, Kind::Clipboard));
        assert_eq!(
            a.sentence("WORK (work)"),
            "WORK (work) would like to copy text to your clipboard? text, 5 characters"
        );
        assert_eq!(a.preview, "hello");
    }

    #[test]
    fn bad_ids_duplicates_and_floods_are_dropped() {
        let mut q = AskQueue::default();
        let now = Instant::now();
        for bad in [
            "",
            "abc",
            "ZZZZZZZZZZ",
            "0123456789ABCDEF",
            "../../etc/passwd",
            &"a".repeat(65),
        ] {
            assert!(!q.push(&m(bad), now), "{bad}");
        }
        assert!(q.push(&m("aaaaaaaa"), now));
        assert!(!q.push(&m("aaaaaaaa"), now), "duplicate");
        for i in 0..50 {
            q.push(&m(&format!("{i:08x}")), now);
        }
        assert_eq!(q.len(), MAX_OPEN);
        assert!(!q.push(&json!({"t":"other"}), now));
    }

    #[test]
    fn the_preview_cannot_carry_controls_or_a_bidi_override() {
        let mut q = AskQueue::default();
        let mut v = m("0123456789abcdef");
        v["preview"] = json!("Allow\r\n\u{202e}this\u{0}".repeat(100));
        v["summary"] = json!("x".repeat(5000));
        assert!(q.push(&v, Instant::now()));
        let a = q.front().unwrap();
        assert!(a.preview.chars().count() <= MAX_TEXT && a.summary.chars().count() <= MAX_TEXT);
        assert!(!a.preview.chars().any(|c| c.is_control() || c == '\u{202e}'));
    }

    #[test]
    fn questions_expire_and_leave_in_order() {
        let mut q = AskQueue::default();
        let t0 = Instant::now();
        q.push(&m("aaaaaaaa"), t0);
        q.push(&m("bbbbbbbb"), t0 + Duration::from_secs(100));
        assert!(!q.expire(t0 + Duration::from_secs(100)));
        assert!(q.expire(t0 + Duration::from_secs(130)));
        assert_eq!(q.take_front().unwrap().id, "bbbbbbbb");
        assert!(q.take_front().is_none());
    }
}
