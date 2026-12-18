//! Client-side state machines shared by every platform that has a window and
//! a system clipboard (the desktop client now; the mobile apps through the
//! FFI when they need them): "the guest follows my window" (dynamic
//! resolution) and "clipboard text follows me" (both ways, no echo).
//! No I/O here: the platform glue feeds in window sizes, clipboard texts and
//! the time, and sends what comes out. The wire messages are the web
//! client's (`ctl` `resize`, `clip` `text`; docs/design/horcrux-console.md).

use serde_json::{json, Value};
use std::time::{Duration, Instant};

/// The smallest picture size the node accepts for a monitor
/// (`parse_resize` in the node refuses less).
const MIN_SIDE: u32 = 64;

/// Dynamic resolution: ask the guest for a display the size of the window,
/// once the window has stopped changing size for `quiet`.
#[derive(Debug, Clone)]
pub struct ResizeFollow {
    quiet: Duration,
    /// The size the guest is known to have (the last request we sent, or
    /// what the guest reported), so a settled window is not asked twice.
    current: Option<(u32, u32)>,
    /// The latest window size and when it last changed.
    pending: Option<((u32, u32), Instant)>,
}

impl ResizeFollow {
    pub fn new(quiet: Duration) -> Self {
        ResizeFollow {
            quiet,
            current: None,
            pending: None,
        }
    }

    /// The window (its drawable area in physical pixels) is now this size.
    pub fn window_size(&mut self, width: u32, height: u32, now: Instant) {
        let want = (width & !1, height & !1);
        if want.0 < MIN_SIDE || want.1 < MIN_SIDE {
            self.pending = None;
            return;
        }
        match self.pending {
            Some((p, _)) if p == want => {}
            _ => self.pending = Some((want, now)),
        }
    }

    /// The guest reported a layout (`guest_layout`, first monitor): it is
    /// already this size, nothing to ask for.
    pub fn guest_size(&mut self, width: u32, height: u32) {
        self.current = Some((width, height));
        if let Some((p, _)) = self.pending {
            if p == (width, height) {
                self.pending = None;
            }
        }
    }

    /// When the next request falls due (for the event loop's timeout).
    pub fn due_at(&self) -> Option<Instant> {
        let (p, at) = self.pending?;
        (Some(p) != self.current).then_some(at + self.quiet)
    }

    /// The `ctl` message to send now, if the window has settled on a size
    /// the guest does not have.
    pub fn poll(&mut self, now: Instant, refresh_hz: u32) -> Option<Value> {
        let (p, at) = self.pending?;
        if Some(p) == self.current {
            self.pending = None;
            return None;
        }
        if now.saturating_duration_since(at) < self.quiet {
            return None;
        }
        self.pending = None;
        self.current = Some(p);
        Some(json!({"t": "resize", "width": p.0, "height": p.1, "refresh_hz": refresh_hz}))
    }

    /// The session came back after a loss: the guest may have another size.
    pub fn reset(&mut self) {
        self.current = None;
    }
}

/// Clipboard text both ways without echo: text the guest sent is put on the
/// local clipboard and never sent back; text the user copies is sent once.
#[derive(Debug, Clone, Default)]
pub struct ClipSync {
    /// The text both sides last agreed on (set by either one).
    last: Option<String>,
    /// Largest text sent to the guest (bytes); the guest's own limit is
    /// `clipboard_max_bytes` in its config, so this only avoids huge sends.
    max_bytes: usize,
}

impl ClipSync {
    pub fn new(max_bytes: usize) -> Self {
        ClipSync {
            last: None,
            max_bytes,
        }
    }

    /// The local clipboard now holds `text` (None: no text on it). Returns
    /// the text to send to the guest when it is new.
    pub fn local(&mut self, text: Option<&str>) -> Option<String> {
        let t = text?;
        if t.is_empty() || t.len() > self.max_bytes || self.last.as_deref() == Some(t) {
            return None;
        }
        self.last = Some(t.to_string());
        Some(t.to_string())
    }

    /// A `clip` message from the guest. Returns the text to put on the
    /// local clipboard.
    pub fn from_guest(&mut self, msg: &Value) -> Option<String> {
        if msg["t"] != "text" {
            return None;
        }
        let t = msg["text"].as_str()?;
        if t.is_empty() || self.last.as_deref() == Some(t) {
            return None;
        }
        self.last = Some(t.to_string());
        Some(t.to_string())
    }

