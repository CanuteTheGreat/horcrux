//! The USB window (C5): this computer's USB devices with attach/detach into
//! the guest, drawn over the console picture while it is open (Ctrl+Alt+U).
//! Plain state and pixels like the Files window; `main.rs` feeds it keys,
//! clicks and the client core's USB events and acts on the returned [`Act`].
use crate::filesui::Layout;
use crate::ui::{self, Canvas, Key, Rect};
use horcrux_console_client::usb::UsbEvent;

/// What this computer lists for a device (`usbdev::UsbInfo` without the
/// libusb dependency, so the window builds without the `usb` feature).
#[derive(Debug, Clone, PartialEq)]
pub struct Info {
    pub vid: u16,
    pub pid: u16,
    pub bus: u8,
    pub addr: u8,
    pub name: String,
}

/// A device in or on its way into the guest.
#[derive(Debug, Clone, PartialEq)]
pub struct Redirected {
    pub dev: u8,
    pub vid: u16,
    pub pid: u16,
    pub name: String,
    pub state: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Act {
    None,
    Close,
    /// List the devices again.
    Refresh,
    Attach(Info),
    Detach(u8),
}

#[derive(Default)]
pub struct Usb {
    pub open: bool,
    /// The session's hello offers USB (`hello.usb`).
    pub allowed: bool,
    pub max: usize,
    list: Vec<Info>,
    pub devs: Vec<Redirected>,
    selected: usize,
    first: usize,
    error: Option<String>,
    lay: Layout,
}

/// Shown when the session does not offer USB.
pub const DENIED: &str = "This session does not allow USB redirection. The console user needs \
the VM.Console.USB privilege on this VM and USB redirection must be enabled on the node \
(System > Horcrux Console).";

impl Usb {
    pub fn reset(&mut self) {
        *self = Usb::default();
    }

    pub fn set_hello(&mut self, allowed: bool, max: usize) {
        self.allowed = allowed;
        self.max = max;
    }

    pub fn resize(&mut self, w: i32, h: i32, scale: i32) {
        self.lay = Layout::new(w, h, scale);
    }

    pub fn set_list(&mut self, r: Result<Vec<Info>, String>) {
        match r {
            Ok(mut l) => {
                l.sort_by_key(|d| (d.bus, d.addr));
                self.list = l;
                self.error = None;
                self.selected = self.selected.min(self.list.len().saturating_sub(1));
            }
            Err(e) => {
                self.list.clear();
                self.error = Some(e);
            }
        }
    }

    pub fn set_error(&mut self, e: String) {
        self.error = Some(e);
    }

    fn redirected(&self, i: &Info) -> Option<&Redirected> {
        self.devs.iter().find(|d| d.vid == i.vid && d.pid == i.pid)
    }

    fn activate(&mut self, i: usize) -> Act {
        let Some(info) = self.list.get(i).cloned() else {
            return Act::None;
        };
        match self.redirected(&info) {
            Some(d) => Act::Detach(d.dev),
            None => Act::Attach(info),
        }
    }

    pub fn key(&mut self, k: Key) -> Act {
        if k == Key::Escape {
            return Act::Close;
        }
        if !self.allowed {
            return Act::None;
        }
        if self.error.take().is_some() {
            return Act::None;
        }
        match k {
            Key::Up => self.selected = self.selected.saturating_sub(1),
            Key::Down => {
                self.selected = (self.selected + 1).min(self.list.len().saturating_sub(1));
            }
            Key::Enter => return self.activate(self.selected),
            Key::Char('r') | Key::Char('R') => return Act::Refresh,
            _ => {}
        }
        self.keep_visible();
        Act::None
    }

    fn keep_visible(&mut self) {
        let rows = self.lay.rows.max(1);
        if self.selected < self.first {
            self.first = self.selected;
        } else if self.selected >= self.first + rows {
            self.first = self.selected + 1 - rows;
        }
    }

