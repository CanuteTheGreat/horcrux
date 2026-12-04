//! Input through the X server's XTEST extension: keys, buttons, the wheel
//! and the pointer reach exactly one X display (the desktop being viewed).
//! Used in system containers, where uinput must not be used (a uinput
//! device belongs to the host kernel: input would reach the host's own
//! desktop), and on guests without /dev/uinput.
use horcrux_guest_proto::{qnum_to_evdev, Input};
use std::time::{Duration, Instant};
use x11rb::connection::{Connection, RequestConnection as _};
use x11rb::protocol::xproto::{ConnectionExt as _, Window};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;

// core event types XTEST fakes
const KEY_PRESS: u8 = 2;
const KEY_RELEASE: u8 = 3;
const BUTTON_PRESS: u8 = 4;
const BUTTON_RELEASE: u8 = 5;
const MOTION: u8 = 6;
/// The root window's size is re-read at most this often (it changes with
/// a layout / xrandr).
const ROOT_SIZE_TTL: Duration = Duration::from_secs(1);

/// X keycode of a protocol key (QEMU qnum): evdev code + 8 (the evdev
/// keycodes every current X server uses).
pub fn keycode(qnum: u16) -> Option<u8> {
    qnum_to_evdev(qnum)
        .map(|e| e as u32 + 8)
        .filter(|k| (8..=255).contains(k))
        .map(|k| k as u8)
}

/// X button of a protocol button (0 left, 1 middle, 2 right, 3 back, 4
/// forward; the same order as the uinput path).
pub fn button(b: u8) -> Option<u8> {
    match b {
        0 => Some(1),
        1 => Some(2),
        2 => Some(3),
        3 => Some(8),
        4 => Some(9),
        _ => None,
    }
}

/// X buttons for one wheel step (4 up, 5 down, 6 left, 7 right); the
/// protocol's `dy > 0` scrolls down like the uinput path.
pub fn wheel_buttons(dx: i32, dy: i32) -> Vec<u8> {
    let mut v = Vec::new();
    if dy != 0 {
        v.push(if dy > 0 { 5 } else { 4 });
    }
    if dx != 0 {
        v.push(if dx > 0 { 7 } else { 6 });
    }
    v
}

/// Map a position in the captured picture (`size`, the video's pixels) to
/// the root window (`root`): the same unless the picture is scaled.
pub fn scale_abs(x: u32, y: u32, size: (u32, u32), root: (u16, u16)) -> (i16, i16) {
    let (rw, rh) = (root.0.max(1) as u64, root.1.max(1) as u64);
    let map = |v: u32, from: u32, to: u64| -> i16 {
        let v = if from > 1 && from as u64 != to {
            v as u64 * (to - 1) / (from as u64 - 1)
        } else {
            v as u64
        };
        v.min(to - 1).min(i16::MAX as u64) as i16
    };
    (map(x, size.0, rw), map(y, size.1, rh))
}

/// The MIT-MAGIC-COOKIE-1 of `display` (number) in an Xauthority file's
/// bytes: (name, data). An entry for any display number (empty) counts.
pub fn xauth_cookie(raw: &[u8], display: &str) -> Option<(Vec<u8>, Vec<u8>)> {
    let mut i = 0usize;
    let field = |i: &mut usize| -> Option<Vec<u8>> {
        let n = u16::from_be_bytes(raw.get(*i..*i + 2)?.try_into().ok()?) as usize;
        let v = raw.get(*i + 2..*i + 2 + n)?.to_vec();
        *i += 2 + n;
        Some(v)
    };
    let mut any = None;
    while i + 2 <= raw.len() {
        i += 2; // family
                // a truncated entry ends the file (the entries before it count)
        let Some((number, name, data)) = (|| {
            let _addr = field(&mut i)?;
            Some((field(&mut i)?, field(&mut i)?, field(&mut i)?))
        })() else {
            break;
        };
        if name != b"MIT-MAGIC-COOKIE-1" {
            continue;
        }
        if number == display.as_bytes() {
            return Some((name, data));
        }
        if number.is_empty() && any.is_none() {
            any = Some((name, data));
        }
    }
    any
}

/// The display number of `:N[.S]` / `host:N[.S]`.
pub fn display_number(display: &str) -> Option<String> {
    let n = display.rsplit_once(':')?.1;
    let n = n.split('.').next()?;
    (!n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())).then(|| n.to_string())
}

