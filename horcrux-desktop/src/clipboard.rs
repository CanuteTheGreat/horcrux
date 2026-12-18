//! The system clipboard (text) behind a small trait, so the sync logic
//! (`horcrux_console_client::follow::ClipSync`) is tested without a display.
//! arboard (MIT OR Apache-2.0) talks to X11, Wayland (data-control), Windows
//! and macOS.

pub trait Clip {
    /// The text on the clipboard (None: empty or not text).
    fn get(&mut self) -> Option<String>;
    fn set(&mut self, text: &str);
}

pub struct SystemClip(arboard::Clipboard);

impl SystemClip {
    /// None when there is no clipboard to talk to (no display server).
    pub fn open() -> Option<Self> {
        arboard::Clipboard::new().ok().map(SystemClip)
    }
}

impl Clip for SystemClip {
    fn get(&mut self) -> Option<String> {
        self.0.get_text().ok()
    }
    fn set(&mut self, text: &str) {
        let _ = self.0.set_text(text.to_string());
    }
}

/// An in-memory clipboard (tests).
#[cfg(test)]
#[derive(Default)]
pub struct MemClip(pub Option<String>);

#[cfg(test)]
impl Clip for MemClip {
    fn get(&mut self) -> Option<String> {
        self.0.clone()
    }
    fn set(&mut self, text: &str) {
        self.0 = Some(text.to_string());
    }
}

/// One step of the sync, shared by the window and the tests: put the guest's
/// text on the local clipboard (when `guest` is a clip message) and return
/// what the user copied locally that the guest has not seen.
pub fn step(
    sync: &mut horcrux_console_client::follow::ClipSync,
    clip: &mut dyn Clip,
    guest: Option<&serde_json::Value>,
) -> Option<String> {
    if let Some(t) = guest.and_then(|m| sync.from_guest(m)) {
        clip.set(&t);
    }
    sync.local(clip.get().as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use horcrux_console_client::follow::ClipSync;
    use serde_json::json;

    #[test]
    fn guest_text_lands_on_the_clipboard_and_local_text_goes_out_once() {
        let mut sync = ClipSync::new(1 << 20);
        // the user copies
        let mut clip = MemClip(Some("from the host".into()));
        assert_eq!(
            step(&mut sync, &mut clip, None).as_deref(),
            Some("from the host")
        );
        assert!(step(&mut sync, &mut clip, None).is_none());
        // the guest copies: the local clipboard follows, nothing is echoed
        let g = json!({"t": "text", "text": "from the guest"});
        assert!(step(&mut sync, &mut clip, Some(&g)).is_none());
        assert_eq!(clip.0.as_deref(), Some("from the guest"));
        assert!(step(&mut sync, &mut clip, None).is_none());
    }
}