    pub fn click(&mut self, x: i32, y: i32) -> Act {
        if !self.allowed || self.error.take().is_some() {
            return Act::None;
        }
        let l = &self.lay.list;
        if x < l.x || x >= l.x + l.w || y < l.y || y >= l.y + l.h {
            return Act::None;
        }
        let i = self.first + ((y - l.y) / self.lay.row_h.max(1)) as usize;
        if i >= self.list.len() {
            return Act::None;
        }
        if i == self.selected {
            self.activate(i)
        } else {
            self.selected = i;
            Act::None
        }
    }

    pub fn wheel(&mut self, lines: i32) {
        let max = self.list.len().saturating_sub(self.lay.rows);
        self.first = (self.first as i64 + lines as i64).clamp(0, max as i64) as usize;
        let rows = self.lay.rows.max(1);
        self.selected = self.selected.clamp(self.first, self.first + rows - 1);
    }

    /// A USB event of the session; the message for the toast, if any.
    pub fn on_event(&mut self, ev: &UsbEvent) -> Option<(String, bool)> {
        match ev {
            UsbEvent::Attaching {
                dev,
                vid,
                pid,
                name,
            } => {
                self.devs.push(Redirected {
                    dev: *dev,
                    vid: *vid,
                    pid: *pid,
                    name: name.clone(),
                    state: "attaching".into(),
                });
                None
            }
            UsbEvent::Attached { dev } => {
                self.set_state(*dev, "plugging in");
                None
            }
            UsbEvent::Connected { dev, .. } => {
                self.set_state(*dev, "in the guest");
                let n = self.name_of(*dev);
                Some((format!("USB: {n} is in the guest"), false))
            }
            UsbEvent::Detached { dev, reason } => {
                let n = self.name_of(*dev);
                self.devs.retain(|d| d.dev != *dev);
                let err = reason != "detached";
                Some((format!("USB: {n} left the guest ({reason})"), err))
            }
            UsbEvent::Refused { name, reason, .. } => {
                Some((format!("USB: {name} not attached: {reason}"), true))
            }
        }
    }

    fn set_state(&mut self, dev: u8, s: &str) {
        if let Some(d) = self.devs.iter_mut().find(|d| d.dev == dev) {
            d.state = s.into();
        }
    }

    fn name_of(&self, dev: u8) -> String {
        self.devs
            .iter()
            .find(|d| d.dev == dev)
            .map(|d| d.name.clone())
            .unwrap_or_else(|| format!("device {dev}"))
    }

