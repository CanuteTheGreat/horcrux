//! Audio policy and the rules of the playback relay.
//!
//! A domain plays sound by connecting to the HOST on vsock 4311 and sending one header line and raw PCM. (Guests cannot talk to each other over vsock,
//! only to the host: the host relays to the audio VM, which mixes and drives the sound card.) The identity of the stream is the vsock CID the host
//! gave that domain, never anything the guest writes. Rules:
//! * a domain without a `play` permission is read and DISCARDED at the host: nothing reaches the audio VM, so a muted domain cannot be heard even if
//!   the audio VM is hostile or buggy;
//! * muted by default: domains whose label colour is `red` (untrusted) or `black` (vault), and any domain the host cannot label;
//! * one stream per domain at a time; a second connection is refused;
//! * only s16le, 48000 Hz, 2 channels (one format means nothing to parse in the VM);
//! * the rate is capped at twice real time (a flood of PCM cannot pile up in the VM);
//! * recording (microphone) is NOT decided here: it has its own `[[mic]]` rule in the policy file, its own question and its own sign (`mic.rs`); the
//!   `capture` flag of this table is always false and cannot be set.

use crate::store::{AudioRule, State};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::io::{Read, Write};

/// the only stream format: signed 16 bit little endian, 48 kHz, stereo
pub const FRAME_BYTES: usize = 4;
pub const BYTES_PER_SEC: u64 = 48_000 * FRAME_BYTES as u64;
pub const HEADER_MAX: usize = 256;

/// What the host knows about a domain: `/run/horcrux/occlumency/domains.json`, written by the domains side (the policy lane reads the same file).
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct DomainRef {
    pub id: String,
    /// the verified trust colour name
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub vsock_cid: Option<u32>,
}

