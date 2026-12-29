//! The frame and label of a domain, drawn by the client itself (Occlumency frames, M4), for the native viewers
//! (desktop on Linux/macOS/Windows, and the mobile apps through the FFI).
//!
//! What the client draws comes from ONE place: the node's answer to `GET /api/console/<vm>/hxc/frame`, which the node
//! builds from the signed domain record (the same record the web page draws from). The guest has no way into it: the guest's
//! pixels are decoded video and are only ever copied into [`Geometry::picture`], which lies inside the frame; the bar and the
//! four border strips are painted afterwards, over everything (picture, cursor, toast, question box), so nothing the guest
//! sends (a full-screen picture, a huge cursor, a wrong size) can reach them.
//!
//! * The colour is looked up by NAME in this file's fixed palette. The node sends no colour and a colour is never taken from the
//!   guest, so a record cannot ask for a colour outside the palette.
//! * The label is text AND the colour's name ("WORK  blue  work"), never colour alone.
//! * A VM that is not a domain, on a host that has domains, gets a grey `NO DOMAIN LABEL` bar.
//! * A record that is missing (the node could not be asked, or its answer cannot be read) or wrong (not verified) hides the
//!   picture: [`Frame::hides_picture`]. Input is not sent to a picture nobody can see.
//! * A node that does not know the route at all (older than this feature, so it has no domains either) draws nothing, as before.
use serde_json::Value;

/// Frame strip width and bar height in device pixels at UI scale 1.
pub const BORDER_PX: i32 = 5;
pub const BAR_PX: i32 = 22;
/// A picture area smaller than this (either side) is not shown: there would be nothing to see and the frame would be most of the window.
pub const MIN_PICTURE: i32 = 64;
const MAX_TEXT: usize = 48;
/// UI scale is clamped to this, so no size computed from it can overflow.
pub const MAX_SCALE: i32 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trust {
    Red,
    Orange,
    Yellow,
    Green,
    Blue,
    Black,
}

impl Trust {
    pub fn parse(s: &str) -> Option<Trust> {
        Some(match s {
            "red" => Trust::Red,
            "orange" => Trust::Orange,
            "yellow" => Trust::Yellow,
            "green" => Trust::Green,
            "blue" => Trust::Blue,
            "black" => Trust::Black,
            _ => return None,
        })
    }
    /// The colour's name, as people are told it.
    pub fn name(self) -> &'static str {
        match self {
            Trust::Red => "red",
            Trust::Orange => "orange",
            Trust::Yellow => "yellow",
            Trust::Green => "green",
            Trust::Blue => "blue",
            Trust::Black => "black",
        }
    }
    /// The fixed palette (the node's `Trust::colour`, kept equal by a test in the node), 0xRRGGBB.
    pub fn bg(self) -> u32 {
        match self {
            Trust::Red => 0xc62828,
            Trust::Orange => 0xe65100,
            Trust::Yellow => 0xf9a825,
            Trust::Green => 0x2e7d32,
            Trust::Blue => 0x1565c0,
            Trust::Black => 0x212121,
        }
    }
    pub fn fg(self) -> u32 {
        match self {
            Trust::Yellow => 0x000000,
            _ => 0xffffff,
        }
    }
}

pub const GREY_BG: u32 = 0x5f6b7a;
pub const WHITE: u32 = 0xffffff;

/// What the node says about the VM of this session.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Frame {
    /// The host has no domains (or the node predates frames): nothing is drawn, nothing is hidden.
    #[default]
    None,
    /// Not a domain on a host that has domains.
    NoDomain,
    Domain {
        trust: Trust,
        text: String,
        name: String,
    },
    /// The record failed its signature check on the node.
    Unverified,
    /// The record could not be read (the node did not answer, or answered something this client does not understand).
    Missing(String),
}

/// Printable, bounded, one line. The node's text is the owner's own, but the client does not rely on that.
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