/// The size of the session's X screen (None when it cannot be reached).
pub fn screen_size(s: &super::session::Session) -> Option<(u32, u32)> {
    let d = s.display.as_deref()?;
    let auth = s
        .env
        .iter()
        .find(|(k, _)| k == "XAUTHORITY")
        .map(|(_, v)| v.as_str());
    let x = Xtest::open(d, auth).ok()?;
    Some((x.root_size.0 as u32, x.root_size.1 as u32))
}

pub struct Xtest {
    conn: RustConnection,
    root: Window,
    root_size: (u16, u16),
    sized_at: Instant,
    pub display: String,
}

impl Xtest {
    /// Connect to `display` (with the cookie from `xauthority` when the
    /// server wants one) and check the XTEST extension is there.
    pub fn open(display: &str, xauthority: Option<&str>) -> Result<Self, String> {
        let parsed = x11rb_protocol::parse_display::parse_display(Some(display))
            .map_err(|e| format!("display {display}: {e}"))?;
        let screen = parsed.screen as usize;
        let cookie = xauthority
            .and_then(|f| std::fs::read(f).ok())
            .and_then(|raw| xauth_cookie(&raw, &display_number(display).unwrap_or_default()));
        let mut last = None;
        let mut conn = None;
        for addr in parsed.connect_instruction() {
            match x11rb::rust_connection::DefaultStream::connect(&addr) {
                Ok((stream, _)) => {
                    let (name, data) = cookie.clone().unwrap_or_default();
                    match RustConnection::connect_to_stream_with_auth_info(
                        stream, screen, name, data,
                    ) {
                        Ok(c) => {
                            conn = Some(c);
                            break;
                        }
                        Err(e) => last = Some(e.to_string()),
                    }
                }
                Err(e) => last = Some(e.to_string()),
            }
        }
        let conn = conn.ok_or_else(|| {
            format!(
                "X display {display}: {}",
                last.unwrap_or_else(|| "no address".into())
            )
        })?;
        conn.extension_information(x11rb::protocol::xtest::X11_EXTENSION_NAME)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("X display {display} has no XTEST extension"))?;
        let s = conn
            .setup()
            .roots
            .get(screen)
            .ok_or_else(|| format!("X display {display}: no screen {screen}"))?;
        let (root, size) = (s.root, (s.width_in_pixels, s.height_in_pixels));
        Ok(Self {
            conn,
            root,
            root_size: size,
            sized_at: Instant::now(),
            display: display.to_string(),
        })
    }

    fn root_size(&mut self) -> (u16, u16) {
        if self.sized_at.elapsed() > ROOT_SIZE_TTL {
            if let Ok(g) = self
                .conn
                .get_geometry(self.root)
                .map_err(|e| e.to_string())
                .and_then(|c| c.reply().map_err(|e| e.to_string()))
            {
                self.root_size = (g.width, g.height);
            }
            self.sized_at = Instant::now();
        }
        self.root_size
    }

    fn fake(&self, kind: u8, detail: u8, x: i16, y: i16) -> Result<(), String> {
        self.conn
            .xtest_fake_input(kind, detail, 0, self.root, x, y, 0)
            .map_err(|e| format!("XTEST: {e}"))?;
        Ok(())
    }

    /// Inject one event; `size` is the captured picture's size (absolute
    /// positions are in its pixels).
    pub fn inject(&mut self, i: &Input, size: (u32, u32)) -> Result<(), String> {
        match *i {
            Input::Key { qnum, down } => {
                if let Some(k) = keycode(qnum) {
                    self.fake(if down { KEY_PRESS } else { KEY_RELEASE }, k, 0, 0)?;
                }
            }
            Input::Button { button: b, down } => {
                if let Some(b) = button(b) {
                    self.fake(if down { BUTTON_PRESS } else { BUTTON_RELEASE }, b, 0, 0)?;
                }
            }
            Input::Wheel { dx, dy } => {
                for b in wheel_buttons(dx, dy) {
                    self.fake(BUTTON_PRESS, b, 0, 0)?;
                    self.fake(BUTTON_RELEASE, b, 0, 0)?;
                }
            }
            Input::Abs { x, y, .. } => {
                let root = self.root_size();
                let size = if size.0 == 0 || size.1 == 0 {
                    (root.0 as u32, root.1 as u32)
                } else {
                    size
                };
                let (rx, ry) = scale_abs(x, y, size, root);
                self.fake(MOTION, 0, rx, ry)?;
            }
            // relative motion: detail 1 = relative to the pointer
            Input::Rel { dx, dy } => {
                let c = |v: i32| v.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
                self.fake(MOTION, 1, c(dx), c(dy))?;
            }
            // no virtual gamepads on an X display
            _ => return Ok(()),
        }
        self.conn.flush().map_err(|e| format!("X display: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_buttons_wheel() {
        assert_eq!(keycode(0x1e), Some(38)); // A: evdev 30 + 8
        assert_eq!(keycode(0x1c), Some(36)); // Enter
        assert_eq!(keycode(0xc8), Some(111)); // Up: evdev 103 + 8
        assert_eq!(keycode(0x9d), Some(105)); // RightCtrl: evdev 97 + 8
        assert_eq!(keycode(0), None);
        assert_eq!(
            (
                button(0),
                button(1),
                button(2),
                button(3),
                button(4),
                button(9)
            ),
            (Some(1), Some(2), Some(3), Some(8), Some(9), None)
        );
        assert_eq!(wheel_buttons(0, 1), vec![5]);
        assert_eq!(wheel_buttons(0, -3), vec![4]);
        assert_eq!(wheel_buttons(-1, 1), vec![5, 6]);
        assert_eq!(wheel_buttons(2, 0), vec![7]);
        assert!(wheel_buttons(0, 0).is_empty());
    }

    #[test]
    fn absolute_positions_scale_to_the_root() {
        // same size: unchanged (clamped to the screen)
        assert_eq!(scale_abs(100, 200, (1280, 800), (1280, 800)), (100, 200));
        assert_eq!(scale_abs(5000, 5000, (1280, 800), (1280, 800)), (1279, 799));
        // picture scaled down to half: corners map to corners
        assert_eq!(scale_abs(639, 399, (640, 400), (1280, 800)), (1279, 799));
        assert_eq!(scale_abs(0, 0, (640, 400), (1280, 800)), (0, 0));
        assert_eq!(scale_abs(320, 200, (640, 400), (1280, 800)), (640, 400));
        // unknown picture size: as given
        assert_eq!(scale_abs(10, 20, (0, 0), (1280, 800)), (10, 20));
    }

    fn entry(family: u16, addr: &[u8], num: &[u8], name: &[u8], data: &[u8]) -> Vec<u8> {
        let mut v = family.to_be_bytes().to_vec();
        for f in [addr, num, name, data] {
            v.extend_from_slice(&(f.len() as u16).to_be_bytes());
            v.extend_from_slice(f);
        }
        v
    }

    #[test]
    fn xauthority_cookie_for_the_display() {
        let mut raw = entry(256, b"host", b"0", b"MIT-MAGIC-COOKIE-1", &[1; 16]);
        raw.extend(entry(256, b"host", b"1", b"XDM-AUTHORIZATION-1", &[9; 8]));
        raw.extend(entry(256, b"host", b"1", b"MIT-MAGIC-COOKIE-1", &[2; 16]));
        assert_eq!(xauth_cookie(&raw, "1").unwrap().1, vec![2; 16]);
        assert_eq!(xauth_cookie(&raw, "0").unwrap().1, vec![1; 16]);
        assert!(xauth_cookie(&raw, "7").is_none());
        let wild = entry(65535, b"", b"", b"MIT-MAGIC-COOKIE-1", &[3; 16]);
        assert_eq!(xauth_cookie(&wild, "7").unwrap().1, vec![3; 16]);
        // truncated file: no panic, the complete entries before it count
        assert!(xauth_cookie(&raw[..raw.len() - 3], "1").is_none());
        assert_eq!(
            xauth_cookie(&raw[..raw.len() - 3], "0").unwrap().1,
            vec![1; 16]
        );
        assert!(xauth_cookie(&[0, 1, 0], "0").is_none());
        assert_eq!(display_number(":0").as_deref(), Some("0"));
        assert_eq!(display_number("host:12.1").as_deref(), Some("12"));
        assert_eq!(display_number("nonsense"), None);
    }
}