pub fn load_domains(path: &std::path::Path) -> Result<Vec<DomainRef>, String> {
    match std::fs::read(path) {
        Ok(b) if b.len() <= 4 << 20 => {
            serde_json::from_slice(&b).map_err(|e| format!("{}: {e}", path.display()))
        }
        Ok(_) => Err("domains.json too large".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

pub fn valid_domain_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 24
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

/// The default for a domain the owner made no explicit choice for.
pub fn default_rule(label: &str) -> AudioRule {
    AudioRule {
        play: !matches!(label, "red" | "black" | ""),
        capture: false,
    }
}
pub fn rule_for(st: &State, d: &DomainRef) -> AudioRule {
    let mut r = st
        .audio
        .get(&d.id)
        .cloned()
        .unwrap_or_else(|| default_rule(&d.label));
    r.capture = false;
    r
}
pub fn set_rule(
    st: &mut State,
    domain: &str,
    play: bool,
    capture: bool,
    domains: &[DomainRef],
) -> Result<(), String> {
    if !domains.iter().any(|d| d.id == domain) {
        return Err(format!("no domain {domain:?}"));
    }
    if capture {
        return Err("recording is not set here: it has its own rule ([[mic]] in the policy file) and its own question; this table only governs playback".into());
    }
    st.audio.insert(
        domain.into(),
        AudioRule {
            play,
            capture: false,
        },
    );
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub enum Admit {
    Accept { domain: String, play: bool },
    Refuse(String),
}
/// A connection arrived from vsock CID `cid` on the playback port.
pub fn admit(cid: u32, domains: &[DomainRef], st: &State, active: &BTreeSet<String>) -> Admit {
    let Some(d) = domains.iter().find(|d| d.vsock_cid == Some(cid)) else {
        return Admit::Refuse(format!("CID {cid} is not a domain of this host"));
    };
    if !valid_domain_id(&d.id) {
        return Admit::Refuse("domain id not usable as a stream name".into());
    }
    if active.contains(&d.id) {
        return Admit::Refuse("this domain already has a stream (one per domain)".into());
    }
    Admit::Accept {
        domain: d.id.clone(),
        play: rule_for(st, d).play,
    }
}

/// The only accepted header: `{"fmt":"s16le","rate":48000,"ch":2}` (key order and spaces free, nothing else allowed).
pub fn parse_header(line: &str) -> Result<(), String> {
    let v: serde_json::Value =
        serde_json::from_str(line).map_err(|e| format!("bad header: {e}"))?;
    let o = v.as_object().ok_or("header is not an object")?;
    if o.len() != 3
        || o.get("fmt").and_then(|x| x.as_str()) != Some("s16le")
        || o.get("rate").and_then(|x| x.as_u64()) != Some(48_000)
        || o.get("ch").and_then(|x| x.as_u64()) != Some(2)
    {
        return Err("only s16le 48000 Hz 2 channels is accepted".into());
    }
    Ok(())
}
/// The header the host sends to the audio VM for one stream. `domain` was validated by `admit`.
pub fn vm_header(domain: &str) -> String {
    format!(r#"{{"stream":"{domain}","fmt":"s16le","rate":48000,"ch":2}}"#)
}

/// The header the host sends to the audio VM for one RECORDING of `domain` (validated by `admit`-like checks before).
pub fn vm_capture_header(domain: &str) -> String {
    format!(r#"{{"stream":"{domain}","dir":"capture","fmt":"s16le","rate":48000,"ch":2}}"#)
}

/// Token bucket: `BYTES_PER_SEC * 2` bytes per second, one second of burst.
pub struct Budget {
    tokens: f64,
    last_ms: u64,
}
impl Budget {
    pub fn new(now_ms: u64) -> Budget {
        Budget {
            tokens: (BYTES_PER_SEC * 2) as f64,
            last_ms: now_ms,
        }
    }
    /// how many of `n` bytes may pass now
    pub fn take(&mut self, now_ms: u64, n: usize) -> usize {
        let cap = (BYTES_PER_SEC * 2) as f64;
        self.tokens =
            (self.tokens + now_ms.saturating_sub(self.last_ms) as f64 * cap / 1000.0).min(cap);
        self.last_ms = now_ms;
        let ok = (n as f64).min(self.tokens) as usize;
        self.tokens -= ok as f64;
        ok
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Stats {
    pub forwarded: u64,
    pub muted_discarded: u64,
    pub rate_dropped: u64,
}

/// Copy PCM from the domain to the audio VM, applying the policy chunk by chunk. `sink` is `None` for a muted domain (read and discard).
/// `play_now` is asked before every chunk: when the owner mutes the domain mid-stream the sink is dropped (the audio VM sees the stream end).
/// `now_ms` is the clock. Returns when the domain closes, or on a read/write error.
pub fn relay<R: Read, W: Write>(
    mut from: R,
    mut sink: Option<W>,
    mut play_now: impl FnMut() -> bool,
    mut now_ms: impl FnMut() -> u64,
) -> Stats {
    let mut st = Stats::default();
    let mut budget = Budget::new(now_ms());
    let mut buf = [0u8; 4096];
    loop {
        let n = match from.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        if sink.is_some() && !play_now() {
            sink = None; // muted mid-stream: the audio VM's stream ends here
        }
        let Some(w) = sink.as_mut() else {
            st.muted_discarded += n as u64;
            continue;
        };
        // whole frames only
        let allowed = budget.take(now_ms(), n) / FRAME_BYTES * FRAME_BYTES;
        st.rate_dropped += (n - allowed) as u64;
        if allowed > 0 {
            if w.write_all(&buf[..allowed]).is_err() {
                break;
            }
            st.forwarded += allowed as u64;
        }
    }
    st
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::io::Cursor;

    fn doms() -> Vec<DomainRef> {
        vec![
            DomainRef {
                id: "work1".into(),
                label: "blue".into(),
                vsock_cid: Some(1001),
            },
            DomainRef {
                id: "bad1".into(),
                label: "red".into(),
                vsock_cid: Some(1002),
            },
            DomainRef {
                id: "vault1".into(),
                label: "black".into(),
                vsock_cid: Some(1003),
            },
            DomainRef {
                id: "weird".into(),
                label: "".into(),
                vsock_cid: Some(1004),
            },
            DomainRef {
                id: "nocid".into(),
                label: "green".into(),
                vsock_cid: None,
            },
        ]
    }

    #[test]
    fn untrusted_and_vault_and_unlabelled_domains_are_muted_by_default() {
        let st = State::default();
        let p: Vec<(String, bool)> = doms()
            .iter()
            .map(|d| (d.id.clone(), rule_for(&st, d).play))
            .collect();
        assert_eq!(
            p,
            vec![
                ("work1".to_string(), true),
                ("bad1".into(), false),
                ("vault1".into(), false),
                ("weird".into(), false),
                ("nocid".into(), true)
            ]
        );
    }
    #[test]
    fn the_owner_can_unmute_and_mute_and_capture_is_refused_everywhere() {
        let mut st = State::default();
        set_rule(&mut st, "bad1", true, false, &doms()).unwrap();
        assert!(rule_for(&st, &doms()[1]).play);
        set_rule(&mut st, "work1", false, false, &doms()).unwrap();
        assert!(!rule_for(&st, &doms()[0]).play);
        assert!(set_rule(&mut st, "work1", true, true, &doms())
            .unwrap_err()
            .contains("[[mic]]"));
        assert!(set_rule(&mut st, "ghost", true, false, &doms()).is_err());
        // even a hand-edited state file cannot switch capture on
        st.audio.insert(
            "work1".into(),
            AudioRule {
                play: true,
                capture: true,
            },
        );
        assert!(!rule_for(&st, &doms()[0]).capture);
    }
    #[test]
    fn identity_is_the_cid_the_host_gave_and_one_stream_per_domain() {
        let st = State::default();
        let mut active = BTreeSet::new();
        assert_eq!(
            admit(1001, &doms(), &st, &active),
            Admit::Accept {
                domain: "work1".into(),
                play: true
            }
        );
        assert_eq!(
            admit(1002, &doms(), &st, &active),
            Admit::Accept {
                domain: "bad1".into(),
                play: false
            }
        );
        for cid in [0u32, 2, 10, 11, 12, 999, 5000] {
            assert!(
                matches!(admit(cid, &doms(), &st, &active), Admit::Refuse(_)),
                "{cid}"
            );
        }
        active.insert("work1".to_string());
        assert!(
            matches!(admit(1001, &doms(), &st, &active), Admit::Refuse(r) if r.contains("one per domain"))
        );
    }
    #[test]
    fn only_one_stream_format_is_accepted() {
        parse_header(r#"{"fmt":"s16le","rate":48000,"ch":2}"#).unwrap();
        parse_header(r#"{ "ch": 2, "rate": 48000, "fmt": "s16le" }"#).unwrap();
        for bad in [
            r#"{"fmt":"s16le","rate":44100,"ch":2}"#,
            r#"{"fmt":"f32le","rate":48000,"ch":2}"#,
            r#"{"fmt":"s16le","rate":48000,"ch":1}"#,
            r#"{"fmt":"s16le","rate":48000,"ch":2,"stream":"other"}"#,
            "[]",
            "x",
        ] {
            assert!(parse_header(bad).is_err(), "{bad}");
        }
    }
    #[test]
    fn a_muted_domain_never_reaches_the_audio_vm() {
        let pcm = vec![7u8; 100_000];
        let out: Vec<u8> = Vec::new();
        let _ = out;
        let st = relay(Cursor::new(&pcm), None::<Vec<u8>>, || false, || 0);
        assert_eq!(
            st,
            Stats {
                forwarded: 0,
                muted_discarded: 100_000,
                rate_dropped: 0
            }
        );
    }
    #[test]
    fn an_allowed_domain_is_forwarded_byte_for_byte_within_the_rate_cap() {
        let pcm: Vec<u8> = (0..40_000u32).map(|i| (i % 251) as u8).collect();
        let mut sink = Vec::new();
        let st = relay(Cursor::new(&pcm), Some(&mut sink), || true, || 0);
        assert_eq!(st.forwarded, 40_000);
        assert_eq!(sink, pcm);
    }
    #[test]
    fn muting_in_the_middle_ends_the_stream_at_the_audio_vm() {
        let pcm = vec![1u8; 4096 * 10];
        let mut sink = Vec::new();
        let n = Cell::new(0);
        let st = relay(
            Cursor::new(&pcm),
            Some(&mut sink),
            || {
                n.set(n.get() + 1);
                n.get() <= 3
            },
            || 0,
        );
        assert_eq!(sink.len(), 4096 * 3);
        assert_eq!(st.muted_discarded, 4096 * 7);
    }
    #[test]
    fn a_flood_is_cut_at_twice_real_time_and_frames_stay_whole() {
        // 10 MB with a clock that does not move: only the one-second burst gets through
        let pcm = vec![0u8; 10_000_000];
        let mut sink = Vec::new();
        let st = relay(Cursor::new(&pcm), Some(&mut sink), || true, || 0);
        assert_eq!(st.forwarded as usize, sink.len());
        assert!(sink.len() as u64 <= BYTES_PER_SEC * 2, "{}", sink.len());
        assert_eq!(sink.len() % FRAME_BYTES, 0);
        assert_eq!(st.forwarded + st.rate_dropped, 10_000_000);
    }
    #[test]
    fn the_stream_name_sent_to_the_vm_is_a_validated_domain_id() {
        assert!(valid_domain_id("dom0123456789") && valid_domain_id("work-1"));
        for bad in ["", "a\"b", "A", "a b", &"x".repeat(25), "a}"] {
            assert!(!valid_domain_id(bad), "{bad}");
        }
        assert_eq!(
            vm_header("work1"),
            r#"{"stream":"work1","fmt":"s16le","rate":48000,"ch":2}"#
        );
    }
}