impl Frame {
    /// The node's JSON. Anything that is not exactly one of the known shapes is `Missing` (fail closed).
    pub fn parse(v: &Value) -> Frame {
        match v["mode"].as_str() {
            Some("none") => Frame::None,
            Some("nodomain") => Frame::NoDomain,
            Some("domain") => {
                if v["verified"] != true {
                    return Frame::Unverified;
                }
                match (
                    v["trust"].as_str().and_then(Trust::parse),
                    v["text"].as_str(),
                    v["name"].as_str(),
                ) {
                    (Some(trust), Some(text), Some(name)) if !text.trim().is_empty() => {
                        Frame::Domain {
                            trust,
                            text: clean(text),
                            name: clean(name),
                        }
                    }
                    _ => Frame::Missing("the node's label record is incomplete".into()),
                }
            }
            _ => Frame::Missing("the node's label answer is not understood".into()),
        }
    }

    /// From the HTTP answer of the route: `(status, body)`, or the transport error. 404 is a node that does not have the route.
    pub fn from_answer(a: Result<(u16, Value), String>) -> Frame {
        match a {
            Ok((200, v)) => Frame::parse(&v),
            Ok((404, _)) => Frame::None,
            Ok((s, _)) => Frame::Missing(format!("the node answered {s} for the label")),
            Err(e) => Frame::Missing(format!("the label could not be fetched: {e}")),
        }
    }

    /// Does the client draw a bar and a frame?
    pub fn draws(&self) -> bool {
        !matches!(self, Frame::None)
    }

    /// The picture must not be shown (and gets no input).
    pub fn hides_picture(&self) -> bool {
        matches!(self, Frame::Unverified | Frame::Missing(_))
    }

    pub fn colours(&self) -> (u32, u32) {
        match self {
            Frame::None | Frame::NoDomain => (GREY_BG, WHITE),
            Frame::Domain { trust, .. } => (trust.bg(), trust.fg()),
            Frame::Unverified | Frame::Missing(_) => (Trust::Red.bg(), Trust::Red.fg()),
        }
    }

    /// The three parts of the bar: the label text, the colour's name, and what it is about.
    pub fn parts(&self) -> (String, String, String) {
        match self {
            Frame::None => Default::default(),
            Frame::NoDomain => (
                "NO DOMAIN LABEL".into(),
                "grey".into(),
                "this VM is not a domain".into(),
            ),
            Frame::Domain { trust, text, name } => {
                (text.clone(), trust.name().into(), name.clone())
            }
            Frame::Unverified => (
                "UNVERIFIED LABEL".into(),
                "red".into(),
                "picture hidden".into(),
            ),
            Frame::Missing(why) => (
                "LABEL UNAVAILABLE".into(),
                "red".into(),
                format!("picture hidden: {}", clean(why)),
            ),
        }
    }

    /// One line for screen readers, logs and the headless runners: `WORK | blue | work`.
    pub fn line(&self) -> String {
        let (a, b, c) = self.parts();
        if a.is_empty() {
            String::new()
        } else {
            format!("{a} | {b} | {c}")
        }
    }