    /// The session was resumed: the guest's clipboard owner may have
    /// changed, so the next local text is sent again.
    pub fn reset(&mut self) {
        self.last = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t0() -> Instant {
        Instant::now()
    }

    #[test]
    fn resize_waits_for_a_quiet_window_and_sends_once() {
        let mut r = ResizeFollow::new(Duration::from_millis(400));
        let t = t0();
        r.window_size(1281, 801, t);
        assert!(r.poll(t, 60).is_none(), "not before the window settled");
        r.window_size(1301, 811, t + Duration::from_millis(200));
        assert!(
            r.poll(t + Duration::from_millis(500), 60).is_none(),
            "a size that changed again restarts the wait"
        );
        let m = r.poll(t + Duration::from_millis(700), 60).unwrap();
        assert_eq!(m["t"], "resize");
        assert_eq!(
            (m["width"].as_u64(), m["height"].as_u64()),
            (Some(1300), Some(810))
        );
        assert_eq!(m["refresh_hz"], 60);
        assert!(r.poll(t + Duration::from_secs(5), 60).is_none(), "once");
        r.window_size(1300, 810, t + Duration::from_secs(6));
        assert!(
            r.poll(t + Duration::from_secs(9), 60).is_none(),
            "the same size is not asked again"
        );
    }

    #[test]
    fn resize_ignores_tiny_windows_and_what_the_guest_already_has() {
        let mut r = ResizeFollow::new(Duration::from_millis(100));
        let t = t0();
        r.window_size(30, 30, t);
        assert!(r.due_at().is_none());
        assert!(r.poll(t + Duration::from_secs(1), 0).is_none());
        r.guest_size(1920, 1080);
        r.window_size(1920, 1080, t);
        assert!(r.due_at().is_none());
        assert!(r.poll(t + Duration::from_secs(1), 0).is_none());
        r.window_size(1000, 700, t);
        assert_eq!(r.due_at(), Some(t + Duration::from_millis(100)));
        // the guest reports the size before we asked (another client)
        r.guest_size(1000, 700);
        assert!(r.poll(t + Duration::from_secs(1), 0).is_none());
    }

    #[test]
    fn resize_asks_again_after_a_resume() {
        let mut r = ResizeFollow::new(Duration::from_millis(10));
        let t = t0();
        r.window_size(800, 600, t);
        assert!(r.poll(t + Duration::from_millis(20), 0).is_some());
        r.reset();
        r.window_size(800, 600, t + Duration::from_secs(1));
        assert!(r.poll(t + Duration::from_secs(2), 0).is_some());
    }

    #[test]
    fn clipboard_goes_each_way_once_and_never_echoes() {
        let mut c = ClipSync::new(1024);
        assert_eq!(c.local(Some("hello")).as_deref(), Some("hello"));
        assert!(
            c.local(Some("hello")).is_none(),
            "unchanged text is not resent"
        );
        let g = json!({"t": "text", "text": "from guest"});
        assert_eq!(c.from_guest(&g).as_deref(), Some("from guest"));
        // the local clipboard now shows what the guest set: no echo
        assert!(c.local(Some("from guest")).is_none());
        assert!(c.from_guest(&g).is_none(), "the same guest text twice");
        // the user copies something else
        assert_eq!(c.local(Some("again")).as_deref(), Some("again"));
        // and then copies the earlier text back: it is new again
        assert_eq!(c.local(Some("hello")).as_deref(), Some("hello"));
    }

    #[test]
    fn clipboard_refuses_empty_oversized_and_other_messages() {
        let mut c = ClipSync::new(4);
        assert!(c.local(None).is_none());
        assert!(c.local(Some("")).is_none());
        assert!(c.local(Some("12345")).is_none(), "over the size limit");
        assert!(c.from_guest(&json!({"t": "image"})).is_none());
        assert!(c.from_guest(&json!({"t": "text", "text": ""})).is_none());
        c.local(Some("abcd"));
        c.reset();
        assert_eq!(
            c.local(Some("abcd")).as_deref(),
            Some("abcd"),
            "after a resume"
        );
    }
}
