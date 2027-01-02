//! Recording from the microphone: its own permission, its own question, a sign while it lasts (pure state machine: no I/O, no clock).
//!
//! * **Playback is a different thing** (`audio.rs`, unchanged). Recording is decided by the `[[mic]]` rules of the policy file: default deny.
//! * **A domain asks by connecting** to the host on vsock 4312 (its identity is the CID the host gave it). Nothing is recorded until the policy says
//!   `allow`, or says `ask` and the owner answered yes. The question is held and drawn by the HOST (page, command line); the audio VM is not involved
//!   until the answer is yes, and the domain's connection only waits.
//! * **One recording per domain.** A second connection while one is recording or waiting is refused.
//! * **The sign**: while any domain records, the state holds a `Recording` for it. The page, `horcrux svcvm status` and `horcrux svcvm forwards` show it
//!   for as long as it exists; it cannot be hidden by the domain (it is the host's own record of the host's own relay).
//! * **Every end has a sentence**: stopped by the owner, the policy changed to deny, the domain closed, the audio VM went away.
//! * **Nothing is persisted**: a restart of the daemon ends every recording and every question.

use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// seconds a domain's connection waits for the owner's answer (no answer = no)
pub const ASK_TTL: u64 = 60;
pub const MAX_ASKS: usize = 8;
pub const MAX_REC: usize = 4;
pub const MAX_NOTICES: usize = 32;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct MicAsk {
    pub id: String,
    pub domain: String,
    pub label: String,
    pub since: u64,
    pub expires: u64,
    pub rule_line: Option<usize>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Recording {
    pub domain: String,
    pub since: u64,
    /// the owner answered a question for it (otherwise the policy said `allow`)
    pub asked: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct MicNotice {
    pub at: u64,
    pub domain: String,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Allow,
    Ask,
    Deny,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Begin {
    /// not now, and why (for the log; the domain just sees the connection close)
    Refuse(String),
    /// recording may start
    Record,
    /// a question is open: poll for the answer
    Wait(String),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Poll {
    Pending,
    Yes,
    No(String),
}

#[derive(Default)]
pub struct Mic {
    asks: BTreeMap<String, MicAsk>,
    answers: BTreeMap<String, bool>,
    rec: BTreeMap<String, Recording>,
    stops: BTreeSet<String>,
    notices: VecDeque<MicNotice>,
    next: u64,
    results: BTreeMap<u64, (bool, String, u64)>,
}

impl Mic {
    pub fn new() -> Mic {
        Mic::default()
    }

    fn notice(&mut self, domain: &str, text: impl Into<String>, now: u64) {
        self.notices.push_back(MicNotice {
            at: now,
            domain: domain.into(),
            text: text.into(),
        });
        while self.notices.len() > MAX_NOTICES {
            self.notices.pop_front();
        }
    }

    pub fn is_busy(&self, domain: &str) -> bool {
        self.rec.contains_key(domain) || self.asks.values().any(|a| a.domain == domain)
    }

    /// A domain connected and asked to record. `kind` and `line` are the policy's answer for this domain right now.
    pub fn begin(
        &mut self,
        domain: &str,
        label: &str,
        kind: Kind,
        line: Option<usize>,
        reason: &str,
        now: u64,
    ) -> Begin {
        if self.is_busy(domain) {
            return Begin::Refuse(
                "this domain already records or waits for an answer (one at a time)".into(),
            );
        }
        match kind {
            Kind::Deny => {
                self.notice(
                    domain,
                    format!(
                        "{domain} asked to record from the microphone and was refused: {reason}"
                    ),
                    now,
                );
                Begin::Refuse(format!("policy: {reason}"))
            }
            Kind::Allow => {
                if self.rec.len() >= MAX_REC {
                    return Begin::Refuse("too many recordings at once".into());
                }
                self.start(domain, false, now);
                Begin::Record
            }
            Kind::Ask => {
                if self.asks.len() >= MAX_ASKS {
                    return Begin::Refuse("too many open questions: counted as no".into());
                }
                self.next += 1;
                let id = format!("m{}", self.next);
                self.asks.insert(
                    id.clone(),
                    MicAsk {
                        id: id.clone(),
                        domain: domain.into(),
                        label: label.into(),
                        since: now,
                        expires: now + ASK_TTL,
                        rule_line: line,
                    },
                );
                Begin::Wait(id)
            }
        }
    }

    fn start(&mut self, domain: &str, asked: bool, now: u64) {
        self.rec.insert(
            domain.into(),
            Recording {
                domain: domain.into(),
                since: now,
                asked,
            },
        );
        self.notice(
            domain,
            format!("{domain} is recording from the microphone"),
            now,
        );
    }

    /// The domain hung up while its question was open: the question goes with it.
    pub fn drop_ask(&mut self, ask: &str, now: u64) {
        if let Some(a) = self.asks.remove(ask) {
            self.answers.remove(ask);
            self.notice(
                &a.domain,
                format!("{} stopped asking to record", a.domain),
                now,
            );
        }
    }

    /// The owner's answer to a question (from the page, the command line or the API).
    pub fn answer(&mut self, ask: &str, yes: bool, now: u64) -> Result<String, String> {
        let Some(a) = self.asks.get(ask) else {
            return Err("no such question (it may have timed out: nothing is recorded)".into());
        };
        if now >= a.expires {
            return Err("that question has timed out: nothing is recorded".into());
        }
        self.answers.insert(ask.into(), yes);
        Ok(if yes {
            "yes: the domain may record until you stop it".into()
        } else {
            "no: nothing is recorded".into()
        })
    }

    /// The domain's connection asks what became of its question.
    pub fn poll(&mut self, ask: &str, now: u64) -> Poll {
        let Some(a) = self.asks.get(ask).cloned() else {
            return Poll::No("the question is gone".into());
        };
        match self.answers.remove(ask) {
            Some(true) => {
                self.asks.remove(ask);
                if self.rec.len() >= MAX_REC {
                    return Poll::No("too many recordings at once".into());
                }
                self.start(&a.domain, true, now);
                Poll::Yes
            }
            Some(false) => {
                self.asks.remove(ask);
                self.notice(
                    &a.domain,
                    format!("{} was not allowed to record: you said no", a.domain),
                    now,
                );
                Poll::No("the owner said no".into())
            }
            None if now >= a.expires => {
                self.asks.remove(ask);
                self.notice(
                    &a.domain,
                    format!("{} was not allowed to record: no answer in time", a.domain),
                    now,
                );
                Poll::No("no answer in time".into())
            }
            None => Poll::Pending,
        }
    }

    /// Asked from the relay loop: must the recording of `domain` end now? `kind` = the policy's answer now. A recording the owner allowed
    /// survives a policy that turns to `ask`; a policy that turns to `deny` ends it.
    pub fn must_stop(&mut self, domain: &str, kind: Kind) -> Option<String> {
        if !self.rec.contains_key(domain) {
            return Some("the recording is not registered any more".into());
        }
        if self.stops.contains(domain) {
            return Some("you stopped it".into());
        }
        match kind {
            Kind::Deny => Some("the policy now says no".into()),
            Kind::Ask if !self.rec[domain].asked => Some("the policy now asks again".into()),
            _ => None,
        }
    }

    /// The relay is over.
    pub fn end(&mut self, domain: &str, why: &str, now: u64) {
        if self.rec.remove(domain).is_some() {
            self.notice(domain, format!("{domain} no longer records: {why}"), now);
        }
        self.stops.remove(domain);
    }

    /// The owner stops a recording.
    pub fn stop(&mut self, domain: &str) -> Result<String, String> {
        if !self.rec.contains_key(domain) {
            return Err(format!("{domain} is not recording"));
        }
        self.stops.insert(domain.into());
        Ok(format!("stopping the recording of {domain}"))
    }

    pub fn set_result(&mut self, id: u64, ok: bool, msg: impl Into<String>, now: u64) {
        self.results.insert(id, (ok, msg.into(), now));
        while self.results.len() > 64 {
            let first = *self.results.keys().next().expect("not empty");
            self.results.remove(&first);
        }
    }

    pub fn recording(&self) -> Vec<&Recording> {
        self.rec.values().collect()
    }

    pub fn document(&self, now: u64) -> Value {
        let results: BTreeMap<String, Value> = self
            .results
            .iter()
            .map(|(k, (ok, m, at))| (k.to_string(), json!({"ok": ok, "message": m, "at": at})))
            .collect();
        json!({
            "at": now,
            "asks": self.asks.values().collect::<Vec<_>>(),
            "recording": self.rec.values().collect::<Vec<_>>(),
            "notices": self.notices.iter().rev().take(20).collect::<Vec<_>>(),
            "results": results,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_deny_records_nothing_and_leaves_a_sentence() {
        let mut m = Mic::new();
        let b = m.begin(
            "work",
            "blue",
            Kind::Deny,
            None,
            "no mic rule names this domain",
            10,
        );
        assert!(matches!(b, Begin::Refuse(_)));
        assert!(m.recording().is_empty());
        assert!(m.document(10)["notices"][0]["text"]
            .as_str()
            .unwrap()
            .contains("refused"));
    }

    #[test]
    fn ask_waits_for_the_owner_and_only_yes_records() {
        let mut m = Mic::new();
        let Begin::Wait(id) = m.begin("work", "blue", Kind::Ask, Some(3), "", 10) else {
            panic!()
        };
        assert_eq!(m.poll(&id, 11), Poll::Pending);
        assert!(m.recording().is_empty());
        m.answer(&id, true, 12).unwrap();
        assert_eq!(m.poll(&id, 12), Poll::Yes);
        assert_eq!(m.recording().len(), 1);
        assert!(m.recording()[0].asked);
    }

    #[test]
    fn no_answer_is_no_and_a_late_yes_is_refused() {
        let mut m = Mic::new();
        let Begin::Wait(id) = m.begin("work", "blue", Kind::Ask, None, "", 10) else {
            panic!()
        };
        assert!(matches!(m.poll(&id, 10 + ASK_TTL), Poll::No(_)));
        assert!(m.answer(&id, true, 10 + ASK_TTL + 1).is_err());
        assert!(m.recording().is_empty());
    }

    #[test]
    fn no_means_no_and_asks_again_next_time() {
        let mut m = Mic::new();
        let Begin::Wait(id) = m.begin("work", "blue", Kind::Ask, None, "", 10) else {
            panic!()
        };
        m.answer(&id, false, 11).unwrap();
        assert!(matches!(m.poll(&id, 11), Poll::No(_)));
        assert!(matches!(
            m.begin("work", "blue", Kind::Ask, None, "", 12),
            Begin::Wait(_)
        ));
    }

    #[test]
    fn one_recording_or_question_per_domain() {
        let mut m = Mic::new();
        assert_eq!(
            m.begin("work", "blue", Kind::Allow, None, "", 1),
            Begin::Record
        );
        assert!(matches!(
            m.begin("work", "blue", Kind::Allow, None, "", 2),
            Begin::Refuse(_)
        ));
        assert!(matches!(
            m.begin("work", "blue", Kind::Ask, None, "", 2),
            Begin::Refuse(_)
        ));
    }

    #[test]
    fn the_owner_stops_it_and_a_deny_cuts_it_but_an_asked_one_survives_ask() {
        let mut m = Mic::new();
        assert_eq!(
            m.begin("a", "blue", Kind::Allow, None, "", 1),
            Begin::Record
        );
        assert_eq!(m.must_stop("a", Kind::Allow), None);
        assert!(m.must_stop("a", Kind::Ask).is_some()); // allowed by policy only: asks again
        assert!(m.must_stop("a", Kind::Deny).is_some());
        m.stop("a").unwrap();
        assert!(m.must_stop("a", Kind::Allow).is_some());
        m.end("a", "you stopped it", 5);
        assert!(m.recording().is_empty());
        let Begin::Wait(id) = m.begin("b", "blue", Kind::Ask, None, "", 1) else {
            panic!()
        };
        m.answer(&id, true, 2).unwrap();
        assert_eq!(m.poll(&id, 2), Poll::Yes);
        assert_eq!(m.must_stop("b", Kind::Ask), None);
        assert!(m.must_stop("b", Kind::Deny).is_some());
    }

    #[test]
    fn limits_hold() {
        let mut m = Mic::new();
        for i in 0..MAX_ASKS {
            assert!(matches!(
                m.begin(&format!("d{i}"), "blue", Kind::Ask, None, "", 1),
                Begin::Wait(_)
            ));
        }
        assert!(matches!(
            m.begin("x", "blue", Kind::Ask, None, "", 1),
            Begin::Refuse(_)
        ));
        for i in 0..200 {
            m.notice("x", format!("n{i}"), 1);
        }
        assert!(m.document(1)["notices"].as_array().unwrap().len() <= 20);
    }

    #[test]
    fn a_question_that_does_not_exist_cannot_be_answered() {
        let mut m = Mic::new();
        assert!(m.answer("m99", true, 1).is_err());
        assert!(m.stop("nobody").is_err());
    }
}