    /// For the mobile apps: what to draw, as JSON (`mode`, `text`, `colour`, `name`, `bg`, `fg` as `#rrggbb`, `hide_picture`).
    pub fn to_json(&self) -> Value {
        let (text, colour, name) = self.parts();
        let (bg, fg) = self.colours();
        serde_json::json!({
            "draws": self.draws(), "text": text, "colour": colour, "name": name,
            "bg": format!("#{bg:06x}"), "fg": format!("#{fg:06x}"),
            "hide_picture": self.hides_picture(), "line": self.line(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Geometry {
    /// The bar across the top, 0 high when nothing is drawn.
    pub bar: Rect,
    /// Where the guest's picture may be drawn. Empty when it is hidden.
    pub picture: Rect,
    /// Border strip width (0 when nothing is drawn).
    pub border: i32,
    /// The window is too small, or the record is missing/wrong.
    pub hidden: bool,
}

/// Lay out a `w` x `h` window. `extra_top` is the client's own bar(s) between the label bar and the picture (quality bar, question box).
pub fn geometry(frame: &Frame, w: i32, h: i32, scale: i32, extra_top: i32) -> Geometry {
    let scale = scale.clamp(1, MAX_SCALE);
    let (w, h, extra_top) = (w.max(0), h.max(0), extra_top.max(0));
    let (border, bar_h) = if frame.draws() {
        (BORDER_PX * scale, BAR_PX * scale)
    } else {
        (0, 0)
    };
    let top = bar_h.saturating_add(extra_top);
    let picture = Rect {
        x: border,
        y: top,
        w: w - 2 * border,
        h: h - top - border,
    };
    let hidden = frame.hides_picture()
        || picture.w < MIN_PICTURE
        || picture.h < MIN_PICTURE
        || (frame.draws() && (w < MIN_PICTURE || h < MIN_PICTURE));
    Geometry {
        bar: Rect {
            x: 0,
            y: 0,
            w,
            h: bar_h.min(h),
        },
        picture: if hidden { Rect::default() } else { picture },
        border,
        hidden,
    }
}

fn fill(px: &mut [u32], w: i32, h: i32, r: Rect, c: u32) {
    let (x0, y0) = (r.x.clamp(0, w), r.y.clamp(0, h));
    let (x1, y1) = (
        r.x.saturating_add(r.w).clamp(0, w),
        r.y.saturating_add(r.h).clamp(0, h),
    );
    for y in y0..y1 {
        let row = (y * w) as usize;
        if let Some(s) = px.get_mut(row + x0 as usize..row + x1 as usize) {
            s.fill(c);
        }
    }
}

/// Draw `text` (ASCII; anything else is `?`) at `(x, y)` with 8x8 glyphs scaled by `k`, clipped to `clip`. Returns the x after the text.
#[allow(clippy::too_many_arguments)]
pub fn text(
    px: &mut [u32],
    w: i32,
    h: i32,
    x: i32,
    y: i32,
    k: i32,
    s: &str,
    c: u32,
    clip: Rect,
) -> i32 {
    let mut x = x;
    for ch in s.chars() {
        let g = font8x8::legacy::BASIC_LEGACY
            .get(if ch.is_ascii() && !ch.is_ascii_control() {
                ch as usize
            } else {
                b'?' as usize
            })
            .copied()
            .unwrap_or([0; 8]);
        for (ry, bits) in g.iter().enumerate() {
            for rx in 0..8 {
                if bits >> rx & 1 == 1 {
                    let r = Rect {
                        x: x + rx * k,
                        y: y + ry as i32 * k,
                        w: k,
                        h: k,
                    };
                    let (cx0, cy0) = (r.x.max(clip.x), r.y.max(clip.y));
                    let (cx1, cy1) = (
                        (r.x + r.w).min(clip.x + clip.w),
                        (r.y + r.h).min(clip.y + clip.h),
                    );
                    if cx1 > cx0 && cy1 > cy0 {
                        fill(
                            px,
                            w,
                            h,
                            Rect {
                                x: cx0,
                                y: cy0,
                                w: cx1 - cx0,
                                h: cy1 - cy0,
                            },
                            c,
                        );
                    }
                }
            }
        }
        x += 8 * k;
    }
    x
}

/// Paint the bar and the four border strips of `frame` into a `w` x `h` window buffer (0x00RRGGBB). Call it LAST. A window the buffer does
/// not match is not touched.
pub fn paint(px: &mut [u32], w: i32, h: i32, scale: i32, frame: &Frame) {
    if !frame.draws() || w <= 0 || h <= 0 || px.len() < (w as usize).saturating_mul(h as usize) {
        return;
    }
    let scale = scale.clamp(1, MAX_SCALE);
    let (bg, fg) = frame.colours();
    let b = BORDER_PX * scale;
    let bar_h = (BAR_PX * scale).min(h);
    // strips first, then the bar over the top strip
    fill(
        px,
        w,
        h,
        Rect {
            x: 0,
            y: 0,
            w,
            h: bar_h,
        },
        bg,
    );
    fill(
        px,
        w,
        h,
        Rect {
            x: 0,
            y: 0,
            w: b,
            h,
        },
        bg,
    );
    fill(
        px,
        w,
        h,
        Rect {
            x: w - b,
            y: 0,
            w: b,
            h,
        },
        bg,
    );
    fill(
        px,
        w,
        h,
        Rect {
            x: 0,
            y: h - b,
            w,
            h: b,
        },
        bg,
    );
    let k = 2 * scale;
    let ty = (bar_h - 8 * k) / 2;
    let clip = Rect {
        x: 0,
        y: 0,
        w,
        h: bar_h,
    };
    let (t, name, about) = frame.parts();
    // bold: the label text twice, one pixel apart
    let x = b + 4 * scale;
    let end = text(px, w, h, x, ty, k, &t, fg, clip);
    text(px, w, h, x + scale, ty, k, &t, fg, clip);
    let end = text(px, w, h, end + 8 * k, ty, k, &format!("[{name}]"), fg, clip);
    text(px, w, h, end + 8 * k, ty, k, &about, fg, clip);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn blue() -> Frame {
        Frame::parse(
            &json!({"mode":"domain","trust":"blue","text":"WORK","name":"work","verified":true}),
        )
    }

    #[test]
    fn the_palette_is_the_nodes_palette() {
        use horcrux_common::domain::Trust as N;
        for n in [N::Red, N::Orange, N::Yellow, N::Green, N::Blue, N::Black] {
            let mine = Trust::parse(n.as_str()).expect("every node trust level is known here");
            let hex = |s: &str| u32::from_str_radix(s.trim_start_matches('#'), 16).unwrap();
            assert_eq!(
                (mine.bg(), mine.fg()),
                (hex(n.colour()), hex(n.on_colour())),
                "{}",
                n.as_str()
            );
            assert_eq!(mine.name(), n.as_str());
        }
    }

    #[test]
    fn the_nodes_answer_is_read_strictly() {
        assert_eq!(Frame::parse(&json!({"mode":"none"})), Frame::None);
        assert_eq!(Frame::parse(&json!({"mode":"nodomain"})), Frame::NoDomain);
        assert!(matches!(
            blue(),
            Frame::Domain {
                trust: Trust::Blue,
                ..
            }
        ));
        // unverified, unknown trust, no text, unknown mode, not an object: never a colour
        assert_eq!(
            Frame::parse(
                &json!({"mode":"domain","trust":"blue","text":"X","name":"x","verified":false})
            ),
            Frame::Unverified
        );
        for bad in [
            json!({"mode":"domain","trust":"pink","text":"X","name":"x","verified":true}),
            json!({"mode":"domain","trust":"blue","text":"  ","name":"x","verified":true}),
            json!({"mode":"domain","trust":"blue","name":"x","verified":true}),
            json!({"mode":"domain","trust":"blue","text":"X","name":"x"}),
            json!({"mode":"party"}),
            json!([1, 2]),
            json!(null),
        ] {
            assert!(
                matches!(Frame::parse(&bad), Frame::Missing(_) | Frame::Unverified),
                "{bad}"
            );
        }
        // a colour string from the node is never used
        let f = Frame::parse(
            &json!({"mode":"domain","trust":"blue","text":"X","name":"x","verified":true,"colour":"#000000","bg":"#123456"}),
        );
        assert_eq!(f.colours(), (0x1565c0, 0xffffff));
    }

    #[test]
    fn answers_and_errors_map_to_frames() {
        assert_eq!(Frame::from_answer(Ok((404, json!({})))), Frame::None);
        for a in [
            Ok((500, json!({}))),
            Ok((403, json!({}))),
            Ok((401, json!({}))),
            Err("timeout".to_string()),
        ] {
            assert!(Frame::from_answer(a).hides_picture());
        }
        assert!(!Frame::from_answer(Ok((200, json!({"mode":"nodomain"})))).hides_picture());
    }

    #[test]
    fn text_and_colour_name_are_both_there() {
        let (t, c, n) = blue().parts();
        assert_eq!(
            (t.as_str(), c.as_str(), n.as_str()),
            ("WORK", "blue", "work")
        );
        assert_eq!(blue().line(), "WORK | blue | work");
        assert!(Frame::NoDomain.line().starts_with("NO DOMAIN LABEL | grey"));
        assert_eq!(Frame::NoDomain.colours().0, GREY_BG);
        let j = blue().to_json();
        assert_eq!(j["bg"], "#1565c0");
        assert_eq!(j["hide_picture"], false);
    }

    #[test]
    fn hostile_text_is_one_bounded_printable_line() {
        let f = Frame::parse(
            &json!({"mode":"domain","trust":"red","text":"A\n\u{202e}B\u{0}".repeat(40),"name":"n","verified":true}),
        );
        let Frame::Domain { text, .. } = f else {
            panic!()
        };
        assert!(
            text.chars().count() <= MAX_TEXT
                && !text.chars().any(|c| c.is_control() || c == '\u{202e}')
        );
    }

    #[test]
    fn the_picture_lies_inside_the_frame_and_below_the_bar() {
        let g = geometry(&blue(), 800, 600, 1, 0);
        assert_eq!(
            g.bar,
            Rect {
                x: 0,
                y: 0,
                w: 800,
                h: 22
            }
        );
        assert_eq!(
            g.picture,
            Rect {
                x: 5,
                y: 22,
                w: 790,
                h: 573
            }
        );
        assert!(!g.hidden);
        let g = geometry(&blue(), 800, 600, 2, 30);
        assert_eq!(g.picture.y, 44 + 30);
        // nothing drawn: the whole window
        let g = geometry(&Frame::None, 800, 600, 1, 0);
        assert_eq!(
            g.picture,
            Rect {
                x: 0,
                y: 0,
                w: 800,
                h: 600
            }
        );
    }

    #[test]
    fn a_missing_or_wrong_record_or_a_tiny_window_hides_the_picture() {
        for f in [Frame::Unverified, Frame::Missing("x".into())] {
            let g = geometry(&f, 800, 600, 1, 0);
            assert!(g.hidden && g.picture == Rect::default());
        }
        assert!(geometry(&blue(), 60, 600, 1, 0).hidden);
        assert!(geometry(&blue(), 800, 60, 1, 0).hidden);
        assert!(geometry(&blue(), 0, 0, 1, 0).hidden);
        assert!(geometry(&blue(), -5, -5, 1, 0).hidden);
        assert!(geometry(&blue(), 800, 600, 1, i32::MAX).hidden);
        let g = geometry(&blue(), 800, 600, 1000, 0); // clamped, never overflows
        assert!(g.hidden || (g.picture.x + g.picture.w <= 800 && g.picture.y + g.picture.h <= 600));
        // a window of a node without domains is never hidden for being small
        assert!(!geometry(&Frame::None, 100, 100, 1, 0).hidden);
    }

    #[test]
    fn paint_draws_bar_and_all_four_strips_and_leaves_the_inside_alone() {
        let (w, h) = (300, 200);
        let mut px = vec![0x00ab_cdefu32; (w * h) as usize];
        paint(&mut px, w, h, 1, &blue());
        let at = |x: i32, y: i32| px[(y * w + x) as usize];
        for (x, y) in [
            (0, 100),
            (4, 100),
            (w - 1, 100),
            (w - 5, 100),
            (150, h - 1),
            (150, h - 5),
            (0, 0),
            (w - 1, h - 1),
        ] {
            assert_eq!(at(x, y), 0x1565c0, "{x},{y}");
        }
        assert_eq!(at(150, 150), 0xabcdef, "inside");
        assert_eq!(at(5, 100), 0xabcdef, "just inside the strip");
        // text is in the bar in the foreground colour
        assert!(px[..(22 * w) as usize].contains(&0xffffff));
    }

    #[test]
    fn paint_survives_nonsense_sizes() {
        let mut px = vec![1u32; 10];
        paint(&mut px, 300, 200, 1, &blue()); // buffer too small: untouched
        assert!(px.iter().all(|&p| p == 1));
        paint(&mut px, 0, 0, 1, &blue());
        paint(&mut px, -3, 5, 1, &blue());
        let mut small = vec![1u32; 9];
        paint(&mut small, 3, 3, 100, &blue()); // frame bigger than the window
        assert!(small.iter().all(|&p| p == 0x1565c0));
        paint(&mut small, 3, 3, i32::MAX, &blue());
    }

    #[test]
    fn nothing_is_painted_when_nothing_is_drawn() {
        let mut px = vec![7u32; 100];
        paint(&mut px, 10, 10, 1, &Frame::None);
        assert!(px.iter().all(|&p| p == 7));
    }
}
