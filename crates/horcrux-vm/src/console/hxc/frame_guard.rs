//! What a hostile guest can do to the picture the owner looks at, and the host's answer to each (milestone M4, lane frames).
//!
//! The frame, the label text and the colour are drawn by the node from the signed domain record (`page.rs`), outside the guest's
//! picture. This module holds the host-side limits for everything a guest *does* control and that could be used to fake or hide
//! that frame: the cursor image, the picture size, and the rate of messages. And it holds the gate for clipboard and files
//! between the owner's screen ("desktop") and a domain: the decision comes from the policy engine (`desktop` party), never
//! from the viewer page.
use std::sync::{Arc, OnceLock};
use std::time::Instant;

/// Largest cursor image a domain's guest may show (pixels per side). Real cursors are 32 px, 64 px on high-DPI. A larger image
/// could be used to paint a fake bar over the real one, so it is replaced by the default arrow.
pub const MAX_CURSOR_DOMAIN: i32 = 64;
/// Same limit for a VM that is not a domain (kept from before).
pub const MAX_CURSOR: i32 = 256;
/// Picture size limits: a scanout outside these is not shown (memory and encoder safety), whoever the guest is.
pub const MIN_SCANOUT: u32 = 16;
pub const MAX_SCANOUT_SIDE: u32 = 16384;
pub const MAX_SCANOUT_PIXELS: u64 = 64 * 1024 * 1024;

/// Is a cursor definition from the guest acceptable? `len` is the byte length of the BGRA data.
pub fn cursor_ok(w: i32, h: i32, hx: i32, hy: i32, len: usize, domain: bool) -> bool {
    let max = if domain {
        MAX_CURSOR_DOMAIN
    } else {
        MAX_CURSOR
    };
    w > 0
        && h > 0
        && w <= max
        && h <= max
        && (0..w).contains(&hx)
        && (0..h).contains(&hy)
        && len == (w as usize) * (h as usize) * 4
}

/// Is a picture size from the guest one the host will allocate and encode?
pub fn scanout_ok(w: u32, h: u32) -> bool {
    (MIN_SCANOUT..=MAX_SCANOUT_SIDE).contains(&w)
        && (MIN_SCANOUT..=MAX_SCANOUT_SIDE).contains(&h)
        && (w as u64) * (h as u64) <= MAX_SCANOUT_PIXELS
}

/// Token bucket: `rate` events a second, bursts up to `burst`.
pub struct Bucket {
    rate: f64,
    burst: f64,
    tokens: f64,
    at: Instant,
    pub dropped: u64,
}

impl Bucket {
    pub fn new(rate: f64, burst: f64) -> Self {
        Self {
            rate,
            burst,
            tokens: burst,
            at: Instant::now(),
            dropped: 0,
        }
    }
    pub fn allow(&mut self) -> bool {
        self.allow_at(Instant::now())
    }
    pub fn allow_at(&mut self, now: Instant) -> bool {
        let dt = now.saturating_duration_since(self.at).as_secs_f64();
        self.at = now;
        self.tokens = (self.tokens + dt * self.rate).min(self.burst);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            self.dropped += 1;
            false
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// The gate between the owner's screen and a domain
// ---------------------------------------------------------------------------------------------------------------------

/// Which way the data goes. `Out`: from the guest to the owner's screen (guest copies, owner downloads). `In`: from the
/// owner's screen into the guest (paste, upload).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    Out,
    In,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Clipboard,
    File,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Clipboard => "clipboard",
            Kind::File => "file",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    Deny,
    Ask,
}

/// A question for the owner. `summary` is computed by the host; `preview` is guest- or user-supplied text (control characters
/// removed by [`clean_preview`]) and is drawn in its own box.
#[derive(Debug, Clone)]
pub struct AskRequest {
    pub vm_id: String,
    pub dir: Dir,
    pub kind: Kind,
    pub summary: String,
    pub preview: String,
}

/// Implemented by the API (policy engine + domain records). Synchronous and cheap: it reads a snapshot.
pub trait DesktopGate: Send + Sync {
    /// `None`: this VM is not a domain, nothing is gated. Otherwise what the policy says for the pair `desktop`/domain.
    fn verdict(&self, vm_id: &str, dir: Dir, kind: Kind) -> Option<Verdict>;
    /// Queue a question. Returns the prompt id and a receiver that gets the owner's answer (dropped = nobody answered: deny).
    /// The gate re-checks the policy when the answer arrives, so a policy tightened meanwhile wins over a click.
    fn ask(&self, a: AskRequest) -> Result<(String, tokio::sync::oneshot::Receiver<bool>), String>;
    /// A decision that was made without asking (allow/deny), for the audit log. Never carries the content.
    fn note(&self, vm_id: &str, dir: Dir, kind: Kind, verdict: Verdict, bytes: usize);
}

static GATE: OnceLock<Arc<dyn DesktopGate>> = OnceLock::new();

/// Installed once by the API at start. Without one nothing is gated (a host that never chose the role).
pub fn set_gate(g: Arc<dyn DesktopGate>) {
    let _ = GATE.set(g);
}
pub fn gate() -> Option<&'static Arc<dyn DesktopGate>> {
    GATE.get()
}