    pub fn draw(&self, c: &mut Canvas) {
        let l = &self.lay;
        let s = l.scale.max(1);
        let ch = 8 * s;
        let w = l.hint.w;
        let x = l.hint.x;
        let cols = (w / ch).max(8) as usize;
        c.fill(l.panel, ui::BG);
        c.frame(l.panel, ui::DIM, s);
        c.text(
            x,
            l.panel.y + ch,
            "USB devices of this computer",
            ui::ACCENT,
            s,
            w,
        );
        let sub = if self.allowed {
            format!("{} of {} in the guest", self.devs.len(), self.max)
        } else {
            String::new()
        };
        c.text(x, l.panel.y + 2 * ch + ch / 2, &sub, ui::TEXT, s, w);
        if !self.allowed {
            for (i, t) in ui::wrap(DENIED, cols, 6).iter().enumerate() {
                c.text(x, l.list.y + i as i32 * ch * 3 / 2, t, ui::ERROR, s, w);
            }
        } else if let Some(e) = &self.error {
            for (i, t) in ui::wrap(e, cols, 4).iter().enumerate() {
                c.text(x, l.list.y + i as i32 * ch * 3 / 2, t, ui::ERROR, s, w);
            }
        } else if self.list.is_empty() {
            c.text(x, l.list.y, "No USB devices found.", ui::DIM, s, w);
        } else {
            for r in 0..l.rows {
                let i = self.first + r;
                let Some(d) = self.list.get(i) else { break };
                let y = l.list.y + r as i32 * l.row_h;
                let sel = i == self.selected;
                if sel {
                    c.fill(
                        Rect {
                            x: l.list.x,
                            y,
                            w: l.list.w,
                            h: l.row_h,
                        },
                        ui::ACCENT,
                    );
                }
                let col = if sel { ui::DARK } else { ui::TEXT };
                let state = self
                    .redirected(d)
                    .map(|r| r.state.clone())
                    .unwrap_or_default();
                let right = format!("{:04x}:{:04x} {state}", d.vid, d.pid);
                let rw = (right.chars().count() as i32 + 1) * ch;
                let ty = y + (l.row_h - ch) / 2;
                c.text(l.list.x + ch / 2, ty, &d.name, col, s, l.list.w - rw - ch);
                c.text(l.list.x + l.list.w - rw, ty, &right, col, s, rw);
            }
        }
        let hint = "Up/Down select, Enter or click again attaches or detaches, R refreshes, \
Esc closes. On Linux the kernel driver is detached while a device is in the guest and given \
back afterwards.";
        for (i, t) in ui::wrap(hint, cols, 3).iter().enumerate() {
            c.text(l.hint.x, l.hint.y + i as i32 * ch, t, ui::DIM, s, w);
        }
    }
}

/// `VID:PID` (hex) as given with `--usb` and `usb_auto`.
pub fn parse_spec(s: &str) -> Result<(u16, u16), String> {
    let (v, p) = s
        .trim()
        .split_once(':')
        .ok_or_else(|| format!("{s:?}: expected VID:PID (hex, like 0403:6001)"))?;
    let h = |t: &str| u16::from_str_radix(t.trim().trim_start_matches("0x"), 16);
    match (h(v), h(p)) {
        (Ok(v), Ok(p)) => Ok((v, p)),
        _ => Err(format!("{s:?}: expected VID:PID (hex, like 0403:6001)")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(v: u16, p: u16, a: u8) -> Info {
        Info {
            vid: v,
            pid: p,
            bus: 1,
            addr: a,
            name: format!("dev{a}"),
        }
    }

    #[test]
    fn specs() {
        assert_eq!(parse_spec("0403:6001"), Ok((0x403, 0x6001)));
        assert_eq!(parse_spec("0x1d6b:2"), Ok((0x1d6b, 2)));
        assert!(parse_spec("0403").is_err());
        assert!(parse_spec("zz:1").is_err());
    }

    #[test]
    fn attach_and_detach_follow_the_state() {
        let mut u = Usb::default();
        u.set_hello(true, 4);
        u.resize(800, 600, 1);
        u.set_list(Ok(vec![info(0x403, 0x6001, 3), info(1, 2, 2)]));
        // sorted by bus and address
        assert_eq!(u.key(Key::Enter), Act::Attach(info(1, 2, 2)));
        u.key(Key::Down);
        let Act::Attach(i) = u.key(Key::Enter) else {
            panic!()
        };
        assert_eq!(i.vid, 0x403);
        u.on_event(&UsbEvent::Attaching {
            dev: 0,
            vid: 0x403,
            pid: 0x6001,
            name: "FT232R".into(),
        });
        assert_eq!(u.key(Key::Enter), Act::Detach(0));
        let n = u
            .on_event(&UsbEvent::Connected {
                dev: 0,
                peer: "q".into(),
            })
            .unwrap();
        assert!(n.0.contains("FT232R is in the guest") && !n.1);
        assert_eq!(u.devs[0].state, "in the guest");
        let n = u
            .on_event(&UsbEvent::Detached {
                dev: 0,
                reason: "the device was unplugged".into(),
            })
            .unwrap();
        assert!(n.1 && u.devs.is_empty());
        assert_eq!(u.key(Key::Char('r')), Act::Refresh);
        assert_eq!(u.key(Key::Escape), Act::Close);
    }

    #[test]
    fn denied_sessions_do_nothing_and_draw_the_reason() {
        let mut u = Usb::default();
        u.resize(800, 600, 1);
        u.set_list(Ok(vec![info(1, 2, 2)]));
        assert_eq!(u.key(Key::Enter), Act::None);
        let mut px = vec![0u32; 800 * 600];
        let mut c = Canvas {
            px: &mut px,
            w: 800,
            h: 600,
        };
        u.draw(&mut c);
        assert!(px.contains(&ui::ERROR));
        // an allowed one draws its rows
        u.set_hello(true, 4);
        px.fill(0);
        let mut c = Canvas {
            px: &mut px,
            w: 800,
            h: 600,
        };
        u.draw(&mut c);
        assert!(px.contains(&ui::ACCENT));
    }
}