/// Is this VM a domain (does the owner's policy govern what its viewer may copy)? False when no gate is installed.
pub fn is_domain(vm_id: &str) -> bool {
    gate().is_some_and(|g| g.verdict(vm_id, Dir::Out, Kind::Clipboard).is_some())
}

/// What the session does with one transfer.
pub enum Gated {
    /// Not a domain, or allowed by policy: go on.
    Open,
    /// Policy says no (or the gate cannot answer: fail closed).
    Blocked,
    /// The owner is being asked; the answer arrives here.
    Wait(String, tokio::sync::oneshot::Receiver<bool>),
}

pub fn check(
    vm_id: &str,
    dir: Dir,
    kind: Kind,
    summary: String,
    preview: &str,
    bytes: usize,
) -> Gated {
    let Some(g) = gate() else { return Gated::Open };
    match g.verdict(vm_id, dir, kind) {
        None => Gated::Open,
        Some(Verdict::Allow) => {
            g.note(vm_id, dir, kind, Verdict::Allow, bytes);
            Gated::Open
        }
        Some(Verdict::Deny) => {
            g.note(vm_id, dir, kind, Verdict::Deny, bytes);
            Gated::Blocked
        }
        Some(Verdict::Ask) => match g.ask(AskRequest {
            vm_id: vm_id.to_string(),
            dir,
            kind,
            summary,
            preview: clean_preview(preview),
        }) {
            Ok((id, rx)) => Gated::Wait(id, rx),
            Err(_) => Gated::Blocked,
        },
    }
}

/// First 200 characters, control and bidi-override characters replaced: safe to draw in a box.
pub fn clean_preview(s: &str) -> String {
    s.chars()
        .take(200)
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
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn cursor_limits_in_a_domain() {
        assert!(cursor_ok(32, 32, 0, 0, 32 * 32 * 4, true));
        assert!(cursor_ok(64, 64, 63, 63, 64 * 64 * 4, true));
        assert!(
            !cursor_ok(65, 64, 0, 0, 65 * 64 * 4, true),
            "too big for a domain"
        );
        assert!(
            cursor_ok(128, 128, 0, 0, 128 * 128 * 4, false),
            "kept for other VMs"
        );
        assert!(!cursor_ok(257, 8, 0, 0, 257 * 8 * 4, false));
        assert!(!cursor_ok(0, 8, 0, 0, 0, true));
        assert!(!cursor_ok(-4, 8, 0, 0, 0, true));
        assert!(
            !cursor_ok(8, 8, 8, 0, 8 * 8 * 4, true),
            "hotspot outside the image"
        );
        assert!(!cursor_ok(8, 8, 0, -1, 8 * 8 * 4, true));
        assert!(
            !cursor_ok(8, 8, 0, 0, 8 * 8 * 4 - 1, true),
            "data shorter than the size says"
        );
        assert!(
            !cursor_ok(8, 8, 0, 0, 8 * 8 * 4 + 4, true),
            "data longer than the size says"
        );
        assert!(!cursor_ok(i32::MAX, i32::MAX, 0, 0, 0, false));
    }

    #[test]
    fn picture_size_limits() {
        assert!(scanout_ok(640, 480));
        assert!(scanout_ok(7680, 4320));
        assert!(scanout_ok(16, 16));
        for (w, h) in [
            (0, 0),
            (1, 1),
            (15, 600),
            (800, 8),
            (16385, 100),
            (100, u32::MAX),
            (u32::MAX, u32::MAX),
            (16384, 16384),
        ] {
            assert!(!scanout_ok(w, h), "{w}x{h}");
        }
    }

    #[test]
    fn bucket_limits_a_flood_and_refills() {
        let mut b = Bucket::new(10.0, 5.0);
        let t0 = Instant::now();
        let ok = (0..1000).filter(|_| b.allow_at(t0)).count();
        assert_eq!(ok, 5, "burst only");
        assert_eq!(b.dropped, 995);
        assert!(
            b.allow_at(t0 + Duration::from_millis(150)),
            "refilled after 150 ms"
        );
        assert!(!b.allow_at(t0 + Duration::from_millis(150)));
        let mut c = Bucket::new(1.0, 1.0);
        assert!(c.allow_at(t0));
        assert!(
            !c.allow_at(t0 - Duration::from_secs(1)),
            "a clock that goes back gives no tokens"
        );
    }

    #[test]
    fn preview_has_no_control_or_bidi_characters() {
        let p = clean_preview("a\u{0}b\u{202e}c\nd\u{2066}e");
        assert_eq!(p, "a\u{fffd}b\u{fffd}c\u{fffd}d\u{fffd}e");
        assert_eq!(clean_preview(&"x".repeat(500)).chars().count(), 200);
    }
}
